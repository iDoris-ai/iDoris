//! Local dispatch: `idoris_policy::decide()` → (if needed) `Supervisor`
//! load → `Supervisor` chat. This crate's decision pipeline (R2-B) and
//! model-management Supervisor (R2-A) are both Rust-native additions with
//! no 1:1 TS "dispatch.ts" to port against for the actual local-execution
//! steps — only the response-header contract (interface spec §3.12) is
//! shared ground truth, and that's applied by the axum handler in `lib.rs`
//! that calls `dispatch_local`, not here (this module has no axum/HTTP
//! dependency on purpose, so it's testable without spinning up the app).

use std::collections::BTreeSet;
use std::sync::Arc;

use idoris_backend::{
    BackendError, BackendStatus, ChatMessage, ChatRequest, ChatResponse, SupervisorHandle,
};
use idoris_contracts::ComponentCard;
use idoris_contracts::load_policy::{Admission, Keepalive, LoadMode, LoadPolicy};
use idoris_contracts::provider::Locality;
use idoris_policy::{
    AdmissionStatus, Card, Decision, ExternalRoute, PolicyCtx, ROLES, ReasonCode, Rejection,
    RequestProfile, effective_served_locality,
};
use idoris_tenancy::budget::{BudgetError, BudgetLedger, ReservationId};
use tokio_util::sync::CancellationToken;

use crate::budget;
use crate::profile::ParsedProfile;

/// The single lifecycle Supervisor and the backend identity it executes.
/// Keep these together so replacing a card cannot silently retarget dispatch.
#[derive(Debug, Clone)]
pub struct BoundSupervisor {
    handle: SupervisorHandle,
    provider_id: String,
    endpoint: String,
    locality: Locality,
    admission_model: Option<(String, f64)>,
}

impl BoundSupervisor {
    pub(crate) fn new(card: &ComponentCard, handle: SupervisorHandle) -> Self {
        Self {
            handle,
            provider_id: card.provider.id.clone(),
            endpoint: card.endpoint.clone(),
            locality: card.provider.locality,
            admission_model: None,
        }
    }

    pub(crate) fn with_admission_model(
        mut self,
        model_id: impl Into<String>,
        memory_gb: f64,
    ) -> Self {
        self.admission_model = Some((model_id.into(), memory_gb));
        self
    }

    pub(crate) fn provider_id(&self) -> &str {
        &self.provider_id
    }

    pub(crate) async fn status(&self) -> Result<BackendStatus, BackendError> {
        self.handle.status().await
    }

    pub(crate) async fn is_ready(&self, model_id: &str) -> Result<bool, BackendError> {
        self.handle.is_ready(model_id).await
    }

    /// 引擎进程被换掉了（IDORIS-CORE S6，引擎管理器调用）：让 Supervisor 的账本跟上，见
    /// [`idoris_backend::SupervisorHandle::engine_replaced`]。一个绝对的截止时间管入队、等安静、回答；到点还没开始的复位被 Supervisor
    /// 丢弃，什么也不改（Codex 终审 M5）。见 [`idoris_backend::SupervisorHandle::engine_replaced_before`]。
    pub(crate) async fn engine_replaced_before(
        &self,
        sample: bool,
        deadline: std::time::Instant,
    ) -> Result<(), BackendError> {
        self.handle.engine_replaced_before(sample, deadline).await
    }

    /// 关 Supervisor 的门（引擎管理器在停止、替换引擎之前调用）：之后新的加载、卸载、聊天一律被拒绝，已经准入的做到完。见
    /// [`idoris_backend::SupervisorHandle::close_admission`]。
    pub(crate) async fn close_admission(&self) -> Result<(), BackendError> {
        self.handle.close_admission().await
    }

    /// 开门（账本复位之后）。见 [`idoris_backend::SupervisorHandle::reopen_admission`]。
    pub(crate) async fn reopen_admission(&self) -> Result<(), BackendError> {
        self.handle.reopen_admission().await
    }

    /// 没有在途的加载与聊天了吗（关门之后才算「排空」）。见 [`idoris_backend::SupervisorHandle::is_quiescent`]。
    pub(crate) async fn is_quiescent(&self) -> Result<bool, BackendError> {
        self.handle.is_quiescent().await
    }

    /// Constructs the adapter from the same card used for the binding. The load fence lives under the state
    /// directory resolved from `IDORIS_STATE_DIR` / `HOME`; tests use [`Self::spawn_omlx_in_state_dir`].
    pub fn spawn_omlx(card: &ComponentCard) -> Result<Self, String> {
        Self::spawn_omlx_with(card, None)
    }

    /// [`Self::spawn_omlx`] with an explicit state directory: the load fence is
    /// `idoris_upstream::omlx::load_fence_path_in(state_dir, <card endpoint>)`, so nothing is read from or written
    /// under the real user state directory (an in-process caller cannot change the process environment).
    pub fn spawn_omlx_in_state_dir(
        card: &ComponentCard,
        state_dir: &std::path::Path,
    ) -> Result<Self, String> {
        Self::spawn_omlx_with(card, Some(state_dir))
    }

    fn spawn_omlx_with(
        card: &ComponentCard,
        state_dir: Option<&std::path::Path>,
    ) -> Result<Self, String> {
        // 与生产同一条构造路径（`idoris_upstream::factory`）：这张卡能不能带 key 按代理同一个判据（`models::is_loopback_omlx`）
        // 定；能带的，每个请求按引擎管理器此刻的登记取 key，引擎换了、停了、端口换了主人，之前读到的 key 都不能再用；不能带的，
        // 什么 key 都不发。
        let mut adapter = idoris_upstream::factory::create_omlx_adapter(card)
            .map_err(|err| format!("无法构造 oMLX 适配器（{}）：{err}", card.provider.id))?;
        if let Some(state_dir) = state_dir {
            let fence = idoris_upstream::omlx::load_fence_path_in(state_dir, &card.endpoint)
                .map_err(|err| format!("无法确定加载围栏路径（{}）：{err}", card.provider.id))?;
            adapter = adapter.with_load_fence_path(fence);
        }
        let handle = idoris_backend::Supervisor::spawn(
            std::sync::Arc::new(adapter),
            idoris_backend::SupervisorConfig::default(),
        )
        .map_err(|err| format!("无法启动 Supervisor（{}）：{err}", card.provider.id))?;
        Ok(Self::new(card, handle))
    }

    pub(crate) fn matches(&self, card: &ComponentCard) -> bool {
        self.provider_id == card.provider.id
            && self.endpoint == card.endpoint
            && self.locality == card.provider.locality
    }
}

/// Apply the YAML policy before either execution path selects a candidate.
/// Privacy and deterministic selection remain enforced by the policy pipeline;
/// `capability` and `load` are metadata until their dedicated tasks wire them.
#[derive(Debug, Clone)]
pub struct PolicyCards {
    pub cards: Vec<ComponentCard>,
    pub route: crate::routing_policy::RouteDecision,
}

pub fn policy_cards(
    cards: &[ComponentCard],
    policy: &idoris_contracts::RoutingPolicy,
    profile: &ParsedProfile,
) -> PolicyCards {
    let route = crate::routing_policy::decide(policy, &profile.task);
    let cards = cards
        .iter()
        .filter(|card| route.tiers.contains(&card.provider.tier))
        .cloned()
        .collect();
    PolicyCards { cards, route }
}

/// Fallback for a card that doesn't declare its own `load_policy` — cards
/// should normally declare one (interface spec §3.3); this only covers one
/// that omits it, so a missing field doesn't turn into a panic/`expect`.
pub(crate) fn default_load_policy() -> LoadPolicy {
    LoadPolicy {
        mode: LoadMode::OnDemand,
        keepalive: Keepalive::IdleTtl { idle_ttl_s: 300 },
        admission: Admission::Coexist,
    }
}

/// Operator-owned backend model identities, independent of recommendation IDs.
/// Missing configuration means no role eligibility; malformed configuration is
/// rejected at startup and fails closed for programmatically supplied cards.
pub(crate) fn role_models(
    component: &ComponentCard,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let Some(value) = component
        .extensions
        .as_ref()
        .and_then(|e| e.get("idoris_role_models"))
    else {
        return Ok(Default::default());
    };
    if component.provider.id == idoris_policy::SUBSCRIPTION_PROVIDER_ID {
        return Err("idoris_role_models is unsupported on subscription providers".into());
    }
    let models: std::collections::BTreeMap<String, String> =
        serde_json::from_value(value.clone()).map_err(|e| format!("idoris_role_models: {e}"))?;
    for (role, model) in &models {
        if !ROLES.iter().any(|r| r.as_str() == role) || !is_valid_bound_model_id(model) {
            return Err(format!("invalid idoris_role_models binding for {role:?}"));
        }
    }
    Ok(models)
}

/// 角色绑定里一个模型 id 的字符规则（组件卡的 `idoris_role_models` 与 `PUT /admin/api/v1/roles/{role}` 共用）：非空、
/// 首尾没有空白、没有控制字符，也不是 `idoris/<role>` 别名。
pub(crate) fn is_valid_bound_model_id(model: &str) -> bool {
    !model.trim().is_empty()
        && model == model.trim()
        && !model.chars().any(char::is_control)
        && matches!(idoris_policy::parse_model_role(model), Ok(None))
}

// Subscription executes the authorized runtime's fixed model, not an HTTP
// model target. Preserve its legacy role eligibility only without a mapping.
fn fixed_subscription_roles(component: &ComponentCard) -> bool {
    matches!(
        crate::subscription::card::classify_subscription_card(component),
        Ok(crate::subscription::card::CardBoundary::Subscription)
    ) && !component
        .extensions
        .as_ref()
        .is_some_and(|extensions| extensions.contains_key("idoris_role_models"))
}

/// 交给它处理就算外发：不是可信本机（局域网、订阅中转、云端都算外部）。
pub(crate) fn is_external(component: &ComponentCard) -> bool {
    !idoris_policy::privacy::is_local_capable(&candidate(component, "", 0))
}

