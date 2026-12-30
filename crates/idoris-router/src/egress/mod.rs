//! 写过策略的 `any` 请求怎么走（docs/design/data-protection.md §3）：要不要外部模型、准发给谁、发哪一份正文，
//! 以及回复怎么换回原值、结局怎么记。
//!
//! [`admit`] 拿走原始正文，还回来的 [`Admitted::body`] 是之后唯一的正文：选路、预算、上游、订阅中转、云端回落、
//! 重试和幂等缓存都从它派生。处理函数的后半段是单独的函数，参数里没有原始正文，所以任何出口都拿不到它。
//! 最终的响应统一交给 [`Egress::finish`]。
//!
//! 没写过策略时 [`Admitted::egress`] 是 `None`，一切照旧。

mod document;
mod json_text;
mod restore;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod baseline_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use idoris_contracts::common::{Complexity, PrivacyClass};
use idoris_contracts::inspect::{InspectAction, Sensitivity};
use idoris_contracts::{ComponentCard, DeployMode, InspectResponse};
use idoris_policy::inspect::redact::{RedactError, RestoreTable, redact_segments};
use idoris_policy::inspect::{
    DEFAULT_MAX_INPUT_UTF16, EntityKind, InspectCtx, ScanStatus, Segment, SegmentScan, SemanticHit,
    inspect_segments,
};
use idoris_policy::{ExternalRoute, Role};
use idoris_tenancy::privacy::{EgressMode, NewPrivacyAudit, PrivacyOutcome, PrivacyStore};
use serde_json::Value;

use crate::inspect::{Inspection, OFF_WORKER_BYTES, inspect_body_on_request_path};
use crate::profile::ParsedProfile;
use crate::proxy::ExecutionDisposition;
use crate::{AppState, HEADER_REQUEST_ID, audit_body, budget, dispatch};
use document::Document;
pub(crate) use restore::Wire;

const HEADER_DESTINATIONS: &str = "x-idoris-destinations";
const HEADER_OUTCOME: &str = "x-idoris-privacy-outcome";
const HEADER_PRIVACY_REASON: &str = "x-idoris-privacy-reason";
const HEADER_REDACTED: &str = "x-idoris-redacted";

const REMOTE_KILL_SWITCH: &str = "remote_kill_switch";
const POLICY_UNAVAILABLE: &str = "policy_unavailable";
const NO_ALLOWED_DESTINATION: &str = "no_allowed_destination";
const INSPECT_FAILED: &str = "inspect_failed";
const INPUT_TOO_LARGE: &str = "input_too_large";
const UNINSPECTABLE_CONTENT: &str = "uninspectable_content";
const TIGHTENED_BY_CONTENT: &str = "privacy_tightened_by_content";
const SEMANTIC_CHECK_UNAVAILABLE: &str = "semantic_check_unavailable";
const EGRESS_BLOCKED_BY_POLICY: &str = "egress_blocked_by_policy";
const REDACTION_RESIDUAL: &str = "redaction_residual";

/// L1 没能给出结果：不可用、超时或出错。不带细节，细节可能引用原文。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticScanError;