fn candidate(component: &ComponentCard, prompt: &str, completion: u64) -> Card {
    let models = role_models(component).unwrap_or_default();
    Card {
        component: component.clone(),
        roles: ROLES
            .iter()
            .copied()
            .filter(|r| {
                r.is_catalog_role()
                    && (fixed_subscription_roles(component) || models.contains_key(r.as_str()))
            })
            .collect(),
        experiment: false,
        min_ram_gb: 0.0,
        estimated_cost_minor: if is_resident_http_service(component) {
            budget::estimate_cost_minor_with_completion(
                &component.provider.cost,
                prompt,
                completion,
            )
        } else {
            budget::estimate_cost_minor(&component.provider.cost, prompt)
        },
        admission_status: AdmissionStatus::Ready,
    }
}

/// A local backend failure, or a budget-ledger failure gating a selected
/// candidate — both only occur after a candidate was already chosen.
#[derive(Debug)]
pub enum DispatchFailure {
    Backend(BackendError),
    Budget(BudgetError),
}

/// What [`dispatch_local`] returns on a successful `decide()`.
/// `served_locality` is set even when `result` is `Err` (interface spec
/// §3.12). `actual_cost_minor` is `Some` only after a successful `settle`
/// on a paid candidate — `None` for free/failed/settle-also-failed
/// (best-effort; the response still succeeds either way).
#[derive(Debug)]
pub struct ChatOutcome {
    pub decision: Decision,
    pub served_locality: Locality,
    pub result: Result<ChatResponse, DispatchFailure>,
    pub actual_cost_minor: Option<i64>,
}

#[derive(Debug)]
pub enum DispatchError {
    /// `decide()` rejected the request before any candidate was chosen —
    /// no backend was contacted, no `X-iDoris-Served-Locality` applies.
    Rejection(Rejection),
    /// Defensive-only: `decide()` returned a `chosen_id` absent from the
    /// candidate slice it was itself given. Should be unreachable by
    /// construction; kept as a typed error instead of `expect()` so a
    /// latent bug fails closed with a 500, never a panic.
    Internal(String),
}

#[derive(Debug)]
pub(crate) enum ObservedDispatchError {
    Dispatch(DispatchError),
    EventLogUnavailable,
}

impl From<DispatchError> for ObservedDispatchError {
    fn from(value: DispatchError) -> Self {
        Self::Dispatch(value)
    }
}

/// What [`select`] returns: everything a caller needs to route between the
/// two request-execution paths (R2-G) *before* committing to either one.
#[derive(Debug, Clone)]
pub struct Selected {
    pub decision: Decision,
    pub served_locality: Locality,
    pub card: ComponentCard,
    pub load_policy: LoadPolicy,
    pub estimated_cost_minor: i64,
}

/// Runs `decide()` and resolves the chosen candidate — the same selection
/// step [`dispatch_local`] runs internally, factored out so a caller can
/// inspect *which* candidate would be used without committing to the
/// Supervisor execution path. R2-G: a chosen candidate whose
/// `load_policy.mode` is [`LoadMode::Resident`] and whose `form` is
/// `http_service` is a generic OpenAI-compatible backend (including a
/// conformance fixture pointing at a fake upstream) — the caller forwards
/// to it directly via `proxy::ChatProxy` instead of calling
/// [`dispatch_local`], which always goes through the Supervisor and is only
/// correct for a real oMLX-shaped backend (`LoadMode::OnDemand`/
/// `EvictToLoad`, needing an explicit load/unload lifecycle a plain HTTP
/// passthrough backend has no equivalent of — see `proxy.rs`'s module doc).
///
/// Known, accepted duplication: [`dispatch_local`] calls `decide()` again
/// internally rather than taking a pre-computed [`Selected`] — avoiding a
/// larger signature change to an already width-tested function for this PR.
/// `decide()` is a small, pure, side-effect-free function over an in-memory
/// candidate list; the caller (`lib.rs`'s `chat_completions`) calls this
/// twice only on the Supervisor-path branch, never on the (more latency-
/// sensitive, real-network-call) proxy-path branch.
pub fn select(
    cards: &[ComponentCard],
    profile: &ParsedProfile,
    prompt: &str,
) -> Result<Selected, DispatchError> {
    select_with_affinity(cards, profile, prompt, None)
}

pub fn select_with_affinity(
    cards: &[ComponentCard],
    profile: &ParsedProfile,
    prompt: &str,
    affinity_key: Option<&str>,
) -> Result<Selected, DispatchError> {
    select_with_affinity_and_ready(cards, profile, prompt, affinity_key, &BTreeSet::new())
}

pub fn select_with_affinity_and_ready(
    cards: &[ComponentCard],
    profile: &ParsedProfile,
    prompt: &str,
    affinity_key: Option<&str>,
    ready_provider_ids: &BTreeSet<String>,
) -> Result<Selected, DispatchError> {
    select_with_gate_snapshot(
        cards,
        profile,
        prompt,
        affinity_key,
        ready_provider_ids,
        &vec![false; cards.len()],
        false,
    )
}

/// Two policy passes over one immutable, positional readiness snapshot.
/// Only resident HTTP can fall back to the final atomic send refusal.
pub(crate) fn select_with_gate_fallback(
    cards: &[ComponentCard],
    profile: &ParsedProfile,
    prompt: &str,
    affinity_key: Option<&str>,
    ready_provider_ids: &BTreeSet<String>,
    blocked: &[bool],
    content_tightened: bool,
) -> Result<Selected, DispatchError> {
    select_with_gate_fallback_and_completion(
        cards,
        profile,
        prompt,
        affinity_key,
        ready_provider_ids,
        blocked,
        budget::RESERVED_COMPLETION_TOKENS,
        content_tightened,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn select_with_gate_fallback_and_completion(
    cards: &[ComponentCard],
    profile: &ParsedProfile,
    prompt: &str,
    affinity_key: Option<&str>,
    ready_provider_ids: &BTreeSet<String>,
    blocked: &[bool],
    completion: u64,
    content_tightened: bool,
    external: Option<ExternalRoute<'_>>,
) -> Result<Selected, DispatchError> {
    match select_with_gate_snapshot_and_completion(
        cards,
        profile,
        prompt,
        affinity_key,
        ready_provider_ids,
        blocked,
        completion,
        content_tightened,
        external,
    ) {
        Err(DispatchError::Rejection(_)) => {
            let fallback: Vec<bool> = cards
                .iter()
                .zip(blocked)
                .map(|(card, blocked)| *blocked && !is_resident_http_service(card))
                .collect();
            select_with_gate_snapshot_and_completion(
                cards,
                profile,
                prompt,
                affinity_key,
                ready_provider_ids,
                &fallback,
                completion,
                content_tightened,
                external,
            )
        }
        result => result,
    }
}

pub(crate) fn select_with_gate_snapshot(
    cards: &[ComponentCard],
    profile: &ParsedProfile,
    prompt: &str,
    affinity_key: Option<&str>,
    ready_provider_ids: &BTreeSet<String>,
    blocked: &[bool],
    content_tightened: bool,
) -> Result<Selected, DispatchError> {
    select_with_gate_snapshot_and_completion(
        cards,
        profile,
        prompt,
        affinity_key,
        ready_provider_ids,
        blocked,
        budget::RESERVED_COMPLETION_TOKENS,
        content_tightened,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn select_with_gate_snapshot_and_completion(
    cards: &[ComponentCard],
    profile: &ParsedProfile,
    prompt: &str,
    affinity_key: Option<&str>,
    ready_provider_ids: &BTreeSet<String>,
    blocked: &[bool],
    completion: u64,
    content_tightened: bool,
    external: Option<ExternalRoute<'_>>,
) -> Result<Selected, DispatchError> {
    assert_eq!(
        cards.len(),
        blocked.len(),
        "gate snapshot must match candidate slice"
    );
    let candidates: Vec<Card> = cards
        .iter()
        .zip(blocked)
        .filter(|(card, _)| {
            role_models(card).is_ok_and(|models| {
                profile.role.is_none_or(|role| {
                    fixed_subscription_roles(card) || models.contains_key(role.as_str())
                })
            })
        })
        .map(|(c, blocked)| {
            let mut card = candidate(c, prompt, completion);
            if *blocked {
                card.admission_status = AdmissionStatus::Blocked;
            }
            card
        })
        .collect();
    // Inspection has already written the effective floor onto the profile so
    // intent detection cannot see `any`. The tightening reason only fires when
    // decide still sees the declared `any` floor plus `content_tightening`.
    let mut task = profile.task.clone();
    let content_tightening = content_tightened.then(|| {
        task.privacy = Some(idoris_contracts::common::PrivacyClass::Any);
        idoris_contracts::common::PrivacyClass::LocalOnly
    });
    let request_profile = RequestProfile {
        task,
        role: profile.role,
        tenant_id: profile.tenant_id.clone(),
        content_tightening,
    };
    let ctx = PolicyCtx {
        min_ram_gb: None,
        budget: None,
        external,
    };
    let (decision, chosen) = idoris_policy::pipeline::decide_with_affinity_and_ready_selected(
        &request_profile,
        &candidates,
        &ctx,
        affinity_key,
        ready_provider_ids,
    )
    .map_err(DispatchError::Rejection)?;
    let served_locality = effective_served_locality(chosen);
    let load_policy = chosen
        .component
        .load_policy
        .unwrap_or_else(default_load_policy);
    let estimated_cost_minor = chosen.estimated_cost_minor.unwrap_or(0);
    Ok(Selected {
        decision,
        served_locality,
        card: chosen.component.clone(),
        load_policy,
        estimated_cost_minor,
    })
}

/// Whether `card` should be forwarded directly (R2-G's `proxy::ChatProxy`)
/// rather than dispatched through the Supervisor — see [`select`]'s doc.
pub fn is_resident_http_service(card: &ComponentCard) -> bool {
    card.form == idoris_contracts::component_card::Form::HttpService
        && card
            .load_policy
            .is_some_and(|lp| lp.mode == LoadMode::Resident)
}

/// Resolve the exact model id that lifecycle dispatch will execute for a
/// selected provider. Readiness affinity must use this same identity so it
/// can never warm-match a different model than the one later loaded/chatted.
pub(crate) fn backend_model_id(
    profile: &ParsedProfile,
    requested_model: Option<&str>,
    card: &ComponentCard,
) -> Result<String, DispatchError> {
    match profile.role {
        None => Ok(requested_model.unwrap_or(&card.provider.id).to_string()),
        Some(role) => role_models(card)
            .ok()
            .and_then(|models| models.get(role.as_str()).cloned())
            .ok_or(DispatchError::Rejection(Rejection::NoEligibleCandidate {
                stage: idoris_policy::Stage::RoleCapability,
            })),
    }
}

/// RAII guard: on `Drop`, releases the reservation unless [`Self::take`]
/// already removed it. This covers two cases a scattering of explicit
/// `release()` calls at each early-`return` site cannot: an `Err` return
/// (the ordinary case) *and* this whole `async fn`'s future being dropped
/// mid-`.await` — a client disconnecting mid-request, or the task being
/// cancelled some other way. Rust's cancellation model is drop-based: no
/// code "after" an interrupted `.await` point ever runs, but every live
/// value's `Drop` impl still does, which is exactly what a reservation
/// leaking real budget on a lost connection needs (R0 finding: the TS
/// reference's `req.on("close")` cancellation listener never actually
/// fires, since by the time it's attached the request body — and with it,
/// that stream's own `close` — has already completed; this guard doesn't
/// depend on any such listener at all).
pub(crate) struct ReservationGuard<'a> {
    ledger: Option<&'a BudgetLedger>,
    tenant_id: Option<&'a str>,
    id: Option<ReservationId>,
    release_on_drop: bool,
}

impl<'a> ReservationGuard<'a> {
    pub(crate) fn reserve(
        ledger: Option<&'a BudgetLedger>,
        tenant_id: Option<&'a str>,
        identity: &budget::BudgetIdentity,
        provider_id: &str,
        estimated_cost_minor: i64,
    ) -> Result<Self, BudgetError> {
        let id = match ledger {
            Some(ledger) => Some(budget::reserve(
                ledger,
                tenant_id,
                identity,
                provider_id,
                estimated_cost_minor,
            )?),
            None if budget::is_paid(Some(estimated_cost_minor)) => {
                return Err(budget::ledger_unavailable_error(
                    tenant_id,
                    identity,
                    provider_id,
                ));
            }
            None => None,
        };
        Ok(Self {
            ledger,
            tenant_id,
            id,
            release_on_drop: true,
        })
    }

    /// In-memory placeholder. It does not insert a ledger row, so a later
    /// paid `reserve` remains the only row for that request.
    pub(crate) fn vacant(ledger: Option<&'a BudgetLedger>, tenant_id: Option<&'a str>) -> Self {
        Self {
            ledger,
            tenant_id,
            id: None,
            release_on_drop: true,
        }
    }

    /// Takes the id for settling — after this, `Drop` is a no-op.
    pub(crate) fn take(&mut self) -> Option<ReservationId> {
        self.id.take()
    }

    /// Settles a completed request using the ledger's replay-safe path.
    /// `None` means this guard never held a real reservation.
    pub(crate) fn settle_replayable(
        &mut self,
        actual_cost_minor: i64,
    ) -> Result<Option<i64>, BudgetError> {
        match (self.ledger, self.take()) {
            (Some(ledger), Some(id)) => {
                budget::settle_replayable(ledger, self.tenant_id, &id, actual_cost_minor).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Disarms Drop without releasing the reservation. Use only when an
    /// upstream call completed but its actual cost cannot be established;
    /// retaining the reservation until its TTL expires is safer than
    /// silently declaring the paid call free.
    pub(crate) fn retain_until_expiry(&mut self) {
        let _ = self.take();
    }

    /// Once a paid POST may have crossed the process boundary, dropping the
    /// caller future must not turn an uncertain execution into a free call.
    pub(crate) fn retain_on_drop(&mut self) {
        self.release_on_drop = false;
    }

    /// Releases only when upstream execution is proven not to have happened
    /// (or this caller only observed a replay).
    pub(crate) fn release_now(&mut self) -> Result<(), BudgetError> {
        match (self.ledger, self.take()) {
            (Some(ledger), Some(id)) => budget::release(ledger, self.tenant_id, &id),
            _ => Ok(()),
        }
    }
}

impl Drop for ReservationGuard<'_> {
    fn drop(&mut self) {
        if self.release_on_drop
            && let (Some(ledger), Some(id)) = (self.ledger, self.id.take())
        {
            let _ = budget::release(ledger, self.tenant_id, &id);
        }
    }
}

/// Cancels `token` on `Drop` — the other half of the same fix: propagating
/// "this whole future was dropped" into the `CancellationToken` passed to
/// the Supervisor/upstream call, so an adapter that itself honors
/// cancellation (per [`idoris_backend::RuntimeAdapter::chat`]'s contract)
/// can stop early. Cancelling an already-completed call's token is a
/// harmless no-op, so this needs no "disarm" — unlike [`ReservationGuard`],
/// there's no outcome where cancelling *after* a normal finish is wrong.
///
/// The streamed path ([`dispatch_local_stream_observed`]) is the one
/// exception: the handler returns while the upstream stream is still live,
/// so it calls [`Self::disarm`] and hands the backend a child token that the
/// response body cancels on drop instead.
struct CancelOnDrop {
    token: CancellationToken,
    armed: bool,
}

impl CancelOnDrop {
    fn new(token: CancellationToken) -> Self {
        Self { token, armed: true }
    }

    /// Stops the Drop impl from cancelling `token` (the streamed path hands a
    /// child token to the backend and cancels that one on body drop instead).
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.token.cancel();
        }
    }
}

/// A budget reservation that moved out of the dispatch future into the
/// response body (wire contract 1.4.0, on_demand `stream=true`): the ledger
/// is shared through `AppState` as an `Arc`, so the guard can own it. A free
/// candidate may still hold a 0-amount reservation row (the ledger's
/// SpendGate gates even zero cost), so the stream settles it at 0 when the
/// body ends normally and releases it when the body is dropped mid-stream —
/// the same release/settle semantics as [`ReservationGuard`].
pub(crate) struct OwnedReservation {
    ledger: Option<Arc<BudgetLedger>>,
    tenant_id: Option<String>,
    id: Option<ReservationId>,
}

impl OwnedReservation {
    fn from_guard(
        guard: &mut ReservationGuard<'_>,
        ledger: Option<Arc<BudgetLedger>>,
        tenant_id: Option<String>,
    ) -> Self {
        debug_assert!(guard_ledger_matches(guard, &ledger));
        Self {
            ledger,
            tenant_id,
            id: guard.take(),
        }
    }

    /// Normal end of the stream: settle the reservation at 0 (the streamed
    /// path never charges — paid candidates are refused before dispatch) and
    /// disarm Drop.
    pub(crate) fn settle_zero(mut self) {
        if let (Some(ledger), Some(id)) = (&self.ledger, self.id.take()) {
            let _ = budget::settle(ledger, self.tenant_id.as_deref(), &id, 0);
        }
    }
}

impl Drop for OwnedReservation {
    fn drop(&mut self) {
        if let (Some(ledger), Some(id)) = (&self.ledger, self.id.take()) {
            let _ = budget::release(ledger, self.tenant_id.as_deref(), &id);
        }
    }
}

fn guard_ledger_matches(guard: &ReservationGuard<'_>, ledger: &Option<Arc<BudgetLedger>>) -> bool {
    match (guard.ledger, ledger) {
        (Some(guard_ledger), Some(arc)) => std::ptr::eq(guard_ledger, arc.as_ref()),
        (None, None) => true,
        _ => false,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DispatchInput<'a> {
    pub requested_model: Option<&'a str>,
    pub prompt: &'a str,
    pub affinity_key: Option<&'a str>,
}

impl<'a> DispatchInput<'a> {
    pub fn new(prompt: &'a str) -> Self {
        Self {
            requested_model: None,
            prompt,
            affinity_key: None,
        }
    }

    pub fn with_model(requested_model: Option<&'a str>, prompt: &'a str) -> Self {
        Self {
            requested_model,
            prompt,
            affinity_key: None,
        }
    }

    pub fn with_affinity(mut self, affinity_key: Option<&'a str>) -> Self {
        self.affinity_key = affinity_key;
        self
    }
}

/// Runs the local decision + execution path for one request: builds
/// decision-time [`Card`]s from explicitly configured role bindings, calls
/// [`idoris_policy::decide`], and reserves budget for a selected candidate
/// whenever a ledger is wired, including zero cost
/// (`SpendGate` is enforced by the ledger). With no ledger, paid candidates
/// fail closed and free candidates remain usable. Loads the chosen model
/// via the Supervisor if not already loaded, calls `chat`, then settles (success)
/// or releases (failure) the reservation. `prompt` is the caller's own
/// concatenated message text, passed in rather than recomputed here so
/// there's one place deciding how "the prompt" is derived from `messages`.
/// `cancel` is caller-owned (e.g. tied to the HTTP request's lifetime) --
/// this function additionally cancels it if its own future is dropped
/// mid-`.await` (see `CancelOnDrop`), so a caller doesn't have to get
/// that part right itself to still get correct propagation.
pub async fn dispatch_local(
    cards: &[ComponentCard],
    supervisor: Option<&BoundSupervisor>,
    budget_ledger: Option<&BudgetLedger>,
    profile: &ParsedProfile,
    input: DispatchInput<'_>,
    messages: Vec<ChatMessage>,
    cancel: CancellationToken,
) -> Result<ChatOutcome, DispatchError> {
    public_dispatch_result(
        dispatch_local_inner(
            LocalSelection::Cards(cards),
            LocalExecutionContext::new(supervisor, budget_ledger, None, None, None, None),
            profile,
            input,
            messages,
            cancel,
        )
        .await,
    )
}

/// Executes a selection the caller already computed with select().
/// The ordinary dispatch_local path remains available for callers that do
/// not already have a canonical Selected value.
pub async fn dispatch_local_preselected(
    selected: &Selected,
    supervisor: Option<&BoundSupervisor>,
    budget_ledger: Option<&BudgetLedger>,
    profile: &ParsedProfile,
    input: DispatchInput<'_>,
    messages: Vec<ChatMessage>,
    cancel: CancellationToken,
) -> Result<ChatOutcome, DispatchError> {
    public_dispatch_result(
        dispatch_local_inner(
            LocalSelection::Preselected(selected),
            LocalExecutionContext::new(supervisor, budget_ledger, None, None, None, None),
            profile,
            input,
            messages,
            cancel,
        )
        .await,
    )
}

pub(crate) async fn dispatch_local_preselected_observed(
    selected: &Selected,
    execution: LocalExecutionContext<'_>,
    profile: &ParsedProfile,
    input: DispatchInput<'_>,
    messages: Vec<ChatMessage>,
    cancel: CancellationToken,
) -> Result<ChatOutcome, ObservedDispatchError> {
    dispatch_local_inner(
        LocalSelection::Preselected(selected),
        execution,
        profile,
        input,
        messages,
        cancel,
    )
    .await
}

fn public_dispatch_result(
    result: Result<ChatOutcome, ObservedDispatchError>,
) -> Result<ChatOutcome, DispatchError> {
    match result {
        Ok(outcome) => Ok(outcome),
        Err(ObservedDispatchError::Dispatch(error)) => Err(error),
        Err(ObservedDispatchError::EventLogUnavailable) => Err(DispatchError::Internal(
            "event log observer is unavailable on an unobserved dispatch path".to_string(),
        )),
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ProviderOutcome {
    Success,
    Fault,
    Ignored,
}

pub(crate) struct ProviderCapture {
    pub(crate) key: crate::proxy::BreakerKey,
    pub(crate) class: idoris_policy::breaker::CredentialClass,
    pub(crate) ticket: Option<idoris_policy::breaker::AdmissionTicket>,
    pub(crate) probe: bool,
}

pub(crate) trait ProviderAdmission: Sync {
    fn begin_provider(
        &self,
        provider_id: &str,
        class: idoris_policy::breaker::CredentialClass,
    ) -> ProviderCapture;
    fn finish_provider(&self, capture: ProviderCapture, outcome: ProviderOutcome);
}

pub(crate) struct ProviderGuard<'a> {
    admission: Option<&'a dyn ProviderAdmission>,
    capture: Option<ProviderCapture>,
}

impl<'a> ProviderGuard<'a> {
    pub(crate) fn begin(
        admission: Option<&'a dyn ProviderAdmission>,
        provider_id: &str,
        class: idoris_policy::breaker::CredentialClass,
    ) -> Self {
        Self {
            admission,
            capture: admission.map(|admission| admission.begin_provider(provider_id, class)),
        }
    }

    pub(crate) fn finish(mut self, outcome: ProviderOutcome) {
        if let (Some(admission), Some(capture)) = (self.admission, self.capture.take()) {
            admission.finish_provider(capture, outcome);
        }
    }
}

impl Drop for ProviderGuard<'_> {
    fn drop(&mut self) {
        if let (Some(admission), Some(capture)) = (self.admission, self.capture.take()) {
            admission.finish_provider(capture, ProviderOutcome::Ignored);
        }
    }
}

fn native_provider_outcome(
    error: &BackendError,
    requested: &str,
    loading: bool,
) -> ProviderOutcome {
    use BackendError::*;
    match error {
        // LOAD also covers eviction/startup: panic and unqualified errors lose provenance.
        AdapterPanicked { model_id, .. } if !loading && model_id == requested => {
            ProviderOutcome::Fault
        }
        // Unqualified Upstream has no HTTP status. Adapters fold 400 and 500
        // into the same variant, so counting it would cool a healthy local
        // runtime after two bad requests. Ignore it until a typed status exists.
        ModelUnavailable { model_id }
        | Oom { model_id }
        | ProbeTimedOut { model_id }
        | AdapterTimedOut { model_id }
        | LoadUnconfirmed { model_id, .. }
        | LoadPostconditionFailed { model_id, .. } => {
            if model_id == requested {
                ProviderOutcome::Fault
            } else {
                ProviderOutcome::Ignored
            }
        }
        AdapterPanicked { .. }
        | Upstream { .. }
        | ModelNotFound { .. }
        | ModelLoading { .. }
        | EvictionImpossible { .. }
        | EvictionFailed { .. }
        | HeadroomConfirmationRequired { .. }
        | Cancelled
        | InvalidRequest { .. }
        | SupervisorUnavailable
        | Busy { .. }
        | InvariantViolation { .. }
        | LockPoisoned { .. }
        | Internal { .. } => ProviderOutcome::Ignored,
    }
}

pub(crate) struct LocalExecutionContext<'a> {
    provider_admission: Option<&'a dyn ProviderAdmission>,
    native: Option<&'a idoris_backend::NativeCompletionRequest>,
    supervisor: Option<&'a BoundSupervisor>,
    budget_ledger: Option<&'a BudgetLedger>,
    /// The same ledger as `budget_ledger`, but as the `Arc` held by `AppState`.
    /// Only the streamed path needs it: [`OwnedReservation`] moves the
    /// reservation into the response body, so it must own an `Arc` clone
    /// rather than borrow. Always set together with `budget_ledger`.
    budget_ledger_arc: Option<&'a Arc<BudgetLedger>>,
    budget_event: Option<&'a crate::BudgetReservedEventContext>,
    dispatched_event: Option<&'a crate::DispatchedEventContext>,
    completed_event: Option<&'a crate::CompletedEventContext>,
    budget_settled_event: Option<&'a crate::BudgetSettledEventContext>,
    /// This request alone may use the allocated budget's reserved headroom.
    headroom_breach_confirmed: bool,
    /// Id of the virtual key that authenticated this request; `None` when no
    /// virtual key is involved. The reservation is recorded under it (S1).
    budget_key_id: Option<&'a str>,
    /// Told right before the request body is handed to the selected backend.
    egress: Option<&'a crate::egress::Egress>,
}

impl<'a> LocalExecutionContext<'a> {
    pub(crate) fn new(
        supervisor: Option<&'a BoundSupervisor>,
        budget_ledger: Option<&'a BudgetLedger>,
        budget_event: Option<&'a crate::BudgetReservedEventContext>,
        dispatched_event: Option<&'a crate::DispatchedEventContext>,
        completed_event: Option<&'a crate::CompletedEventContext>,
        budget_settled_event: Option<&'a crate::BudgetSettledEventContext>,
    ) -> Self {
        Self {
            provider_admission: None,
            native: None,
            supervisor,
            budget_ledger,
            budget_ledger_arc: None,
            budget_event,
            dispatched_event,
            completed_event,
            budget_settled_event,
            headroom_breach_confirmed: false,
            budget_key_id: None,
            egress: None,
        }
    }
}

impl<'a> LocalExecutionContext<'a> {
    /// Records this request's reservation under the authenticated virtual key
    /// instead of the no-key placeholder (see [`budget::BudgetIdentity`]).
    pub(crate) fn with_budget_key_id(mut self, key_id: Option<&'a str>) -> Self {
        self.budget_key_id = key_id;
        self
    }

    pub(crate) fn with_egress(mut self, egress: Option<&'a crate::egress::Egress>) -> Self {
        self.egress = egress;
        self
    }

    pub(crate) fn with_provider_admission(mut self, admission: &'a dyn ProviderAdmission) -> Self {
        self.provider_admission = Some(admission);
        self
    }

    pub(crate) fn with_headroom_breach_confirmed(mut self, confirmed: bool) -> Self {
        self.headroom_breach_confirmed = confirmed;
        self
    }

    pub(crate) fn with_native(
        mut self,
        native: &'a idoris_backend::NativeCompletionRequest,
    ) -> Self {
        self.native = Some(native);
        self
    }

    /// See the field doc — pass `state.budget_ledger.as_ref()` here and
    /// `state.budget_ledger.as_deref()` as `budget_ledger`.
    pub(crate) fn with_budget_ledger_arc(mut self, ledger: &'a Arc<BudgetLedger>) -> Self {
        self.budget_ledger_arc = Some(ledger);
        self
    }
}

enum LocalSelection<'a> {
    Cards(&'a [ComponentCard]),
    Preselected(&'a Selected),
}

/// Why [`ensure_loaded`] did not leave the model loaded. The split keeps `dispatch_local_inner`'s
/// provider-breaker accounting as it was: only a failure of the Supervisor's own load command is
/// classified into a provider outcome; a refusal before any load was issued is not.
#[derive(Debug)]
pub(crate) enum EnsureLoadedError {
    /// Refused before a load command was sent: the catalog could not be read, the model is not in
    /// it, or it has no positive pre-load memory footprint. Nothing in the lifecycle changed.
    Preflight(BackendError),
    /// The Supervisor's load command failed: admission (headroom confirmation, eviction, `Busy`), or the
    /// engine's own load.
    Load(BackendError),
}

impl EnsureLoadedError {
    pub(crate) fn into_backend(self) -> BackendError {
        match self {
            Self::Preflight(err) | Self::Load(err) => err,
        }
    }
}

/// The lifecycle half of serving a model, shared by `POST /v1/chat/completions` (which then chats)
/// and `POST /v1/models/warmup` (which stops here; IDORIS-CORE S8): read the engine's catalog, refuse
/// a model that is not in it or has no positive pre-load footprint, then pass through the
/// Supervisor's idempotent load (headroom check and eviction included) so it establishes readiness
/// and applies the card's policy. It generates nothing. Two concurrent callers with the same model,
/// card policy and headroom confirmation are merged by the Supervisor into one engine load.
pub(crate) async fn ensure_loaded(
    bound: &BoundSupervisor,
    provider_id: &str,
    backend_model_id: &str,
    load_policy: LoadPolicy,
    headroom_breach_confirmed: bool,
) -> Result<(), EnsureLoadedError> {
    let admission_memory_override = bound
        .admission_model
        .as_ref()
        .filter(|(model_id, _)| model_id == backend_model_id)
        .map(|(_, memory_gb)| *memory_gb);
    let supervisor = &bound.handle;
    // Process-owned mlx_lm.server/llama.cpp bind a trusted config footprint.
    // Every other lifecycle runtime (notably oMLX) must provide its exact
    // selected model plus a positive pre-load footprint via its catalog.
    // A mismatched bound model intentionally has no override, forcing this
    // preflight before Supervisor eviction planning can mutate lifecycle state.
    let catalog = if admission_memory_override.is_none() {
        let catalog = supervisor
            .list()
            .await
            .map_err(EnsureLoadedError::Preflight)?;
        if backend_model_id != provider_id
            && !catalog.iter().any(|model| model.id == backend_model_id)
        {
            return Err(EnsureLoadedError::Preflight(BackendError::model_not_found(
                backend_model_id,
            )));
        }
        Some(catalog)
    } else {
        None
    };
    let admission_memory_gb = match admission_memory_override {
        Some(memory_gb) => memory_gb,
        None => {
            let Some(model) = catalog
                .as_ref()
                .and_then(|models| models.iter().find(|model| model.id == backend_model_id))
            else {
                return Err(EnsureLoadedError::Preflight(BackendError::model_not_found(
                    backend_model_id,
                )));
            };
            model.memory_gb
        }
    };
    if !admission_memory_gb.is_finite() || admission_memory_gb <= 0.0 {
        return Err(EnsureLoadedError::Preflight(BackendError::Upstream {
            message: "selected lifecycle model has no positive pre-load memory footprint".into(),
        }));
    }
    // `status.loaded` reports engine residency, which may have been
    // inherited after a Supervisor restart while the model is still in
    // Error (not yet adopted and policy-checked). Always pass through the
    // Supervisor's idempotent load path before chatting so it can establish
    // readiness and apply the requested policy.
    supervisor
        .load_with_headroom(
            backend_model_id.to_string(),
            admission_memory_gb,
            load_policy,
            headroom_breach_confirmed,
        )
        .await
        .map_err(EnsureLoadedError::Load)
}

/// Everything the buffered and streamed local dispatch paths share, computed
/// by [`prepare_local`]: candidate selection, Supervisor card match, budget
/// reservation, provider-admission begin, the `budget.reserved` event, the
/// Supervisor presence check, cancellation-on-drop, `ensure_loaded`, and the
/// `dispatched` event. After this point the two paths diverge only in which
/// Supervisor call they make (`chat` vs `open_chat_stream`).
pub(crate) struct PreparedDispatch<'a> {
    selected: Selected,
    decision: Decision,
    served_locality: Locality,
    provider_id: String,
    backend_model_id: String,
    cost: idoris_contracts::provider::Cost,
    is_paid: bool,
    estimated_cost_minor: i64,
    tenant_id: Option<&'a str>,
    prompt: &'a str,
    native: Option<&'a idoris_backend::NativeCompletionRequest>,
    budget_ledger: Option<&'a BudgetLedger>,
    budget_ledger_arc: Option<&'a Arc<BudgetLedger>>,
    completed_event: Option<&'a crate::CompletedEventContext>,
    budget_settled_event: Option<&'a crate::BudgetSettledEventContext>,
    reservation: ReservationGuard<'a>,
    provider_guard: ProviderGuard<'a>,
    cancel: CancellationToken,
    cancel_guard: CancelOnDrop,
    supervisor: &'a BoundSupervisor,
}

pub(crate) enum PreparedLocal<'a> {
    Ready(Box<PreparedDispatch<'a>>),
    /// The prefix already failed (backend/budget failure after selection) —
    /// callers return this as the ordinary `Ok(ChatOutcome { result: Err })`.
    Failed(ChatOutcome),
}

/// The shared prefix of [`dispatch_local_inner`] and
/// [`dispatch_local_stream_observed`] — see [`PreparedDispatch`]. Selection
/// rejections and event-log failures propagate as `Err`; everything else
/// comes back as [`PreparedLocal::Failed`].
async fn prepare_local<'a>(
    selection: LocalSelection<'a>,
    execution: LocalExecutionContext<'a>,
    profile: &'a ParsedProfile,
    input: DispatchInput<'a>,
    cancel: CancellationToken,
) -> Result<PreparedLocal<'a>, ObservedDispatchError> {
    let LocalExecutionContext {
        provider_admission,
        native,
        supervisor,
        budget_ledger,
        budget_ledger_arc,
        budget_event,
        dispatched_event,
        completed_event,
        budget_settled_event,
        headroom_breach_confirmed,
        budget_key_id,
        egress,
    } = execution;
    let tenant_id = profile.tenant_id.as_deref();
    let prompt = input.prompt;
    let requested_model = input.requested_model;
    let affinity_key = input.affinity_key;

    let selected_owned;
    let selected = match selection {
        LocalSelection::Preselected(selected) => selected,
        LocalSelection::Cards(cards) => {
            selected_owned = select_with_affinity(cards, profile, prompt, affinity_key)?;
            &selected_owned
        }
    };
    let decision = selected.decision.clone();
    let served_locality = selected.served_locality;
    // Fail closed before budget reservation or any Supervisor operation.
    if supervisor.is_some_and(|bound| !bound.matches(&selected.card)) {
        return Ok(PreparedLocal::Failed(ChatOutcome {
            decision,
            served_locality,
            result: Err(DispatchFailure::Backend(
                BackendError::supervisor_unavailable(),
            )),
            actual_cost_minor: None,
        }));
    }
    let load_policy = selected.load_policy;
    let estimated_cost_minor = selected.estimated_cost_minor;
    let provider_id = selected.card.provider.id.clone();
    let backend_model_id = backend_model_id(profile, requested_model, &selected.card)?;
    let cost = selected.card.provider.cost;
    let is_paid = budget::is_paid(Some(estimated_cost_minor));
    // The real virtual key and the model that will actually be loaded (S1); the
    // reservation row — and therefore its settlement — carries both.
    let budget_identity =
        budget::BudgetIdentity::resolve(budget_key_id, Some(&backend_model_id), &provider_id);
    let reservation = match ReservationGuard::reserve(
        budget_ledger,
        tenant_id,
        &budget_identity,
        &provider_id,
        estimated_cost_minor,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            return Ok(PreparedLocal::Failed(ChatOutcome {
                decision,
                served_locality,
                result: Err(DispatchFailure::Budget(err)),
                actual_cost_minor: None,
            }));
        }
    };
    let provider_guard = ProviderGuard::begin(
        provider_admission.filter(|_| supervisor.is_some()),
        &provider_id,
        idoris_policy::breaker::CredentialClass::Local,
    );
    if is_paid
        && let Some(context) = budget_event
        && crate::append_budget_reserved(context, selected)
            .await
            .is_err()
    {
        return Err(ObservedDispatchError::EventLogUnavailable);
    }
    // From here on, `reservation`'s Drop releases the reservation on
    // any early return *and* on this future being dropped mid-`.await`
    // (client disconnect) — see its doc. Only the success path below
    // disarms it (via `take`) to settle instead.

    let Some(supervisor) = supervisor else {
        return Ok(PreparedLocal::Failed(ChatOutcome {
            decision,
            served_locality,
            result: Err(DispatchFailure::Backend(
                BackendError::supervisor_unavailable(),
            )),
            actual_cost_minor: None,
        }));
    };

    // Cancelled on Drop too (in addition to whatever the caller does with
    // its own clone of `cancel`), so this future being dropped mid-`.await`
    // propagates into the same token the Supervisor/adapter call below
    // receives (see CancelOnDrop's doc) — an adapter that itself honors
    // cancellation can stop early.
    let cancel_guard = CancelOnDrop::new(cancel.clone());

    // The pre-load preflight and the Supervisor's idempotent load are shared with `POST /v1/models/warmup`
    // (IDORIS-CORE S8): see [`ensure_loaded`].
    if let Err(failure) = ensure_loaded(
        supervisor,
        &provider_id,
        &backend_model_id,
        load_policy,
        headroom_breach_confirmed,
    )
    .await
    {
        let err = match failure {
            EnsureLoadedError::Preflight(err) => err,
            EnsureLoadedError::Load(err) => {
                provider_guard.finish(native_provider_outcome(&err, &backend_model_id, true));
                err
            }
        };
        return Ok(PreparedLocal::Failed(ChatOutcome {
            decision,
            served_locality,
            result: Err(DispatchFailure::Backend(err)),
            actual_cost_minor: None,
        }));
    }

    if let Some(context) = dispatched_event
        && crate::append_dispatched(context, selected).await.is_err()
    {
        return Err(ObservedDispatchError::EventLogUnavailable);
    }
    if let Some(egress) = egress {
        egress.sending(&selected.card);
    }

    Ok(PreparedLocal::Ready(Box::new(PreparedDispatch {
        selected: selected.clone(),
        decision,
        served_locality,
        provider_id,
        backend_model_id,
        cost,
        is_paid,
        estimated_cost_minor,
        tenant_id,
        prompt,
        native,
        budget_ledger,
        budget_ledger_arc,
        completed_event,
        budget_settled_event,
        reservation,
        provider_guard,
        cancel,
        cancel_guard,
        supervisor,
    })))
}