/// L1：用本机模型找出规则漏掉的内容。超时由实现负责，超时就返回错误。
#[async_trait::async_trait]
pub trait SemanticScanner: Send + Sync {
    async fn scan(&self, segments: &[Segment<'_>]) -> Result<Vec<SemanticHit>, SemanticScanError>;
}

/// [`admit`] 的结果。
pub(crate) struct Admitted {
    /// 之后唯一的正文；需要脱敏时已经脱敏。
    pub body: Value,
    pub inspection: Inspection,
    /// `None`：没写过策略，或者声明不是 `any`。
    pub egress: Option<Egress>,
}

/// 一个写过策略的 `any` 请求。含回填表，故意不实现 `Debug`。
pub(crate) struct Egress {
    audit: Audit,
    wire: Wire,
    /// 准许发往的外部目的地；`None` 是改本机。
    allowed: Option<BTreeSet<String>>,
    /// 调用方点名了外部模型：本机候选不能顶替，要先换成本机模型。
    named: bool,
    /// 点名的请求按复杂任务选路；改回本机时还原成调用方声明的值。
    declared_complexity: Option<Complexity>,
    local_role: Role,
    /// 正文里有占位符时才有。
    table: Option<Arc<RestoreTable>>,
}

/// 原始正文上的判定。
enum Verdict {
    Local(&'static str),
    Verbatim,
    Redacted(Value, Arc<RestoreTable>),
}

/// 看过之后得到的事实。
#[derive(Default)]
struct Seen {
    response: Option<InspectResponse>,
    kinds: BTreeMap<String, u64>,
}

/// 鉴权之后、任何选路之前调用。拿走原始正文。`local_role` 是点名外部模型却改本机时，这个入口用的本机角色。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn admit(
    state: &AppState,
    headers: &HeaderMap,
    parsed: &mut ParsedProfile,
    record_id: &str,
    wire: Wire,
    local_role: Role,
    mut body: Value,
    raw_len: usize,
) -> Admitted {
    let declared = parsed.task.privacy.unwrap_or(PrivacyClass::LocalOnly);
    let policy = match (&state.privacy_store, declared) {
        (Some(store), PrivacyClass::Any) => {
            let tenant = match state.deploy_mode {
                DeployMode::Personal => budget::PERSONAL_TENANT_ID.to_string(),
                DeployMode::Tenant => parsed.tenant_id.clone().unwrap_or_default(),
            };
            let (reader, id) = (store.clone(), tenant.clone());
            match tokio::task::spawn_blocking(move || reader.get_policy(&id)).await {
                Ok(Ok(None)) => None,
                Ok(Ok(Some(stored))) => Some((store, tenant, Ok(stored.policy))),
                // 读不出来不等于没写过。
                Ok(Err(_)) | Err(_) => Some((store, tenant, Err(()))),
            }
        }
        _ => None,
    };
    let killed = state.remote_kill_switch.load(Ordering::SeqCst);
    let Some((store, tenant, policy)) = policy else {
        let inspection = inspect_body_on_request_path(&body, raw_len, declared, killed).await;
        return Admitted {
            body,
            inspection,
            egress: None,
        };
    };

    // 审计先立起来：后面任何一步被调用方挂断，也有一条。
    let mut egress = Egress {
        audit: Audit {
            store: Some(store.clone()),
            failures: state.audit_failures.clone(),
            tenant,
            request_id: crate::event_request_id(
                crate::header_text(headers, HEADER_REQUEST_ID),
                record_id,
            ),
            kinds: BTreeMap::new(),
            reason: None,
            placeholders: 0,
            destination: Mutex::new(None),
        },
        wire,
        allowed: None,
        named: false,
        declared_complexity: parsed.task.complexity,
        local_role,
        table: None,
    };
    let named = named_externals(state, &body);
    let needs_external = parsed.task.complexity == Some(Complexity::Complex) || named.is_some();
    let mut seen = Seen::default();
    let mut allowed = BTreeSet::new();
    let verdict = if !needs_external {
        None
    } else if killed {
        Some(Verdict::Local(REMOTE_KILL_SWITCH))
    } else if let Ok(policy) = policy {
        allowed = policy
            .allowed_destinations
            .into_iter()
            .filter(|id| named.as_ref().is_none_or(|named| named.contains(id)))
            .collect();
        let requested = requested_destinations(headers);
        allowed.retain(|id| requested.contains(id.as_str()));
        if allowed.is_empty() {
            Some(Verdict::Local(NO_ALLOWED_DESTINATION))
        } else {
            Some(
                examine(
                    state.semantic_scanner.as_deref(),
                    policy.egress_mode,
                    &body,
                    raw_len,
                    &mut seen,
                )
                .await,
            )
        }
    } else {
        Some(Verdict::Local(POLICY_UNAVAILABLE))
    };

    egress.audit.kinds = seen.kinds;
    match verdict {
        None => {}
        Some(Verdict::Local(reason)) => {
            egress.audit.reason = Some(reason);
            if named.is_some() {
                use_local_model(parsed, &mut body, local_role);
            }
        }
        Some(Verdict::Verbatim) => {
            egress.allowed = Some(allowed);
            egress.named = named.is_some();
        }
        Some(Verdict::Redacted(redacted, table)) => {
            body = redacted;
            egress.allowed = Some(allowed);
            egress.named = named.is_some();
            egress.audit.placeholders = table.placeholder_count() as u64;
            egress.table = Some(table);
        }
    }
    // 点名和声明复杂一样是「需要外部模型」，由路由策略的同一条规则决定能去哪些层。
    if egress.named {
        parsed.task.complexity = Some(Complexity::Complex);
    }
    let scanned = seen.response.is_some();
    let inspection = Inspection {
        response: seen.response.unwrap_or(InspectResponse {
            sensitivity: Sensitivity::S3,
            findings: Vec::new(),
            action: InspectAction::Block,
        }),
        effective: if egress.allowed.is_some() {
            PrivacyClass::Any
        } else {
            PrivacyClass::LocalOnly
        },
        tightened: egress.audit.reason == Some(TIGHTENED_BY_CONTENT),
        killed: false,
        failed: false,
        uninspectable: false,
        scanned,
        policy_reason: egress.audit.reason,
    };
    Admitted {
        body,
        inspection,
        egress: Some(egress),
    }
}

/// 设计 §3 第 5–8 步。
async fn examine(
    scanner: Option<&dyn SemanticScanner>,
    mode: EgressMode,
    body: &Value,
    raw_len: usize,
    seen: &mut Seen,
) -> Verdict {
    let ctx = InspectCtx {
        declared: PrivacyClass::Any,
        remote_allowed: true,
        redact_consent: true,
        max_input_utf16: DEFAULT_MAX_INPUT_UTF16,
    };
    let copy = body.clone();
    let scanned = off_worker(raw_len, move || {
        #[cfg(test)]
        tests::fail_scan_on_request(&copy);
        let document = Document::read(copy);
        let scan = inspect_segments(&document.segments(), &ctx);
        (document, scan)
    })
    .await;
    let Ok((document, scan)) = scanned else {
        return Verdict::Local(INSPECT_FAILED);
    };
    seen.response = Some(scan.response.clone());
    seen.count(scan.hits.iter().map(|hit| EntityKind::Rule(hit.kind)));
    if let Some(reason) = rule_reason(&document, &scan) {
        return Verdict::Local(reason);
    }

    let semantic = match scanner {
        Some(scanner) => scanner.scan(&document.segments()).await,
        None => Err(SemanticScanError),
    };
    let Ok(semantic) = semantic else {
        return Verdict::Local(SEMANTIC_CHECK_UNAVAILABLE);
    };
    let kinds = semantic.iter().map(|hit| EntityKind::Semantic(hit.kind));
    seen.count(kinds.clone());
    if kinds.clone().any(|kind| !kind.is_redactable()) {
        return Verdict::Local(TIGHTENED_BY_CONTENT);
    }
    if scan.hits.is_empty() && semantic.is_empty() {
        return Verdict::Verbatim;
    }
    if mode == EgressMode::Block {
        return Verdict::Local(EGRESS_BLOCKED_BY_POLICY);
    }
    let redacted = off_worker(raw_len, move || {
        let redaction = redact_segments(&document.segments(), &scan, &semantic, &ctx)?;
        Ok((document.write_back(redaction.texts), redaction.table))
    })
    .await;
    match redacted {
        Ok(Ok((body, table))) => Verdict::Redacted(body, table),
        Ok(Err(RedactError::AlwaysBlocked)) => Verdict::Local(TIGHTENED_BY_CONTENT),
        // L0 的位置来自扫描器自己，越界的只会是 L1 给的：它的结果不能用。
        Ok(Err(RedactError::InvalidSpan)) => Verdict::Local(SEMANTIC_CHECK_UNAVAILABLE),
        Ok(Err(RedactError::ResidualFinding | RedactError::NotRedactable)) => {
            Verdict::Local(REDACTION_RESIDUAL)
        }
        Err(()) => Verdict::Local(INSPECT_FAILED),
    }
}

/// 只看 L0 就要改本机的原因。
fn rule_reason(document: &Document, scan: &SegmentScan) -> Option<&'static str> {
    if scan.status == ScanStatus::InputTooLarge {
        Some(INPUT_TOO_LARGE)
    } else if document.opaque || scan.status == ScanStatus::OpaqueDataUrl {
        Some(UNINSPECTABLE_CONTENT)
    } else if scan
        .hits
        .iter()
        .any(|hit| !EntityKind::Rule(hit.kind).is_redactable())
    {
        Some(TIGHTENED_BY_CONTENT)
    } else {
        None
    }
}

impl Seen {
    fn count(&mut self, kinds: impl Iterator<Item = EntityKind>) {
        for kind in kinds {
            *self.kinds.entry(kind.as_str().to_string()).or_insert(0) += 1;
        }
    }
}

/// 小正文就地处理，大的放到阻塞线程池。
async fn off_worker<T: Send + 'static>(
    size: usize,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ()> {
    if size < OFF_WORKER_BYTES {
        return Ok(work());
    }
    tokio::task::spawn_blocking(work).await.map_err(|_| ())
}

/// 全部同名头，按逗号拆开。读不懂的值忽略：这个头只能收窄。
fn requested_destinations(headers: &HeaderMap) -> BTreeSet<&str> {
    headers
        .get_all(HEADER_DESTINATIONS)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .collect()
}

/// `model` 点名的外部候选；有本机候选也叫这个名字就不算点名。
fn named_externals(state: &AppState, body: &Value) -> Option<BTreeSet<String>> {
    let model = body.get("model").and_then(Value::as_str)?;
    let mut externals = BTreeSet::new();
    for card in state.role_bound_cards().iter() {
        let bound = dispatch::role_models(card)
            .is_ok_and(|models| models.values().any(|bound| bound == model));
        if card.provider.id != model && !bound {
            continue;
        }
        if !dispatch::is_external(card) {
            return None;
        }
        externals.insert(card.provider.id.clone());
    }
    // 写的就是某个 provider id 时只认它，不带上恰好绑了同名模型的别家。
    if externals.contains(model) {
        externals.retain(|id| id == model);
    }
    (!externals.is_empty()).then_some(externals)
}

/// 点名外部模型的请求改本机：换成本机对应角色的模型，外部模型名不发给本机引擎。
fn use_local_model(parsed: &mut ParsedProfile, body: &mut Value, role: Role) {
    parsed.role = Some(role);
    body["model"] = Value::from(format!("idoris/{}", role.as_str()));
}

/// 一个入口能把请求交给哪些外部候选。
pub(crate) struct Exit<'a> {
    pub path: &'a str,
    pub request_id: Option<&'a str>,
    pub resident_only: bool,
    /// 这个入口能不能给付费的上游结算；不能就不把付费的外部候选算进来，否则选中它只会得到 503。
    pub settles_paid: bool,
    pub completion_tokens: u64,
}

impl Egress {
    pub(crate) fn external_route(&self) -> Option<ExternalRoute<'_>> {
        self.allowed
            .as_ref()
            .map(|allowed_destinations| ExternalRoute {
                allowed_destinations,
            })
    }

    pub(crate) fn allows(&self, provider_id: &str) -> bool {
        self.allowed
            .as_ref()
            .is_some_and(|allowed| allowed.contains(provider_id))
    }

    /// 从路由策略给出的候选里去掉这个请求不能用的。
    pub(crate) fn retain_candidates(&self, cards: &mut Vec<ComponentCard>, exit: &Exit<'_>) {
        if self.allowed.is_none() {
            return;
        }
        cards.retain(|card| {
            if !dispatch::is_external(card) {
                return !self.named;
            }
            let cost = &card.provider.cost;
            let free = cost.input_per_m == 0.0 && cost.output_per_m == 0.0;
            self.allows(&card.provider.id) && (free || exit.settles_paid)
        });
    }

    /// 点名的外部模型此刻用不上（路由策略不让去、熔断、这个入口接不上）就改由本机模型处理。
    /// 在选路之前调用；正文仍是同一份，回填照旧。
    pub(crate) fn settle_named(
        &mut self,
        state: &AppState,
        parsed: &mut ParsedProfile,
        body: &mut Value,
        exit: &Exit<'_>,
    ) {
        if !self.named {
            return;
        }
        let mut cards =
            dispatch::policy_cards(&state.role_bound_cards(), &state.routing_policy, parsed).cards;
        if exit.resident_only {
            cards.retain(dispatch::is_resident_http_service);
        }
        self.retain_candidates(&mut cards, exit);
        let mut blocked = state.proxy.blocked_cards(&cards);
        state.proxy.unmask_idempotent_bindings(
            &cards,
            &mut blocked,
            parsed.tenant_id.as_deref(),
            exit.request_id,
            exit.path,
        );
        let usable = dispatch::select_with_gate_snapshot_and_completion(
            &cards,
            parsed,
            "",
            None,
            &BTreeSet::new(),
            &blocked,
            exit.completion_tokens,
            false,
            self.external_route(),
        )
        .is_ok();
        if !usable {
            self.allowed = None;
            self.named = false;
            parsed.task.privacy = Some(PrivacyClass::LocalOnly);
            parsed.task.complexity = self.declared_complexity;
            use_local_model(parsed, body, self.local_role);
        }
    }

    /// 正文马上要交给 `card`。返回之前记下的目的地，没发成时交给 [`Self::not_sent`]。
    pub(crate) fn sending(&self, card: &ComponentCard) -> Option<String> {
        let mut destination = self.audit.destination();
        let before = destination.clone();
        if dispatch::is_external(card) {
            *destination = Some(card.provider.id.clone());
        }
        before
    }

    /// 代理那次发送的结局：确定没发出去就不算外发；命中缓存算在当初发往的目的地上。
    pub(crate) fn settled(&self, card: &ComponentCard, execution: ExecutionDisposition) {
        match execution {
            ExecutionDisposition::NotExecuted => self.not_sent(None),
            ExecutionDisposition::Replay => {
                self.sending(card);
            }
            _ => {}
        }
    }

    /// 刚才那次没有离开本机。
    pub(crate) fn not_sent(&self, before: Option<String>) {
        *self.audit.destination() = before;
    }

    /// 处理函数的最外层：回填、响应头、审计。
    pub(crate) async fn finish(self, response: Response) -> Response {
        let Self {
            mut audit,
            wire,
            table,
            ..
        } = self;
        let (mut parts, mut body) = response.into_parts();
        audit.write_headers(&mut parts.headers);
        let streamed =
            parts.extensions.get::<Streamed>().is_some() || is_event_stream(&parts.headers);
        let failed = Arc::new(AtomicBool::new(false));
        if let Some(table) = table {
            parts.headers.remove(header::CONTENT_LENGTH);
            if streamed {
                body = restore::streamed(table, wire, body, failed.clone());
            } else {
                body = match restore::buffered(table, wire, body).await {
                    Ok(restored) => restored,
                    Err(()) => {
                        audit.reason = Some(restore::RESTORE_FAILED);
                        parts.status = StatusCode::BAD_GATEWAY;
                        parts.headers.insert(
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("application/json"),
                        );
                        crate::error_envelope(
                            StatusCode::BAD_GATEWAY,
                            restore::RESTORE_FAILED,
                            restore::RESTORE_FAILED_MESSAGE,
                        )
                        .into_body()
                    }
                };
            }
        }
        if streamed {
            let recorded = audit_body::finalize_stream(body.into_data_stream(), move |_| {
                if failed.load(Ordering::Acquire) {
                    audit.reason = Some(restore::RESTORE_FAILED);
                }
                audit.write();
            });
            body = Body::from_stream(recorded);
        } else if let Some(written) = audit.write() {
            let _ = written.await;
        }
        Response::from_parts(parts, body)
    }
}