async fn dispatch_local_inner(
    selection: LocalSelection<'_>,
    execution: LocalExecutionContext<'_>,
    profile: &ParsedProfile,
    input: DispatchInput<'_>,
    messages: Vec<ChatMessage>,
    cancel: CancellationToken,
) -> Result<ChatOutcome, ObservedDispatchError> {
    let prepared = match prepare_local(selection, execution, profile, input, cancel).await? {
        PreparedLocal::Ready(prepared) => *prepared,
        PreparedLocal::Failed(outcome) => return Ok(outcome),
    };
    let PreparedDispatch {
        selected,
        decision,
        served_locality,
        backend_model_id,
        cost,
        is_paid,
        estimated_cost_minor,
        tenant_id,
        prompt,
        native,
        budget_ledger,
        completed_event,
        budget_settled_event,
        mut reservation,
        provider_guard,
        cancel,
        cancel_guard: _cancel_guard,
        supervisor,
        ..
    } = prepared;

    let chat_result = supervisor
        .handle
        .chat(
            ChatRequest {
                native: native.cloned(),
                model: backend_model_id.clone(),
                messages,
            },
            cancel,
        )
        .await;

    let provider_outcome = match &chat_result {
        Ok(_) => ProviderOutcome::Success,
        Err(error) => native_provider_outcome(error, &backend_model_id, false),
    };
    provider_guard.finish(provider_outcome);

    // A successful upstream execution must be charged before any fallible
    // completion event append can return early and drop the reservation.
    let actual_cost_minor = if let Ok(response) = &chat_result {
        // Settling is best-effort (see `ChatOutcome::actual_cost_minor`'s
        // doc): a successful chat response is never withheld just
        // because the ledger write afterward had a problem.
        match (budget_ledger, reservation.take()) {
            (Some(ledger), Some(id)) => {
                let actual = budget::estimate_actual_cost_minor(
                    &cost,
                    prompt,
                    &response.content,
                    estimated_cost_minor,
                );
                budget::settle(ledger, tenant_id, &id, actual)
                    .ok()
                    .filter(|_| is_paid)
            }
            _ => None,
        }
    } else {
        None
    };

    if let Some(context) = completed_event {
        let append = match &chat_result {
            Ok(response) => {
                crate::append_completed_with_usage(
                    context,
                    &selected,
                    "success",
                    idoris_tenancy::budget::estimate_tokens(prompt, "unknown"),
                    idoris_tenancy::budget::estimate_tokens(&response.content, "unknown"),
                )
                .await
            }
            Err(_) => crate::append_completed(context, &selected, "failure").await,
        };
        if append.is_err() {
            return Err(ObservedDispatchError::EventLogUnavailable);
        }
    }

    // Keep the settled event after Completed while charging before the
    // fallible Completed append. A failed settled-event append cannot refund.
    if let Some(settled_minor) = actual_cost_minor
        && let Some(context) = budget_settled_event
        && crate::append_budget_settled(context, &selected, settled_minor)
            .await
            .is_err()
    {
        eprintln!("idoris: budget.settled event write failed after committed settlement");
    }

    match chat_result {
        Err(err) => Ok(ChatOutcome {
            decision,
            served_locality,
            result: Err(DispatchFailure::Backend(err)),
            actual_cost_minor: None,
        }),
        Ok(response) => Ok(ChatOutcome {
            decision,
            served_locality,
            result: Ok(response),
            actual_cost_minor,
        }),
    }
}

/// A streamed on_demand/Supervisor completion whose upstream answered 2xx:
/// the headers have arrived and `stream.body` is live. `child_cancel` is the
/// token handed to the backend (cancelling it — or dropping the response
/// body — aborts the upstream); `reservation` moved with the body so it can
/// settle/release when the stream ends or is dropped.
pub(crate) struct LocalStream {
    pub(crate) decision: Decision,
    pub(crate) served_locality: Locality,
    pub(crate) stream: idoris_backend::ChatStream,
    pub(crate) child_cancel: CancellationToken,
    pub(crate) reservation: OwnedReservation,
    pub(crate) completed_event: Option<crate::CompletedEventContext>,
    pub(crate) provider_id: String,
}

pub(crate) enum StreamDispatch {
    Stream(LocalStream),
    /// `open_chat_stream` failed before any byte was streamed — handled
    /// exactly like the buffered path's failure outcome.
    Failed(ChatOutcome),
}

/// The streaming counterpart of [`dispatch_local_preselected_observed`]
/// (wire contract 1.4.0, on_demand `stream=true`): runs the same shared
/// prefix (card match, budget reservation, `budget.reserved`, CancelOnDrop,
/// `ensure_loaded`, `dispatched`), then calls
/// [`SupervisorHandle::open_chat_stream`]. On `Err` the failure is handled
/// like the buffered path's (completed failure event + the same outcome the
/// caller turns into `dispatch_failure_response` + cloud fallback); on `Ok`
/// the returned stream is the caller's to forward, and the dispatch-lifetime
/// guards are converted into ones that travel with the body:
/// `cancel_guard` is disarmed (the handler returning must not cancel) and the
/// backend gets `cancel.child_token()` instead, while the reservation becomes
/// an [`OwnedReservation`] that settles at 0 on normal end and releases on
/// drop. Paid candidates never reach here (the HTTP layer refuses them with
/// 503 before any reservation).
pub(crate) async fn dispatch_local_stream_observed(
    selected: &Selected,
    execution: LocalExecutionContext<'_>,
    profile: &ParsedProfile,
    input: DispatchInput<'_>,
    messages: Vec<ChatMessage>,
    cancel: CancellationToken,
) -> Result<StreamDispatch, ObservedDispatchError> {
    let mut prepared = match prepare_local(
        LocalSelection::Preselected(selected),
        execution,
        profile,
        input,
        cancel,
    )
    .await?
    {
        PreparedLocal::Ready(prepared) => *prepared,
        PreparedLocal::Failed(outcome) => return Ok(StreamDispatch::Failed(outcome)),
    };
    // The handler returns while the upstream stream is still live: disarm the
    // dispatch-lifetime guard and hand the backend a child token instead.
    prepared.cancel_guard.disarm();
    let child_cancel = prepared.cancel.child_token();
    let reservation = OwnedReservation::from_guard(
        &mut prepared.reservation,
        prepared.budget_ledger_arc.cloned(),
        prepared.tenant_id.map(str::to_string),
    );
    let open_result = prepared
        .supervisor
        .handle
        .open_chat_stream(
            ChatRequest {
                native: prepared.native.cloned(),
                model: prepared.backend_model_id.clone(),
                messages,
            },
            child_cancel.clone(),
        )
        .await;

    let provider_outcome = match &open_result {
        Ok(_) => ProviderOutcome::Success,
        Err(error) => native_provider_outcome(error, &prepared.backend_model_id, false),
    };
    prepared.provider_guard.finish(provider_outcome);

    match open_result {
        Err(err) => {
            // Same failure handling as the buffered path: completed failure
            // event, then the caller's dispatch_failure_response + cloud
            // fallback. The reservation guard's Drop releases it.
            if let Some(context) = prepared.completed_event
                && crate::append_completed(context, &prepared.selected, "failure")
                    .await
                    .is_err()
            {
                return Err(ObservedDispatchError::EventLogUnavailable);
            }
            Ok(StreamDispatch::Failed(ChatOutcome {
                decision: prepared.decision,
                served_locality: prepared.served_locality,
                result: Err(DispatchFailure::Backend(err)),
                actual_cost_minor: None,
            }))
        }
        Ok(stream) => Ok(StreamDispatch::Stream(LocalStream {
            decision: prepared.decision,
            served_locality: prepared.served_locality,
            stream,
            child_cancel,
            reservation,
            completed_event: prepared.completed_event.cloned(),
            provider_id: prepared.provider_id,
        })),
    }
}