/// 代理按流转发的响应。上游的 Content-Type 可能标错，不能只看它。
#[derive(Clone, Copy)]
pub(crate) struct Streamed;

/// 收尾：写过策略的统一回填、加头、写审计，其余原样返回。
pub(crate) async fn finish(egress: Option<Egress>, response: Response) -> Response {
    match egress {
        Some(egress) => egress.finish(response).await,
        None => response,
    }
}

fn is_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        })
}

/// 一个请求恰好一条审计：正常结束时写，没来得及写就被丢掉（调用方挂断）由 `Drop` 写。
struct Audit {
    /// 写过之后是 `None`。
    store: Option<Arc<PrivacyStore>>,
    failures: Arc<AtomicU64>,
    tenant: String,
    request_id: String,
    kinds: BTreeMap<String, u64>,
    reason: Option<&'static str>,
    /// 正文里的占位符个数。
    placeholders: u64,
    /// 正文实际发往的外部目的地。
    destination: Mutex<Option<String>>,
}

impl Audit {
    fn destination(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.destination
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn outcome(&self) -> PrivacyOutcome {
        if self.destination().is_none() {
            PrivacyOutcome::Local
        } else if self.placeholders > 0 {
            PrivacyOutcome::Redacted
        } else {
            PrivacyOutcome::External
        }
    }

    fn write_headers(&self, headers: &mut HeaderMap) {
        let outcome = self.outcome();
        headers.insert(HEADER_OUTCOME, HeaderValue::from_static(outcome.as_str()));
        if let Some(reason) = self.reason {
            headers.insert(HEADER_PRIVACY_REASON, HeaderValue::from_static(reason));
        }
        let redacted = match outcome {
            PrivacyOutcome::Redacted => self.placeholders,
            PrivacyOutcome::Local | PrivacyOutcome::External => 0,
        };
        headers.insert(HEADER_REDACTED, HeaderValue::from(redacted));
        // 设计 §8 第 5 条：审计里的 request_id 与这个响应头相同。
        if let Ok(value) = HeaderValue::from_str(&self.request_id) {
            headers.insert(HEADER_REQUEST_ID, value);
        }
    }

    fn write(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let store = self.store.take()?;
        let failures = self.failures.clone();
        let tenant = std::mem::take(&mut self.tenant);
        let outcome = self.outcome();
        let destination = self.destination().take();
        let audit = NewPrivacyAudit {
            ts_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
                .unwrap_or(0),
            request_id: std::mem::take(&mut self.request_id),
            outcome,
            destination,
            kinds: std::mem::take(&mut self.kinds),
            reason: self.reason.map(str::to_string),
        };
        let work = move || {
            if store.append_audit(&tenant, &audit).is_err() {
                failures.fetch_add(1, Ordering::Relaxed);
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => Some(runtime.spawn_blocking(work)),
            Err(_) => {
                work();
                None
            }
        }
    }
}

impl Drop for Audit {
    fn drop(&mut self) {
        self.write();
    }
}