/// Debug-formatted, comma-joined reason codes — observability-only, not
/// yet a formal wire contract (see `X-iDoris-Reason` in `lib.rs`).
pub fn reason_header_value(reasons: &[ReasonCode]) -> String {
    reasons
        .iter()
        .map(|r| format!("{r:?}"))
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use idoris_backend::{
        BackendStatus, GlobalCapacityLedger, MockAdapter, ModelInfo, RuntimeAdapter, Supervisor,
        SupervisorConfig,
    };
    use idoris_contracts::TaskProfile;
    use idoris_contracts::common::PrivacyClass;
    use idoris_contracts::common::Tier;
    use idoris_contracts::component_card::{Egress, Form};
    use idoris_contracts::provider::{Cost, Family, ProviderDescriptor};
    use std::sync::Arc;

    use super::*;

    struct FailingListAdapter {
        inner: MockAdapter,
    }

    #[async_trait::async_trait]
    impl RuntimeAdapter for FailingListAdapter {
        fn load_fence_path(&self) -> Result<std::path::PathBuf, BackendError> {
            self.inner.load_fence_path()
        }

        async fn list(&self) -> Result<Vec<ModelInfo>, BackendError> {
            Err(BackendError::Upstream {
                message: "catalog unavailable".into(),
            })
        }

        async fn load(&self, id: &str, policy: Option<&LoadPolicy>) -> Result<(), BackendError> {
            self.inner.load(id, policy).await
        }

        async fn unload(&self, id: &str) -> Result<(), BackendError> {
            self.inner.unload(id).await
        }

        async fn status(&self) -> Result<BackendStatus, BackendError> {
            self.inner.status().await
        }

        async fn probe_ready(&self, id: &str) -> Result<bool, BackendError> {
            self.inner.probe_ready(id).await
        }

        async fn chat(
            &self,
            req: ChatRequest,
            cancel: CancellationToken,
        ) -> Result<ChatResponse, BackendError> {
            self.inner.chat(req, cancel).await
        }
    }

    fn local_card(id: &str) -> ComponentCard {
        ComponentCard {
            provider: ProviderDescriptor {
                id: id.to_string(),
                family: Family::Local,
                tier: Tier::Local,
                capabilities: vec![idoris_contracts::common::Capability::Chat],
                privacy_class: PrivacyClass::LocalOnly,
                cost: Cost {
                    input_per_m: 0.0,
                    output_per_m: 0.0,
                },
                locality: Locality::Loopback,
                extensions: None,
            },
            form: Form::HttpService,
            endpoint: "http://127.0.0.1:8740".to_string(),
            version_pin: "0.0.0".to_string(),
            privacy_class: PrivacyClass::LocalOnly,
            allowed_egress: vec![Egress::Loopback],
            fallback_policy: idoris_contracts::common::FallbackPolicy::FailClosed,
            fail_closed: true,
            load_policy: None,
            extensions: None,
        }
    }

    fn empty_profile() -> ParsedProfile {
        ParsedProfile {
            task: TaskProfile::default(),
            role: None,
            tenant_id: None,
            intent_source: crate::profile::IntentSource::Default,
        }
    }

    fn tier_card(id: &str, tier: Tier) -> ComponentCard {
        let mut card = local_card(id);
        card.provider.tier = tier;
        card
    }

    fn routing_policy(yaml: &str) -> idoris_contracts::RoutingPolicy {
        serde_yaml::from_str(yaml).expect("test routing policy should parse")
    }

    #[test]
    fn policy_cards_retains_explicit_rule_decision_and_existing_filtering() {
        let policy = routing_policy(
            r#"
routing_policy:
  version: 1
  rules:
    - if: { intent: banner }
      then:
        tiers: [remote, local]
        fail_closed: false
        capability: vision
        load: resident
  default: { tiers: [lora], fail_closed: false }
"#,
        );
        let mut profile = empty_profile();
        profile.task.intent = Some("banner".to_string());
        profile.task.privacy = Some(PrivacyClass::Any);
        let cards = vec![
            tier_card("lora", Tier::Lora),
            tier_card("remote", Tier::Remote),
            tier_card("local", Tier::Local),
        ];

        let filtered = policy_cards(&cards, &policy, &profile);

        assert_eq!(
            filtered
                .cards
                .iter()
                .map(|card| card.provider.id.as_str())
                .collect::<Vec<_>>(),
            vec!["remote", "local"]
        );
        assert_eq!(
            filtered.route.matched_rule,
            crate::routing_policy::MatchedRule::Rule(0)
        );
        assert_eq!(filtered.route.tiers, vec![Tier::Remote, Tier::Local]);
        assert!(!filtered.route.fail_closed);
        assert_eq!(
            filtered.route.capability,
            Some(idoris_contracts::common::Capability::Vision)
        );
        assert_eq!(filtered.route.load, Some(LoadMode::Resident));
    }

    #[test]
    fn policy_cards_retains_privacy_filtered_default_decision() {
        let policy = routing_policy(
            r#"
routing_policy:
  version: 1
  rules:
    - if: { intent: banner }
      then: { tiers: [remote], fail_closed: false }
  default:
    tiers: [remote, lora, local]
    fail_closed: false
    capability: coding
    load: evict_to_load
"#,
        );
        let mut profile = empty_profile();
        profile.task.intent = Some("chat".to_string());
        profile.task.privacy = Some(PrivacyClass::LocalOnly);
        let cards = vec![
            tier_card("remote", Tier::Remote),
            tier_card("local", Tier::Local),
            tier_card("lora", Tier::Lora),
        ];

        let filtered = policy_cards(&cards, &policy, &profile);

        assert_eq!(
            filtered
                .cards
                .iter()
                .map(|card| card.provider.id.as_str())
                .collect::<Vec<_>>(),
            vec!["local", "lora"]
        );
        assert_eq!(
            filtered.route.matched_rule,
            crate::routing_policy::MatchedRule::Default
        );
        assert_eq!(filtered.route.tiers, vec![Tier::Lora, Tier::Local]);
        assert!(filtered.route.fail_closed);
        assert_eq!(
            filtered.route.capability,
            Some(idoris_contracts::common::Capability::Coding)
        );
        assert_eq!(filtered.route.load, Some(LoadMode::EvictToLoad));
    }

    #[tokio::test]
    async fn preselected_dispatch_does_not_decide_again() {
        let card = local_card("a");
        let profile = empty_profile();
        let selected = select(std::slice::from_ref(&card), &profile, "").unwrap();
        let outcome = dispatch_local_preselected(
            &selected,
            None,
            None,
            &profile,
            DispatchInput::new(""),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(outcome.decision, selected.decision);
        assert_eq!(outcome.served_locality, selected.served_locality);
        match outcome.result.unwrap_err() {
            DispatchFailure::Backend(err) => {
                assert_eq!(err.reason_code(), "supervisor_unavailable")
            }
            other => panic!("expected Backend(supervisor_unavailable), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn no_cards_rejects_as_local_only_unavailable() {
        let err = dispatch_local(
            &[],
            None,
            None,
            &empty_profile(),
            DispatchInput::new(""),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            DispatchError::Rejection(Rejection::LocalOnlyUnavailable)
        ));
    }

    #[tokio::test]
    async fn a_candidate_with_no_supervisor_reports_supervisor_unavailable() {
        let outcome = dispatch_local(
            &[local_card("a")],
            None,
            None,
            &empty_profile(),
            DispatchInput::new(""),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(outcome.served_locality, Locality::Loopback);
        match outcome.result.unwrap_err() {
            DispatchFailure::Backend(err) => {
                assert_eq!(err.reason_code(), "supervisor_unavailable")
            }
            other => panic!("expected a Backend failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn succeeds_end_to_end_against_a_mock_supervisor() {
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "a".to_string(),
            memory_gb: 1.0,
        }]));
        let supervisor = Supervisor::spawn(adapter, SupervisorConfig::default()).unwrap();
        let supervisor = BoundSupervisor::new(&local_card("a"), supervisor);
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            content: "hello".to_string(),
        }];
        let outcome = dispatch_local(
            &[local_card("a")],
            Some(&supervisor),
            None,
            &empty_profile(),
            DispatchInput::new("hello"),
            messages,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(outcome.served_locality, Locality::Loopback);
        assert_eq!(outcome.actual_cost_minor, None); // free candidate: nothing to charge
        let response = outcome.result.unwrap();
        assert_eq!(response.model, "a");
        assert!(response.content.contains("hello"));
    }

    #[tokio::test]
    async fn catalog_memory_drives_global_admission_before_adapter_load() {
        let card = local_card("a");
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "a".to_string(),
            memory_gb: 6.0,
        }]));
        let ledger = Arc::new(GlobalCapacityLedger::new(4.0).unwrap());
        let supervisor = Supervisor::spawn_with_startup_capacity_tracking(
            adapter.clone(),
            SupervisorConfig::default(),
            ledger.clone(),
            "a",
        )
        .unwrap();
        let supervisor = BoundSupervisor::new(&card, supervisor).with_admission_model("a", 6.0);

        let outcome = dispatch_local(
            std::slice::from_ref(&card),
            Some(&supervisor),
            None,
            &empty_profile(),
            DispatchInput::new("hello"),
            vec![ChatMessage {
                role: "user".to_string(),
                content: "hello".to_string(),
            }],
            CancellationToken::new(),
        )
        .await
        .unwrap();

        match outcome.result.unwrap_err() {
            DispatchFailure::Backend(err) => assert_eq!(err.reason_code(), "oom"),
            other => panic!("expected Backend(oom), got {other:?}"),
        }
        assert_eq!(adapter.load_call_count("a"), 0);
        assert_eq!(ledger.snapshot().unwrap().allocations["runtime:a"], 0.0);
    }

    #[tokio::test]
    async fn concrete_model_is_dispatched_separately_from_provider_id() {
        let card = local_card("omlx");
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "Qwen3-0.6B-4bit".to_string(),
            memory_gb: 1.0,
        }]));
        let supervisor = Supervisor::spawn(adapter.clone(), SupervisorConfig::default()).unwrap();
        let supervisor = BoundSupervisor::new(&card, supervisor);
        let outcome = dispatch_local(
            std::slice::from_ref(&card),
            Some(&supervisor),
            None,
            &empty_profile(),
            DispatchInput::with_model(Some("Qwen3-0.6B-4bit"), "hello"),
            vec![ChatMessage {
                role: "user".to_string(),
                content: "hello".to_string(),
            }],
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let response = outcome.result.unwrap();
        assert_eq!(response.model, "Qwen3-0.6B-4bit");
        assert_eq!(adapter.load_call_count("Qwen3-0.6B-4bit"), 1);
        assert_eq!(adapter.load_call_count("omlx"), 0);
    }

    #[tokio::test]
    async fn zero_or_non_finite_catalog_memory_never_reaches_adapter_load() {
        for memory_gb in [0.0, f64::NAN] {
            let card = local_card("omlx");
            let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
                id: "actual-model".into(),
                memory_gb,
            }]));
            let supervisor =
                Supervisor::spawn(adapter.clone(), SupervisorConfig::default()).unwrap();
            let supervisor = BoundSupervisor::new(&card, supervisor);
            let outcome = dispatch_local(
                std::slice::from_ref(&card),
                Some(&supervisor),
                None,
                &empty_profile(),
                DispatchInput::with_model(Some("actual-model"), "hello"),
                Vec::new(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
            match outcome.result.unwrap_err() {
                DispatchFailure::Backend(err) => assert_eq!(err.reason_code(), "upstream_error"),
                other => panic!("expected Backend(upstream_error), got {other:?}"),
            }
            assert_eq!(adapter.load_call_count("actual-model"), 0);
        }
    }

    #[tokio::test]
    async fn unknown_concrete_model_is_rejected_without_provider_fallback() {
        let card = local_card("omlx");
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "Qwen3-0.6B-4bit".to_string(),
            memory_gb: 1.0,
        }]));
        let supervisor = Supervisor::spawn(adapter.clone(), SupervisorConfig::default()).unwrap();
        let supervisor = BoundSupervisor::new(&card, supervisor);
        let outcome = dispatch_local(
            std::slice::from_ref(&card),
            Some(&supervisor),
            None,
            &empty_profile(),
            DispatchInput::with_model(Some("missing-model"), ""),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        match outcome.result.unwrap_err() {
            DispatchFailure::Backend(err) => assert_eq!(err.reason_code(), "model_not_found"),
            other => panic!("expected Backend(model_not_found), got {other:?}"),
        }
        assert_eq!(adapter.load_call_count("omlx"), 0);
    }

    #[tokio::test]
    async fn unknown_concrete_model_never_evicts_an_existing_warm_model() {
        let card = local_card("omlx");
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "warm".to_string(),
            memory_gb: 1.0,
        }]));
        let warm_policy = default_load_policy();
        adapter.load("warm", Some(&warm_policy)).await.unwrap();
        let supervisor = Supervisor::spawn(
            adapter.clone(),
            SupervisorConfig {
                budget_gb: 1.0,
                ..SupervisorConfig::default()
            },
        )
        .unwrap();
        let supervisor = BoundSupervisor::new(&card, supervisor);

        let outcome = dispatch_local(
            std::slice::from_ref(&card),
            Some(&supervisor),
            None,
            &empty_profile(),
            DispatchInput::with_model(Some("missing-model"), ""),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        match outcome.result.unwrap_err() {
            DispatchFailure::Backend(err) => assert_eq!(err.reason_code(), "model_not_found"),
            other => panic!("expected Backend(model_not_found), got {other:?}"),
        }
        assert_eq!(adapter.load_call_count("missing-model"), 0);
        assert_eq!(adapter.unload_call_count("warm"), 0);
        assert!(
            adapter
                .status()
                .await
                .unwrap()
                .loaded
                .contains(&"warm".to_string())
        );
    }

    #[tokio::test]
    async fn implicit_provider_id_never_evicts_bound_single_model_runtime() {
        let card = local_card("prov");
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "m".to_string(),
            memory_gb: 8.0,
        }]));
        let warm_policy = LoadPolicy {
            mode: LoadMode::OnDemand,
            keepalive: Keepalive::IdleTtl { idle_ttl_s: 300 },
            admission: Admission::RequiresEviction,
        };
        let supervisor = Supervisor::spawn(
            adapter.clone(),
            SupervisorConfig {
                budget_gb: 10.0,
                ..SupervisorConfig::default()
            },
        )
        .unwrap();
        supervisor
            .load("m", 8.0, warm_policy)
            .await
            .expect("warm model must load");
        let supervisor = BoundSupervisor::new(&card, supervisor).with_admission_model("m", 8.0);

        let outcome = dispatch_local(
            std::slice::from_ref(&card),
            Some(&supervisor),
            None,
            &empty_profile(),
            DispatchInput::new("hello"),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        match outcome.result.unwrap_err() {
            DispatchFailure::Backend(err) => assert_eq!(err.reason_code(), "model_not_found"),
            other => panic!("expected Backend(model_not_found), got {other:?}"),
        }
        assert_eq!(adapter.load_call_count("prov"), 0);
        assert_eq!(adapter.unload_call_count("m"), 0);
        assert!(
            adapter
                .status()
                .await
                .unwrap()
                .loaded
                .contains(&"m".to_string())
        );
    }

    #[tokio::test]
    async fn catalog_failure_fails_closed_before_any_concrete_model_load() {
        let card = local_card("omlx");
        let adapter = Arc::new(FailingListAdapter {
            inner: MockAdapter::new(vec![ModelInfo {
                id: "known".to_string(),
                memory_gb: 1.0,
            }]),
        });
        let supervisor = Supervisor::spawn(adapter.clone(), SupervisorConfig::default()).unwrap();
        let supervisor = BoundSupervisor::new(&card, supervisor);
        let outcome = dispatch_local(
            std::slice::from_ref(&card),
            Some(&supervisor),
            None,
            &empty_profile(),
            DispatchInput::with_model(Some("known"), ""),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        match outcome.result.unwrap_err() {
            DispatchFailure::Backend(err) => assert_eq!(err.reason_code(), "upstream_error"),
            other => panic!("expected Backend(upstream_error), got {other:?}"),
        }
        assert_eq!(adapter.inner.load_call_count("known"), 0);
    }

    #[tokio::test]
    async fn dispatch_adopts_inherited_residency_and_applies_policy() {
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "a".to_string(),
            memory_gb: 1.0,
        }]));
        let inherited_policy = LoadPolicy {
            mode: LoadMode::OnDemand,
            keepalive: Keepalive::IdleTtl { idle_ttl_s: 60 },
            admission: Admission::Coexist,
        };
        // Simulate an engine that kept the model resident while its
        // Supervisor was restarted.
        adapter.load("a", Some(&inherited_policy)).await.unwrap();

        let mut card = local_card("a");
        let requested_policy = LoadPolicy {
            mode: LoadMode::Resident,
            keepalive: Keepalive::Pinned { pinned: true },
            admission: Admission::Coexist,
        };
        card.load_policy = Some(requested_policy);
        let supervisor = Supervisor::spawn(adapter.clone(), SupervisorConfig::default()).unwrap();
        let supervisor = BoundSupervisor::new(&card, supervisor);
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            content: "hello".to_string(),
        }];

        for _ in 0..2 {
            let outcome = dispatch_local(
                &[card.clone()],
                Some(&supervisor),
                None,
                &empty_profile(),
                DispatchInput::new("hello"),
                messages.clone(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
            let response = outcome.result.unwrap();
            assert_eq!(response.model, "a");
            assert!(response.content.contains("hello"));
        }

        assert_eq!(
            adapter.effective_policy("a").unwrap(),
            Some(requested_policy)
        );
        // One adapter load adopts the inherited model and applies the new
        // policy; the repeated dispatch is an idempotent no-op.
        assert_eq!(adapter.load_call_count("a"), 2); // one pre-spawn, one adoption
    }

    fn paid_card(id: &str) -> ComponentCard {
        let mut card = local_card(id);
        card.provider.cost = Cost {
            input_per_m: 1_000_000.0,
            output_per_m: 2_000_000.0,
        };
        card
    }

    // TempDir must outlive the BudgetLedger using its path.
    fn configured_ledger(limit_minor: i64) -> (tempfile::TempDir, BudgetLedger) {
        let dir = tempfile::TempDir::new().unwrap();
        let ledger = BudgetLedger::open(dir.path().join("b.sqlite3")).unwrap();
        ledger
            .configure_tenant(
                budget::PERSONAL_TENANT_ID,
                limit_minor,
                "UTC",
                idoris_tenancy::budget::SpendGate::PaidOnly,
            )
            .unwrap();
        (dir, ledger)
    }

    #[tokio::test]
    async fn free_candidate_obeys_all_gate_before_loading() {
        let (_dir, ledger) = configured_ledger(0);
        ledger
            .configure_tenant("acme", 0, "UTC", idoris_tenancy::budget::SpendGate::All)
            .unwrap();
        let mut profile = empty_profile();
        profile.tenant_id = Some("acme".to_string());
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "a".to_string(),
            memory_gb: 1.0,
        }]));
        let supervisor = Supervisor::spawn(adapter.clone(), SupervisorConfig::default()).unwrap();
        let supervisor = BoundSupervisor::new(&local_card("a"), supervisor);
        let outcome = dispatch_local(
            &[local_card("a")],
            Some(&supervisor),
            Some(&ledger),
            &profile,
            DispatchInput::new("hi"),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(matches!(
            outcome.result,
            Err(DispatchFailure::Budget(BudgetError::Exceeded { .. }))
        ));
        assert_eq!(adapter.load_call_count("a"), 0);
        assert_eq!(ledger.tenant_balance("acme").unwrap(), 0);
    }

    #[tokio::test]
    async fn free_candidate_obeys_paid_only_gate_and_preserves_no_charge_header() {
        let (_dir, ledger) = configured_ledger(0);
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "a".to_string(),
            memory_gb: 1.0,
        }]));
        let supervisor = Supervisor::spawn(adapter, SupervisorConfig::default()).unwrap();
        let supervisor = BoundSupervisor::new(&local_card("a"), supervisor);
        let outcome = dispatch_local(
            &[local_card("a")],
            Some(&supervisor),
            Some(&ledger),
            &empty_profile(),
            DispatchInput::new("hi"),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(outcome.result.is_ok());
        assert_eq!(outcome.actual_cost_minor, None);
        assert_eq!(
            ledger.tenant_balance(budget::PERSONAL_TENANT_ID).unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn free_candidate_with_unconfigured_ledger_fails_closed() {
        let dir = tempfile::TempDir::new().unwrap();
        let ledger = BudgetLedger::open(dir.path().join("b.sqlite3")).unwrap();
        let outcome = dispatch_local(
            &[local_card("a")],
            None,
            Some(&ledger),
            &empty_profile(),
            DispatchInput::new("hi"),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(matches!(
            outcome.result,
            Err(DispatchFailure::Budget(BudgetError::NotConfigured { .. }))
        ));
    }

    // "No ledger wired" (trivial branch) is covered at the budget.rs unit
    // level; these focus on the two integration paths below.
    #[tokio::test]
    async fn paid_candidate_over_budget_is_rejected_and_nothing_is_charged() {
        let (_dir, ledger) = configured_ledger(1);
        let outcome = dispatch_local(
            &[paid_card("p")],
            None,
            Some(&ledger),
            &empty_profile(),
            DispatchInput::new("hi"),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        match outcome.result.unwrap_err() {
            DispatchFailure::Budget(BudgetError::Exceeded { .. }) => {}
            other => panic!("expected Budget(Exceeded), got {other:?}"),
        }
        assert_eq!(
            ledger.tenant_balance(budget::PERSONAL_TENANT_ID).unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn paid_candidate_settles_the_actual_cost_on_success() {
        let (_dir, ledger) = configured_ledger(1_000_000);
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "p".to_string(),
            memory_gb: 1.0,
        }]));
        let supervisor = Supervisor::spawn(adapter, SupervisorConfig::default()).unwrap();
        let supervisor = BoundSupervisor::new(&paid_card("p"), supervisor);
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            content: "hi".to_string(),
        }];
        let outcome = dispatch_local(
            &[paid_card("p")],
            Some(&supervisor),
            Some(&ledger),
            &empty_profile(),
            DispatchInput::new("hi"),
            messages,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(outcome.result.is_ok());
        let charged = outcome.actual_cost_minor.unwrap();
        assert!(charged > 0);
        assert_eq!(
            ledger.tenant_balance(budget::PERSONAL_TENANT_ID).unwrap(),
            1_000_000 - charged
        );
    }

    /// R0 finding: the TS reference's cancellation propagation
    /// (`server.ts`'s `req.on("close")`) never actually fires, since the
    /// listener is attached after the request body — and with it, that
    /// stream's own `close` — has already completed. This asserts the
    /// Rust replacement actually works: dropping `dispatch_local`'s future
    /// mid-`.await` (simulated deterministically via `tokio::time::timeout`,
    /// which drops the inner future when it elapses -- the same mechanism
    /// a real client disconnect would trigger if this handler's own future
    /// is dropped) must still release the budget reservation and cancel
    /// the caller-supplied token, even though no explicit `return` in
    /// `dispatch_local` ever runs.
    #[tokio::test]
    async fn dropping_the_future_mid_chat_releases_the_reservation_and_cancels_the_token() {
        let (_dir, ledger) = configured_ledger(1_000_000);
        let adapter = Arc::new(MockAdapter::new(vec![ModelInfo {
            id: "p".to_string(),
            memory_gb: 1.0,
        }]));
        adapter.set_chat_delay("p", std::time::Duration::from_secs(5));
        let supervisor = Supervisor::spawn(adapter, SupervisorConfig::default()).unwrap();
        let supervisor = BoundSupervisor::new(&paid_card("p"), supervisor);
        let cancel = CancellationToken::new();
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            content: "hi".to_string(),
        }];

        let outcome = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            dispatch_local(
                &[paid_card("p")],
                Some(&supervisor),
                Some(&ledger),
                &empty_profile(),
                DispatchInput::new("hi"),
                messages,
                cancel.clone(),
            ),
        )
        .await;
        assert!(
            outcome.is_err(),
            "expected the call to still be in flight (mock chat_delay is 5s) when the 200ms timeout fired"
        );

        // Not stuck reserved forever -- ReservationGuard's Drop released it
        // even though none of dispatch_local's own `return`s ran.
        assert_eq!(
            ledger.tenant_balance(budget::PERSONAL_TENANT_ID).unwrap(),
            1_000_000
        );
        // The same token the Supervisor/adapter call received is cancelled.
        assert!(cancel.is_cancelled());
    }
}
