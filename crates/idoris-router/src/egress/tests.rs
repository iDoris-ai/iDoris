//! 写过策略的 `any` 请求：原因码、每个出口、回填、审计。两台假上游都把收到的正文原样回显，
//! 所以「外部只看到占位符」和「调用方拿到原值」在同一次请求里都能断言。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use idoris_contracts::ComponentCard;
use idoris_contracts::common::{Capability, PrivacyClass, Tier};
use idoris_policy::inspect::redact::{RestoreTable, redact_segments};
use idoris_policy::inspect::{InspectCtx, Segment, SemanticHit, SemanticKind, inspect_segments};
use idoris_tenancy::event_log::EventLogStore;
use idoris_tenancy::privacy::{
    EgressMode, EgressPolicy, PrivacyAuditRecord, PrivacyOutcome, PrivacyStore,
};
use idoris_tenancy::virtual_key::MintedVirtualKey;
use idoris_tenancy::virtual_key::store::{VirtualKeyScope, VirtualKeyStore};
use rusqlite::Connection;
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

use super::document::Document;
use super::{SemanticScanError, SemanticScanner, Wire, restore};
use crate::budget::PERSONAL_TENANT_ID;
use crate::{AppState, HEADER_RECORD_ID, build_app};

const NAME: &str = "哨兵甲乙";
const PHONE: &str = "13812345678";
const MAIL: &str = "sentinel.leak@example.com";
const RESIDENT_ID: &str = "11010519491231002X";
const SENTINELS: [&str; 4] = [NAME, PHONE, MAIL, RESIDENT_ID];
const CHAT: &str = "/v1/chat/completions";
const ANY: (&str, &str) = ("x-idoris-privacy", "any");
const COMPLEX: (&str, &str) = ("x-idoris-complexity", "complex");
const TO_EXT: (&str, &str) = ("x-idoris-destinations", "ext");
const OUT: [(&str, &str); 3] = [ANY, COMPLEX, TO_EXT];

/// 正文里有这个键就让扫描任务崩掉。
pub(super) fn fail_scan_on_request(body: &Value) {
    assert!(body.get("fail_scan").is_none(), "scan failure requested");
}

/// 假 L1：按字面找几个词。
struct FakeL1;

const DICTIONARY: [(&str, SemanticKind); 3] = [
    (NAME, SemanticKind::Person),
    ("丙丁某某", SemanticKind::Person),
    ("月薪三万", SemanticKind::Compensation),
];

#[async_trait::async_trait]
impl SemanticScanner for FakeL1 {
    async fn scan(&self, segments: &[Segment<'_>]) -> Result<Vec<SemanticHit>, SemanticScanError> {
        let mut hits = Vec::new();
        for (segment, part) in segments.iter().enumerate() {
            for (needle, kind) in DICTIONARY {
                for (at, _) in part.text.match_indices(needle) {
                    hits.push(SemanticHit {
                        segment,
                        start: part.text[..at].encode_utf16().count(),
                        length: needle.encode_utf16().count(),
                        kind,
                    });
                }
            }
        }
        Ok(hits)
    }
}

struct FixedL1(Result<Vec<SemanticHit>, SemanticScanError>);

#[async_trait::async_trait]
impl SemanticScanner for FixedL1 {
    async fn scan(&self, _: &[Segment<'_>]) -> Result<Vec<SemanticHit>, SemanticScanError> {
        self.0.clone()
    }
}

struct HangingL1;

#[async_trait::async_trait]
impl SemanticScanner for HangingL1 {
    async fn scan(&self, _: &[Segment<'_>]) -> Result<Vec<SemanticHit>, SemanticScanError> {
        std::future::pending().await
    }
}

/// 把请求里的文字按各协议的回复形状回显；`fixed` 有值就回它。
struct Echo {
    fixed: Option<String>,
}

fn echoed_text(body: &Value) -> String {
    match &body["messages"][0]["content"] {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn sse(data: &Value) -> String {
    format!("data: {data}\n\n")
}

impl Respond for Echo {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let text = self.fixed.clone().unwrap_or_else(|| echoed_text(&body));
        let streamed = body["stream"] == true;
        let arguments = json!({"who": text}).to_string();
        match (request.url.path(), streamed) {
            ("/v1/embeddings", _) => ResponseTemplate::new(200)
                .set_body_json(json!({"data": [{"embedding": [0.5]}], "echo": body["input"]})),
            ("/v1/rerank", _) => ResponseTemplate::new(200).set_body_json(json!({
                "results": [{"index": 0, "relevance_score": 1.0, "document": body["documents"][0]}]
            })),
            ("/v1/messages", false) => ResponseTemplate::new(200).set_body_json(json!({
                "type": "message",
                "content": [
                    {"type": "text", "text": text},
                    {"type": "tool_use", "id": "t", "name": "f", "input": {"who": text}},
                ],
            })),
            ("/v1/messages", true) => {
                let mut out = String::new();
                let mut event = |name: &str, data: Value| {
                    out.push_str(&format!("event: {name}\ndata: {data}\n\n"));
                };
                event("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}));
                for part in text.chars() {
                    event("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": part.to_string()}}));
                }
                event("content_block_stop", json!({"type": "content_block_stop", "index": 0}));
                for part in arguments.chars() {
                    event("content_block_delta", json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": part.to_string()}}));
                }
                event("content_block_stop", json!({"type": "content_block_stop", "index": 1}));
                event("message_stop", json!({"type": "message_stop"}));
                ResponseTemplate::new(200).set_body_raw(out, "text/event-stream")
            }
            (_, false) => ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"index": 0, "finish_reason": "stop", "message": {
                    "role": "assistant", "content": text,
                    "tool_calls": [{"id": "c", "type": "function", "function": {"name": "f", "arguments": arguments}}],
                }}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            })),
            (_, true) => {
                let mut out = String::new();
                for part in text.chars() {
                    out.push_str(&sse(&json!({"id": "x", "choices": [{"index": 0, "delta": {"content": part.to_string()}}]})));
                }
                for part in arguments.chars() {
                    out.push_str(&sse(&json!({"id": "x", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": part.to_string()}}]}}]})));
                }
                out.push_str(&sse(&json!({"id": "x", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})));
                out.push_str("data: [DONE]\n\n");
                ResponseTemplate::new(200).set_body_raw(out, "text/event-stream")
            }
        }
    }
}

async fn echo_server(fixed: Option<&str>) -> MockServer {
    let server = MockServer::start().await;
    mount_echo(&server, fixed).await;
    server
}

async fn mount_echo(server: &MockServer, fixed: Option<&str>) {
    Mock::given(method("POST"))
        .respond_with(Echo {
            fixed: fixed.map(str::to_string),
        })
        .mount(server)
        .await;
}

fn card(id: &str, endpoint: &str) -> ComponentCard {
    let mut card = crate::tests::resident_component_card(id, endpoint);
    card.provider.capabilities = vec![Capability::Chat, Capability::Embedding, Capability::Rerank];
    card.extensions.as_mut().unwrap().insert(
        "idoris_role_models".to_string(),
        json!({"daily": id, "embed": format!("{id}-embed"), "rerank": format!("{id}-rerank")}),
    );
    card
}

fn external(id: &str, endpoint: &str) -> ComponentCard {
    let mut card = card(id, endpoint);
    card.provider.privacy_class = PrivacyClass::Any;
    card.privacy_class = PrivacyClass::Any;
    card
}

struct Rig {
    ext: MockServer,
    local: MockServer,
    store: Arc<PrivacyStore>,
    events: Arc<EventLogStore>,
    state: AppState,
    dir: tempfile::TempDir,
}

struct Reply {
    status: u16,
    headers: HeaderMap,
    text: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap()
    }

    #[track_caller]
    fn assert_privacy(&self, outcome: &str, reason: Option<&str>, redacted: &str) {
        assert_eq!(self.header("x-idoris-privacy-outcome"), Some(outcome));
        assert_eq!(self.header("x-idoris-privacy-reason"), reason);
        assert_eq!(self.header("x-idoris-redacted"), Some(redacted));
    }
}

impl Rig {
    async fn new(mode: EgressMode, allowed: &[&str]) -> Self {
        Self::replying(mode, allowed, None).await
    }

    async fn replying(mode: EgressMode, allowed: &[&str], fixed: Option<&str>) -> Self {
        let (ext, local) = tokio::join!(echo_server(fixed), echo_server(None));
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idoris.sqlite3");
        let store = Arc::new(PrivacyStore::open(&db).unwrap());
        let events = Arc::new(EventLogStore::open(&db).unwrap());
        store
            .put_policy(
                PERSONAL_TENANT_ID,
                &EgressPolicy {
                    egress_mode: mode,
                    allowed_destinations: allowed.iter().map(ToString::to_string).collect(),
                },
                1,
            )
            .unwrap();
        let state = AppState {
            cards: vec![card("local", &local.uri()), external("ext", &ext.uri())],
            privacy_store: Some(store.clone()),
            event_log: Some(events.clone()),
            semantic_scanner: Some(Arc::new(FakeL1)),
            ..AppState::default()
        };
        Self {
            ext,
            local,
            store,
            events,
            state,
            dir,
        }
    }

    fn app(&self) -> Router {
        build_app(self.state.clone())
    }

    async fn send(&self, path: &str, headers: &[(&str, &str)], body: &Value) -> Reply {
        send(self.app(), path, headers, body).await
    }

    async fn received(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .map(|request| String::from_utf8(request.body).unwrap())
            .collect()
    }

    /// 审计可能由后台任务写，等到有为止；多等一会儿确认没有第二条。
    async fn audits(&self) -> Vec<PrivacyAuditRecord> {
        let list = || self.store.list_audit(PERSONAL_TENANT_ID, 0, 100).unwrap();
        for _ in 0..200 {
            if !list().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        list()
    }

    fn inspected_reason(&self, reply: &Reply) -> Option<Value> {
        self.events
            .events_for_record(
                Some(PERSONAL_TENANT_ID),
                reply.header(HEADER_RECORD_ID).unwrap(),
            )
            .unwrap()
            .into_iter()
            .find(|entry| entry.event.event_type.as_str() == "inspected")
            .unwrap()
            .event
            .metadata
            .remove("reason")
    }

    /// 库文件（全部表、事件日志、审计）里没有任何原值。
    fn assert_nothing_stored(&self) {
        for entry in std::fs::read_dir(self.dir.path()).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            for sentinel in SENTINELS {
                assert!(
                    !bytes
                        .windows(sentinel.len())
                        .any(|window| window == sentinel.as_bytes()),
                    "a stored file contains an original value"
                );
            }
        }
    }
}

fn request(path: &str, headers: &[(&str, &str)], body: &Value) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(Body::from(body.to_string())).unwrap()
}

async fn send(app: Router, path: &str, headers: &[(&str, &str)], body: &Value) -> Reply {
    let response = app.oneshot(request(path, headers, body)).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    if let Some(length) = parts.headers.get("content-length") {
        assert_eq!(length.to_str().unwrap(), bytes.len().to_string());
    }
    Reply {
        status: parts.status.as_u16(),
        headers: parts.headers,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

fn chat(content: impl Into<Value>) -> Value {
    json!({"model": "idoris/daily", "messages": [{"role": "user", "content": content.into()}]})
}

fn secret_text() -> String {
    format!("请{NAME}联系 {PHONE}，抄送 {MAIL}")
}

#[track_caller]
fn assert_clean(bodies: &[String]) {
    for body in bodies {
        for sentinel in SENTINELS {
            assert!(
                !body.contains(sentinel),
                "an original value left the machine"
            );
        }
    }
}

fn kinds(entries: &[(&str, u64)]) -> BTreeMap<String, u64> {
    entries
        .iter()
        .map(|(kind, count)| (kind.to_string(), *count))
        .collect()
}

/// 把流里的增量拼回来：正文和工具参数。
fn collect_stream(text: &str) -> (String, String) {
    let (mut content, mut arguments) = (String::new(), String::new());
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        let delta = &event["choices"][0]["delta"];
        for piece in [&delta["content"], &event["delta"]["text"]] {
            content.push_str(piece.as_str().unwrap_or_default());
        }
        for piece in [
            &delta["tool_calls"][0]["function"]["arguments"],
            &event["delta"]["partial_json"],
        ] {
            arguments.push_str(piece.as_str().unwrap_or_default());
        }
    }
    (content, arguments)
}

// ---- 原因码 ----

struct Local {
    name: &'static str,
    reason: Option<&'static str>,
    mode: EgressMode,
    allowed: &'static [&'static str],
    headers: Vec<(&'static str, &'static str)>,
    body: Value,
    l1: Option<Arc<dyn SemanticScanner>>,
    killed: bool,
    corrupt: bool,
}

fn local(name: &'static str, reason: Option<&'static str>, body: Value) -> Local {
    Local {
        name,
        reason,
        mode: EgressMode::Redact,
        allowed: &["ext"],
        headers: OUT.to_vec(),
        body,
        l1: Some(Arc::new(FakeL1)),
        killed: false,
        corrupt: false,
    }
}

fn local_cases() -> Vec<Local> {
    let secret = || chat(secret_text());
    let image =
        || chat(json!([{"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]));
    let id = || chat(format!("证件 {RESIDENT_ID}"));
    let huge = || "x".repeat(256 * 1024 + 1);
    let mut failing = chat("x ".repeat(20 * 1024));
    failing["fail_scan"] = json!(true);
    let mut numeric = chat("hi");
    numeric["messages"][0]["extra"] = json!(13_812_345_678_u64);
    let mut structural = chat("hi");
    structural["messages"][0]["name"] = json!(NAME);
    let outside = SemanticHit {
        segment: 0,
        start: 0,
        length: 10_000,
        kind: SemanticKind::Person,
    };
    vec![
        Local {
            headers: vec![ANY, TO_EXT],
            ..local("simple", None, id())
        },
        Local {
            headers: vec![ANY, TO_EXT],
            killed: true,
            corrupt: true,
            ..local("simple beats everything", None, secret())
        },
        Local {
            killed: true,
            ..local("killed", Some("remote_kill_switch"), chat("hi"))
        },
        Local {
            killed: true,
            corrupt: true,
            ..local("killed first", Some("remote_kill_switch"), id())
        },
        Local {
            corrupt: true,
            ..local("unreadable policy", Some("policy_unavailable"), chat("hi"))
        },
        Local {
            corrupt: true,
            headers: vec![ANY, COMPLEX],
            ..local(
                "policy before destination",
                Some("policy_unavailable"),
                id(),
            )
        },
        Local {
            headers: vec![ANY, COMPLEX],
            ..local("no header", Some("no_allowed_destination"), chat("hi"))
        },
        Local {
            headers: vec![ANY, COMPLEX, ("x-idoris-destinations", " , ")],
            ..local("blank header", Some("no_allowed_destination"), chat("hi"))
        },
        Local {
            allowed: &[],
            ..local("empty policy", Some("no_allowed_destination"), chat("hi"))
        },
        Local {
            allowed: &["other"],
            ..local(
                "disjoint, before the scan",
                Some("no_allowed_destination"),
                id(),
            )
        },
        local("scan failed", Some("inspect_failed"), failing),
        local("too large", Some("input_too_large"), chat(huge())),
        local(
            "too large before opaque",
            Some("input_too_large"),
            chat(json!([{"type": "image", "source": huge()}])),
        ),
        local("image", Some("uninspectable_content"), image()),
        local(
            "opaque before always-blocked",
            Some("uninspectable_content"),
            chat(json!([{"type": "text", "text": RESIDENT_ID}, {"type": "file", "file_id": "f"}])),
        ),
        local("resident id", Some("privacy_tightened_by_content"), id()),
        Local {
            l1: None,
            mode: EgressMode::Block,
            ..local(
                "rules before L1",
                Some("privacy_tightened_by_content"),
                id(),
            )
        },
        local(
            "pay",
            Some("privacy_tightened_by_content"),
            chat("月薪三万"),
        ),
        Local {
            mode: EgressMode::Block,
            ..local(
                "L1 always-blocked before the mode",
                Some("privacy_tightened_by_content"),
                chat(format!("{NAME}月薪三万")),
            )
        },
        Local {
            l1: None,
            ..local("no L1", Some("semantic_check_unavailable"), chat("hi"))
        },
        Local {
            l1: None,
            mode: EgressMode::Block,
            ..local(
                "no L1 before the mode",
                Some("semantic_check_unavailable"),
                secret(),
            )
        },
        Local {
            l1: Some(Arc::new(FixedL1(Err(SemanticScanError)))),
            ..local("L1 failed", Some("semantic_check_unavailable"), chat("hi"))
        },
        Local {
            l1: Some(Arc::new(FixedL1(Ok(vec![outside])))),
            ..local(
                "L1 nonsense",
                Some("semantic_check_unavailable"),
                chat("hi"),
            )
        },
        Local {
            mode: EgressMode::Block,
            ..local("block", Some("egress_blocked_by_policy"), secret())
        },
        local("number", Some("redaction_residual"), numeric),
        local("structural field", Some("redaction_residual"), structural),
    ]
}

#[tokio::test]
async fn every_reason_keeps_the_original_request_on_this_machine() {
    for case in local_cases() {
        let mut rig = Rig::new(case.mode, case.allowed).await;
        rig.state.semantic_scanner = case.l1;
        rig.state
            .remote_kill_switch
            .store(case.killed, Ordering::SeqCst);
        if case.corrupt {
            Connection::open(rig.dir.path().join("idoris.sqlite3"))
                .unwrap()
                .execute(
                    "UPDATE privacy_policies SET allowed_destinations = 'broken'",
                    [],
                )
                .unwrap();
        }
        let mut headers = case.headers.clone();
        headers.push(("x-idoris-request-id", "req-1"));
        let reply = rig.send(CHAT, &headers, &case.body).await;
        let name = case.name;
        assert_eq!(reply.status, 200, "{name}");
        assert!(Rig::received(&rig.ext).await.is_empty(), "{name}");
        let served = Rig::received(&rig.local).await;
        assert_eq!(served.len(), 1, "{name}");
        let mut expected = case.body.clone();
        expected["model"] = json!("local");
        expected["stream"] = json!(false);
        assert!(
            serde_json::from_str::<Value>(&served[0]).unwrap() == expected,
            "{name}: the local model must see the original request"
        );
        assert_eq!(
            reply.header("x-idoris-privacy-outcome"),
            Some("local"),
            "{name}"
        );
        assert_eq!(
            reply.header("x-idoris-privacy-reason"),
            case.reason,
            "{name}"
        );
        assert_eq!(reply.header("x-idoris-redacted"), Some("0"), "{name}");
        assert_eq!(
            rig.inspected_reason(&reply),
            case.reason.map(Value::from),
            "{name}"
        );
        let audits = rig.audits().await;
        assert_eq!(audits.len(), 1, "{name}");
        assert_eq!(audits[0].outcome, PrivacyOutcome::Local, "{name}");
        assert_eq!(audits[0].reason.as_deref(), case.reason, "{name}");
        assert_eq!(audits[0].destination, None, "{name}");
        assert_eq!(audits[0].request_id, "req-1", "{name}");
        assert_eq!(reply.header("x-idoris-request-id"), Some("req-1"), "{name}");
        rig.assert_nothing_stored();
    }
}

#[tokio::test]
async fn local_only_requests_are_untouched_and_unaudited() {
    let rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    for headers in [
        vec![COMPLEX, TO_EXT],
        vec![("x-idoris-privacy", "local_only"), COMPLEX],
    ] {
        let reply = rig.send(CHAT, &headers, &chat(secret_text())).await;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("x-idoris-privacy-outcome"), None);
        assert_eq!(reply.header("x-idoris-redacted"), None);
        assert_eq!(reply.header("x-idoris-request-id"), None);
    }
    assert!(Rig::received(&rig.ext).await.is_empty());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        rig.store
            .list_audit(PERSONAL_TENANT_ID, 0, 10)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn each_tenant_has_its_own_policy_and_audit() {
    let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    rig.state.deploy_mode = idoris_contracts::DeployMode::Tenant;
    let policy = EgressPolicy {
        egress_mode: EgressMode::Redact,
        allowed_destinations: vec!["ext".to_string()],
    };
    rig.store.put_policy("acme", &policy, 1).unwrap();
    let keys = Arc::new(std::sync::Mutex::new(
        VirtualKeyStore::new(Connection::open_in_memory().unwrap()).unwrap(),
    ));
    rig.state.virtual_key_authenticator =
        Some(crate::auth::VirtualKeyAuthenticator::new(keys.clone()));
    for (tenant, outcome) in [("acme", Some("external")), ("other", None)] {
        let key = MintedVirtualKey::mint();
        let scope = VirtualKeyScope {
            owner: "member".into(),
            tenant_id: Some(tenant.into()),
            allowed_privacy: vec![PrivacyClass::LocalOnly, PrivacyClass::Any],
            allowed_roles: vec!["daily".into()],
            budget_ref: None,
            expires_at_ms: None,
            admin_scopes: Vec::new(),
        };
        keys.lock()
            .unwrap()
            .insert_active(&key.key_id, key.hash, &scope)
            .unwrap();
        let bearer = format!("Bearer {}", key.secret.expose_secret());
        let mut headers = OUT.to_vec();
        headers.push(("x-idoris-tenant", tenant));
        headers.push(("authorization", &bearer));
        let reply = rig.send(CHAT, &headers, &chat("hi")).await;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("x-idoris-privacy-outcome"), outcome);
    }
    assert_eq!(rig.store.list_audit("acme", 0, 10).unwrap().len(), 1);
    assert!(rig.store.list_audit("other", 0, 10).unwrap().is_empty());
}

// ---- 外发 ----

#[tokio::test]
async fn a_clean_request_goes_out_verbatim_even_in_block_mode() {
    let rig = Rig::new(EgressMode::Block, &["ext"]).await;
    let body = chat("看看 [PERSON_1] 怎么写");
    let reply = rig.send(CHAT, &OUT, &body).await;
    assert_eq!(reply.status, 200);
    reply.assert_privacy("external", None, "0");
    let mut expected = body.clone();
    expected["model"] = json!("ext");
    expected["stream"] = json!(false);
    let sent = Rig::received(&rig.ext).await;
    assert_eq!(serde_json::from_str::<Value>(&sent[0]).unwrap(), expected);
    let audits = rig.audits().await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].outcome, PrivacyOutcome::External);
    assert_eq!(audits[0].destination.as_deref(), Some("ext"));
}

#[tokio::test]
async fn every_direct_endpoint_sends_placeholders_and_returns_originals() {
    let secret = secret_text();
    let message = json!([{"role": "user", "content": secret}]);
    let cases = [
        (CHAT, json!({"model": "idoris/daily", "messages": message})),
        (
            CHAT,
            json!({"model": "idoris/daily", "messages": message, "stream": true}),
        ),
        (
            "/v1/messages",
            json!({"model": "idoris/daily", "max_tokens": 9, "messages": message}),
        ),
        (
            "/v1/messages",
            json!({"model": "idoris/daily", "max_tokens": 9, "messages": message, "stream": true}),
        ),
        (
            "/v1/embeddings",
            json!({"model": "idoris/daily", "input": [secret]}),
        ),
        (
            "/v1/rerank",
            json!({"model": "idoris/daily", "query": NAME, "documents": [secret]}),
        ),
    ];
    for (path, body) in cases {
        let rig = Rig::new(EgressMode::Redact, &["ext"]).await;
        let reply = rig.send(path, &OUT, &body).await;
        assert_eq!(reply.status, 200, "{path}");
        reply.assert_privacy("redacted", None, "3");
        let sent = Rig::received(&rig.ext).await;
        assert_eq!(sent.len(), 1, "{path}");
        assert!(Rig::received(&rig.local).await.is_empty(), "{path}");
        assert_clean(&sent);
        assert!(sent[0].contains("请[PERSON_1]联系"), "{path}");
        assert!(!reply.text.contains("PERSON_1"), "{path}");
        if body["stream"] == true {
            let (content, arguments) = collect_stream(&reply.text);
            assert!(content == secret, "{path}: content was not restored");
            let arguments: Value = serde_json::from_str(&arguments).unwrap();
            assert!(
                arguments["who"] == secret,
                "{path}: arguments were not restored"
            );
        } else {
            assert!(reply.text.contains(&secret), "{path}: not restored");
        }
        let audits = rig.audits().await;
        assert_eq!(audits.len(), 1, "{path}");
        assert_eq!(audits[0].outcome, PrivacyOutcome::Redacted, "{path}");
        assert_eq!(audits[0].destination.as_deref(), Some("ext"), "{path}");
        let people = if path == "/v1/rerank" { 2 } else { 1 };
        assert_eq!(
            audits[0].kinds,
            kinds(&[("person", people), ("cn_mobile", 1), ("email_address", 1)]),
            "{path}"
        );
        rig.assert_nothing_stored();
    }
}

#[tokio::test]
async fn without_l1_no_endpoint_leaves_this_machine() {
    let message = json!([{"role": "user", "content": "hi"}]);
    for (path, body) in [
        (CHAT, json!({"model": "idoris/daily", "messages": message})),
        (
            CHAT,
            json!({"model": "idoris/daily", "messages": message, "stream": true}),
        ),
        (CHAT, json!({"model": "ext", "messages": message})),
        (
            "/v1/messages",
            json!({"model": "idoris/daily", "messages": message}),
        ),
        (
            "/v1/messages",
            json!({"model": "idoris/daily", "messages": message, "stream": true}),
        ),
        (
            "/v1/embeddings",
            json!({"model": "idoris/daily", "input": "hi"}),
        ),
        (
            "/v1/rerank",
            json!({"model": "idoris/daily", "query": "q", "documents": ["hi"]}),
        ),
    ] {
        let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
        rig.state.semantic_scanner = None;
        let reply = rig.send(path, &OUT, &body).await;
        assert_eq!(reply.status, 200, "{path}");
        reply.assert_privacy("local", Some("semantic_check_unavailable"), "0");
        assert!(Rig::received(&rig.ext).await.is_empty(), "{path}");
        assert_eq!(rig.audits().await.len(), 1, "{path}");
    }
}

#[tokio::test]
async fn a_connection_retry_sends_the_same_redacted_body() {
    let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = reserved.local_addr().unwrap();
    drop(reserved);
    rig.state.cards[1].endpoint = format!("http://{addr}");
    let (app, body) = (rig.app(), chat(secret_text()));
    let (reply, server) = tokio::join!(send(app, CHAT, &OUT, &body), async {
        // 第一次连接被拒绝；重试之前上游才起来。
        tokio::time::sleep(Duration::from_millis(100)).await;
        let server = MockServer::builder()
            .listener(std::net::TcpListener::bind(addr).unwrap())
            .start()
            .await;
        mount_echo(&server, None).await;
        server
    });
    assert_eq!(reply.status, 200);
    reply.assert_privacy("redacted", None, "3");
    assert!(reply.text.contains(&secret_text()));
    let sent = Rig::received(&server).await;
    assert_eq!(sent.len(), 1);
    assert_clean(&sent);
}

#[tokio::test]
async fn the_idempotency_cache_holds_only_the_redacted_reply() {
    let rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    let app = rig.app();
    let mut headers = OUT.to_vec();
    headers.push(("x-idoris-request-id", "same"));
    let first = send(app.clone(), CHAT, &headers, &chat(format!("找{NAME}"))).await;
    assert!(first.text.contains(NAME));
    // 原值不同、脱敏后相同：命中缓存，回填的是这个请求自己的原值。
    let second = send(app, CHAT, &headers, &chat("找丙丁某某")).await;
    assert_eq!(second.header("x-idoris-cached"), Some("true"));
    assert!(second.text.contains("丙丁某某"));
    assert!(!second.text.contains(NAME));
    second.assert_privacy("redacted", None, "1");
    assert_eq!(Rig::received(&rig.ext).await.len(), 1);
    assert_eq!(rig.audits().await.len(), 2);
}

#[tokio::test]
async fn no_usable_external_falls_back_to_local_with_the_same_body() {
    let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    // 路由策略只给本机层。
    rig.state.cards[1].provider.tier = Tier::Remote;
    let reply = rig.send(CHAT, &OUT, &chat(secret_text())).await;
    assert_eq!(reply.status, 200);
    reply.assert_privacy("local", None, "0");
    assert!(reply.text.contains(&secret_text()));
    assert!(Rig::received(&rig.ext).await.is_empty());
    assert_clean(&Rig::received(&rig.local).await);
    let audits = rig.audits().await;
    assert_eq!(audits.len(), 1);
    assert_eq!(
        (audits[0].outcome, &audits[0].destination),
        (PrivacyOutcome::Local, &None)
    );
}

#[tokio::test]
async fn an_external_outside_the_intersection_is_never_used() {
    let mut rig = Rig::new(EgressMode::Redact, &["ext", "third"]).await;
    let third = echo_server(None).await;
    rig.state.cards.push(external("third", &third.uri()));
    let headers = [
        ANY,
        COMPLEX,
        ("x-idoris-destinations", "nowhere,, third "),
        ("x-idoris-destinations", ""),
    ];
    let reply = rig.send(CHAT, &headers, &chat("hi")).await;
    reply.assert_privacy("external", None, "0");
    assert_eq!(Rig::received(&third).await.len(), 1);
    assert!(Rig::received(&rig.ext).await.is_empty());
}

#[tokio::test]
async fn paid_externals_are_skipped_where_they_cannot_be_settled() {
    for (path, stream) in [("/v1/messages", false), (CHAT, true)] {
        let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
        rig.state.cards[1].provider.cost.input_per_m = 1_000_000.0;
        let mut body = chat("hi");
        body["stream"] = json!(stream);
        let reply = rig.send(path, &OUT, &body).await;
        assert_eq!(reply.status, 200, "{path}");
        reply.assert_privacy("local", None, "0");
    }
}

// ---- 点名 ----

#[tokio::test]
async fn a_named_external_is_the_only_destination() {
    let mut rig = Rig::new(EgressMode::Redact, &["ext", "third"]).await;
    let third = echo_server(None).await;
    rig.state.cards.push(external("third", &third.uri()));
    let mut body = chat("hi");
    body["model"] = json!("third");
    let named = [ANY, ("x-idoris-destinations", "ext,third")];
    rig.send(CHAT, &named, &body)
        .await
        .assert_privacy("external", None, "0");
    assert_eq!(Rig::received(&third).await.len(), 1);
    // 点名的那个没被授权，不换成别的外部模型；本机按日常模型处理。
    let reply = rig.send(CHAT, &[ANY, TO_EXT], &body).await;
    reply.assert_privacy("local", Some("no_allowed_destination"), "0");
    let served = Rig::received(&rig.local).await;
    assert_eq!(served.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&served[0]).unwrap()["model"],
        "local"
    );
    assert!(Rig::received(&rig.ext).await.is_empty());
}

#[tokio::test]
async fn a_named_external_the_route_refuses_is_served_by_the_matching_local_model() {
    for (path, model) in [
        (CHAT, "local"),
        ("/v1/messages", "local"),
        ("/v1/embeddings", "local-embed"),
        ("/v1/rerank", "local-rerank"),
    ] {
        let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
        rig.state.cards[1].provider.tier = Tier::Remote;
        let body = json!({
            "model": "ext", "query": NAME, "documents": [NAME], "input": [NAME],
            "messages": [{"role": "user", "content": NAME}],
        });
        // 调用方声明的能力不决定改用哪个本机角色。
        let headers = [ANY, TO_EXT, ("x-idoris-capabilities", "chat,embedding")];
        let reply = rig.send(path, &headers, &body).await;
        assert_eq!(reply.status, 200, "{path}");
        reply.assert_privacy("local", None, "0");
        assert!(reply.text.contains(NAME), "{path}");
        let served = Rig::received(&rig.local).await;
        assert_eq!(
            serde_json::from_str::<Value>(&served[0]).unwrap()["model"],
            model
        );
        assert!(Rig::received(&rig.ext).await.is_empty(), "{path}");
        assert_eq!(rig.audits().await.len(), 1, "{path}");
    }
}

#[tokio::test]
async fn naming_an_external_uses_the_tiers_of_the_shipped_complex_rule() {
    for path in [CHAT, "/v1/messages", "/v1/embeddings", "/v1/rerank"] {
        let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
        rig.state.cards[1].provider.tier = Tier::Remote;
        rig.state.routing_policy =
            serde_yaml::from_str(include_str!("../../../../config/routing-policy.yaml")).unwrap();
        let body = json!({
            "model": "ext", "query": NAME, "documents": [NAME], "input": [NAME],
            "messages": [{"role": "user", "content": NAME}],
        });
        let reply = rig.send(path, &[ANY, TO_EXT], &body).await;
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(
            reply.header("x-idoris-privacy-outcome"),
            Some("redacted"),
            "{path}"
        );
        assert_clean(&Rig::received(&rig.ext).await);
        assert!(Rig::received(&rig.local).await.is_empty(), "{path}");
    }
}

#[tokio::test]
async fn a_name_a_local_candidate_also_uses_is_not_a_named_external() {
    let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    rig.state.cards[1]
        .extensions
        .as_mut()
        .unwrap()
        .insert("idoris_role_models".to_string(), json!({"daily": "local"}));
    let mut body = chat("hi");
    body["model"] = json!("local");
    let reply = rig.send(CHAT, &[ANY, TO_EXT], &body).await;
    reply.assert_privacy("local", None, "0");
    assert!(Rig::received(&rig.ext).await.is_empty());
}

#[tokio::test]
async fn a_provider_id_wins_over_another_externals_model_name() {
    let mut rig = Rig::new(EgressMode::Redact, &["ext", "third"]).await;
    let third = echo_server(None).await;
    let mut other = external("third", &third.uri());
    other
        .extensions
        .as_mut()
        .unwrap()
        .insert("idoris_role_models".to_string(), json!({"daily": "ext"}));
    rig.state.cards.insert(0, other);
    let mut body = chat("hi");
    body["model"] = json!("ext");
    let reply = rig
        .send(CHAT, &[ANY, ("x-idoris-destinations", "ext,third")], &body)
        .await;
    reply.assert_privacy("external", None, "0");
    assert_eq!(Rig::received(&rig.ext).await.len(), 1);
    assert!(Rig::received(&third).await.is_empty());
}

#[tokio::test]
async fn an_upstream_that_never_connected_is_not_recorded_as_external() {
    for (path, stream) in [
        (CHAT, false),
        (CHAT, true),
        ("/v1/messages", false),
        ("/v1/messages", true),
    ] {
        let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
        let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        rig.state.cards[1].endpoint = format!("http://{}", reserved.local_addr().unwrap());
        drop(reserved);
        let mut body = chat("hi");
        body["stream"] = json!(stream);
        let reply = rig.send(path, &OUT, &body).await;
        assert!(reply.status >= 500, "{path} {stream}");
        reply.assert_privacy("local", None, "0");
        let audits = rig.audits().await;
        assert_eq!(audits.len(), 1, "{path} {stream}");
        assert_eq!(audits[0].destination, None, "{path} {stream}");
    }
}

#[tokio::test]
async fn a_mislabelled_stream_is_still_restored_event_by_event() {
    let rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    rig.ext.reset().await;
    let raw = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"[PERS\"}}]}\n\n\
               data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ON_1]\"}}]}\n\ndata: [DONE]\n\n";
    wiremock::Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_raw(raw, "application/json"))
        .mount(&rig.ext)
        .await;
    let mut body = chat(NAME);
    body["stream"] = json!(true);
    let reply = rig.send(CHAT, &OUT, &body).await;
    reply.assert_privacy("redacted", None, "1");
    assert!(reply.text.contains(NAME), "{}", reply.text);
    assert!(!reply.text.contains("PERS"), "{}", reply.text);
}

#[tokio::test]
async fn a_restored_reply_holds_the_proxy_permit_until_the_client_is_done() {
    for stream in [false, true] {
        let rig = Rig::new(EgressMode::Redact, &["ext"]).await;
        let all = rig.state.proxy.available_permits_for_test();
        let mut body = chat(NAME);
        body["stream"] = json!(stream);
        let response = rig.app().oneshot(request(CHAT, &OUT, &body)).await.unwrap();
        let mut data = response.into_body().into_data_stream();
        let first = futures_util::StreamExt::next(&mut data)
            .await
            .unwrap()
            .unwrap();
        drop(data);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            rig.state.proxy.available_permits_for_test(),
            all - 1,
            "{stream}"
        );
        drop(first);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            rig.state.proxy.available_permits_for_test(),
            all,
            "{stream}"
        );
    }
}

#[test]
fn an_escaped_arguments_key_is_still_json_text() {
    let mut seen = Vec::new();
    super::json_text::rewrite::<std::convert::Infallible>(
        r#"{"argum\u0065nts":"{}","b":"x"}"#,
        |token| {
            seen.push(token.under_arguments);
            Ok(None)
        },
    )
    .unwrap();
    assert_eq!(seen, [false, true, false, false]);
}

// ---- 订阅中转 ----

#[tokio::test]
async fn the_subscription_relay_gets_the_redacted_messages() {
    use crate::subscription::config::{SANDBOX_PROFILE_ID, SubscriptionConfig};
    use crate::subscription::runtime::{SubscriptionRuntimeHandle, authorize_subscription};
    use idoris_upstream::subscription::profile::{SandboxProfile, SubscriptionCli};
    use idoris_upstream::subscription::relay::SubscriptionRelayConfig;
    use std::os::unix::fs::PermissionsExt;

    for stream in [false, true] {
        let mut rig = Rig::new(EgressMode::Redact, &["subscription"]).await;
        let bin = tempfile::tempdir().unwrap();
        let (program, seen) = (bin.path().join("claude"), bin.path().join("seen"));
        std::fs::write(
            &program,
            format!("#!/bin/sh\nexec tee '{}'\n", seen.display()),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let card: ComponentCard = serde_yaml::from_str(include_str!(
            "../../../../config/components/subscription.yaml"
        ))
        .unwrap();
        let config = SubscriptionConfig::snapshot(
            Some("personal"),
            Some("1"),
            None,
            Some(SANDBOX_PROFILE_ID),
            Some("claude"),
        );
        let authorized = authorize_subscription(&config, &card).unwrap().unwrap();
        let relay = SubscriptionRelayConfig::with_environment(
            SandboxProfile::fixed(SubscriptionCli::Claude),
            BTreeMap::from([(
                "PATH".to_string(),
                format!("{}:/usr/bin:/bin", bin.path().display()),
            )]),
        );
        let handle =
            SubscriptionRuntimeHandle::build_with_relay_config(authorized, &card, relay).unwrap();
        rig.state.subscriptions.insert(handle).unwrap();
        rig.state.cards.push(card);
        rig.state.routing_policy =
            serde_yaml::from_str(include_str!("../../../../config/routing-policy.yaml")).unwrap();

        let mut body = chat(secret_text());
        body["stream"] = json!(stream);
        let mut request = request(
            CHAT,
            &[ANY, COMPLEX, ("x-idoris-destinations", "subscription")],
            &body,
        );
        request
            .extensions_mut()
            .insert(ConnectInfo(crate::connection::ConnectionInfo::for_peer(
                "127.0.0.1:4000".parse().unwrap(),
            )));
        let response = rig.app().oneshot(request).await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let reply = Reply {
            status: 200,
            headers,
            text: String::from_utf8(bytes.to_vec()).unwrap(),
        };
        reply.assert_privacy("redacted", None, "3");
        let sent = std::fs::read_to_string(&seen).unwrap();
        assert!(sent.contains("[PERSON_1]"));
        assert_clean(&[sent]);
        // 订阅中转不管要不要流式都回一个完整的 JSON。
        let restored = reply.json()["choices"][0]["message"]["content"].clone();
        assert!(
            restored.as_str().unwrap().contains(&secret_text()),
            "not restored"
        );
        let audits = rig.audits().await;
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].destination.as_deref(), Some("subscription"));
        rig.assert_nothing_stored();
    }
}

// ---- 回填失败、挂断、写不进审计 ----

#[tokio::test]
async fn a_reply_that_breaks_a_placeholder_is_an_error_not_a_leak() {
    for broken in ["找 PERSON_1", "找 [PERSON_7]"] {
        for path in [CHAT, "/v1/messages"] {
            for stream in [false, true] {
                let rig = Rig::replying(EgressMode::Redact, &["ext"], Some(broken)).await;
                let mut body = chat(NAME);
                body["stream"] = json!(stream);
                let reply = rig.send(path, &OUT, &body).await;
                reply.assert_privacy("redacted", None, "1");
                if stream {
                    assert_eq!(reply.status, 200);
                    assert!(!reply.text.contains("[DONE]"));
                    assert!(!reply.text.contains("message_stop"));
                    let last = reply.text.trim_end().rsplit("\n\n").next().unwrap();
                    assert_eq!(last.starts_with("event: error\n"), path == "/v1/messages");
                    let data = last.split("data: ").nth(1).unwrap();
                    let event: Value = serde_json::from_str(data).unwrap();
                    assert_eq!(event["error"]["type"], "restore_failed");
                    assert_eq!(event["error"]["reason_code"], "restore_failed");
                } else {
                    assert_eq!(reply.status, 502);
                    assert_eq!(reply.json()["error"]["type"], "restore_failed");
                    assert_eq!(reply.json()["error"]["reason_code"], "restore_failed");
                    assert!(!reply.text.contains("PERSON_"));
                }
                let audits = rig.audits().await;
                assert_eq!(audits.len(), 1);
                assert_eq!(audits[0].reason.as_deref(), Some("restore_failed"));
                assert_eq!(audits[0].outcome, PrivacyOutcome::Redacted);
            }
        }
    }
}

#[tokio::test]
async fn hanging_up_still_leaves_exactly_one_audit() {
    // 流到一半。
    let rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    let mut body = chat(secret_text());
    body["stream"] = json!(true);
    let response = rig.app().oneshot(request(CHAT, &OUT, &body)).await.unwrap();
    let mut stream = response.into_body().into_data_stream();
    stream.next().await.unwrap().unwrap();
    assert!(
        rig.store
            .list_audit(PERSONAL_TENANT_ID, 0, 10)
            .unwrap()
            .is_empty()
    );
    drop(stream);
    let audits = rig.audits().await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].outcome, PrivacyOutcome::Redacted);

    // L1 还没答复，响应头都没有。
    let mut rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    rig.state.semantic_scanner = Some(Arc::new(HangingL1));
    let pending = rig.app().oneshot(request(CHAT, &OUT, &chat("hi")));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), pending)
            .await
            .is_err()
    );
    let audits = rig.audits().await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].outcome, PrivacyOutcome::Local);
    assert!(Rig::received(&rig.ext).await.is_empty());
}

#[tokio::test]
async fn a_failed_audit_write_only_bumps_the_counter() {
    let rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    Connection::open(rig.dir.path().join("idoris.sqlite3"))
        .unwrap()
        .execute_batch("DROP TABLE privacy_audit")
        .unwrap();
    let reply = rig.send(CHAT, &OUT, &chat(secret_text())).await;
    assert_eq!(reply.status, 200);
    reply.assert_privacy("redacted", None, "3");
    assert_eq!(rig.state.audit_failures.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn no_local_model_is_reported_as_before_and_audited() {
    let mut rig = Rig::new(EgressMode::Block, &["ext"]).await;
    rig.state.cards.remove(0);
    let reply = rig.send(CHAT, &OUT, &chat(secret_text())).await;
    assert_eq!(reply.status, 503);
    assert_eq!(reply.json()["error"]["type"], "local_only_unavailable");
    reply.assert_privacy("local", Some("egress_blocked_by_policy"), "0");
    assert!(Rig::received(&rig.ext).await.is_empty());
    assert_eq!(rig.audits().await.len(), 1);
}

// ---- 扫描 ----

fn segments_of(body: &Value) -> Vec<(String, bool)> {
    Document::read(body.clone())
        .segments()
        .iter()
        .map(|segment| (segment.text.to_string(), segment.replaceable))
        .collect()
}

#[test]
fn structure_is_scanned_but_never_replaceable() {
    let parts = segments_of(&json!({
        "model": "m", "n": 3,
        "messages": [{"role": "user", "name": "n", "tool_call_id": "i", "content": "text"}],
    }));
    let replaceable: Vec<_> = parts
        .iter()
        .filter(|(_, replaceable)| *replaceable)
        .map(|(text, _)| text.as_str())
        .collect();
    assert_eq!(replaceable, ["text"]);
    for fixed in ["messages", "m", "3", "user", "n", "i", "tool_call_id"] {
        assert!(parts.contains(&(fixed.to_string(), false)), "{fixed}");
    }
}

#[test]
fn arguments_are_cut_after_decoding_and_kept_when_nothing_changes() {
    let raw = r#"{ "a\u0062": "x\"y", "n": 1.50, "n": 13812345678 }"#;
    let body =
        json!({"messages": [{"tool_calls": [{"function": {"name": "f", "arguments": raw}}]}]});
    let parts = segments_of(&body);
    for part in [
        ("ab", false),
        ("x\"y", true),
        ("1.50", false),
        ("13812345678", false),
    ] {
        assert!(parts.contains(&(part.0.to_string(), part.1)), "{part:?}");
    }
    let document = Document::read(body.clone());
    let same: Vec<String> = parts.iter().map(|(text, _)| text.clone()).collect();
    assert_eq!(document.write_back(same.clone()), body);
    let changed = same
        .into_iter()
        .map(|text| {
            if text == "x\"y" {
                "[\"]".to_string()
            } else {
                text
            }
        })
        .collect();
    let written = Document::read(body).write_back(changed);
    assert_eq!(
        written["messages"][0]["tool_calls"][0]["function"]["arguments"],
        r#"{ "a\u0062": "[\"]", "n": 1.50, "n": 13812345678 }"#
    );
}

#[test]
fn schemas_and_tool_arguments_are_not_attachments_but_their_data_urls_are() {
    let data_url = "data:image/png;base64,iVBORw0KGgo=";
    let schema = json!({"type": "object", "properties": {"file": {"type": "file"}}});
    let readable = [
        json!({"tools": [{"function": {"name": "f", "parameters": schema}}]}),
        json!({"tools": [{"name": "f", "input_schema": schema}]}),
        json!({"response_format": {"json_schema": {"schema": schema}}}),
        json!({"messages": [{"content": [{"type": "tool_use", "input": {"file": "a.txt", "type": "image", "content": [{"x": 1}]}}]}]}),
        json!({"arguments": "{\"file\":\"a.txt\",\"type\":\"image\"}"}),
    ];
    for body in readable {
        assert!(!Document::read(body.clone()).opaque, "{body}");
    }
    let opaque = [
        json!({"tools": [{"function": {"parameters": {"default": data_url}}}]}),
        json!({"messages": [{"content": [{"type": "tool_use", "input": {"file": data_url}}]}]}),
        json!({"arguments": json!({"file": data_url}).to_string()}),
        json!({"arguments": json!({"a": [{"type": "base64", "data": "iVBORw0KGgo="}]}).to_string()}),
        json!({"messages": [{"content": [{"type": "tool_use", "input": {"img": {"source": {"type": "base64", "data": "iVBORw0KGgo="}}}}]}]}),
        json!({"messages": [{"content": [{"type": "input_audio", "input_audio": {}}]}]}),
        json!({"messages": [{"content": [{"type": "mystery"}]}]}),
        json!({"messages": [{"content": [{"type": "tool_result", "content": [{"type": "image"}]}]}]}),
        json!({"input": [[1, 2], [3]]}),
    ];
    for body in opaque {
        assert!(Document::read(body.clone()).opaque, "{body}");
    }
}

#[tokio::test]
async fn tool_arguments_go_out_encoded_and_come_back_encoded() {
    let rig = Rig::new(EgressMode::Redact, &["ext"]).await;
    let mut body = chat(NAME);
    let arguments = json!({"to": NAME, "n": 1}).to_string();
    body["messages"].as_array_mut().unwrap().push(json!({
        "role": "assistant",
        "tool_calls": [{"id": "c", "type": "function", "function": {"name": "f", "arguments": arguments}}],
    }));
    rig.send(CHAT, &OUT, &body)
        .await
        .assert_privacy("redacted", None, "1");
    let sent = Rig::received(&rig.ext).await;
    assert_clean(&sent);
    let sent: Value = serde_json::from_str(&sent[0]).unwrap();
    let arguments = sent["messages"][1]["tool_calls"][0]["function"]["arguments"].as_str();
    assert_eq!(arguments, Some(r#"{"n":1,"to":"[PERSON_1]"}"#));
}

// ---- 流式回填 ----

/// `[PERSON_1]` 的原值带引号，看得出工具参数有没有按 JSON 转义。
const QUOTED: &str = "甲\"乙";

fn table() -> Arc<RestoreTable> {
    let segments = [Segment {
        text: QUOTED,
        replaceable: true,
    }];
    let ctx = InspectCtx {
        declared: PrivacyClass::Any,
        remote_allowed: true,
        redact_consent: true,
        max_input_utf16: 1000,
    };
    let hit = SemanticHit {
        segment: 0,
        start: 0,
        length: QUOTED.encode_utf16().count(),
        kind: SemanticKind::Person,
    };
    let scan = inspect_segments(&segments, &ctx);
    redact_segments(&segments, &scan, &[hit], &ctx)
        .unwrap()
        .table
}

async fn restore_chunks(wire: Wire, chunks: Vec<Vec<u8>>) -> (String, bool) {
    let failed = Arc::new(AtomicBool::new(false));
    let chunks = chunks
        .into_iter()
        .map(|chunk| Ok::<_, std::io::Error>(Bytes::from(chunk)));
    let upstream = Body::from_stream(futures_util::stream::iter(chunks));
    let body = restore::streamed(table(), wire, upstream, failed.clone());
    let out = body.collect().await.unwrap().to_bytes();
    (
        String::from_utf8(out.to_vec()).unwrap(),
        failed.load(Ordering::Acquire),
    )
}

/// 整段、每个字节处切一刀、逐字节，结果都一样。
async fn restore_every_split(wire: Wire, stream: &str) -> (String, bool) {
    let bytes = stream.as_bytes();
    let whole = restore_chunks(wire, vec![bytes.to_vec()]).await;
    for at in 1..bytes.len() {
        let halves = vec![bytes[..at].to_vec(), bytes[at..].to_vec()];
        assert_eq!(restore_chunks(wire, halves).await, whole, "split at {at}");
    }
    let single = bytes.iter().map(|byte| vec![*byte]).collect();
    assert_eq!(restore_chunks(wire, single).await, whole);
    whole
}

fn events_of(stream: &str) -> Vec<Value> {
    stream
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap_or(Value::from(data)))
        .collect()
}

#[tokio::test]
async fn openai_streams_restore_the_same_at_every_split() {
    let chunk = |index: u64, delta: Value| json!({"id": "x", "choices": [{"index": index, "delta": delta}]});
    let tool = |index: u64, arguments: &str| json!({"tool_calls": [{"index": index, "function": {"arguments": arguments}}]});
    let stream = [
        ": ping\r\n\r\n".to_string(),
        sse(&chunk(0, json!({"role": "assistant", "content": "见 [PER"}))),
        sse(&chunk(1, json!({"content": "[PERSON_1]"}))),
        sse(&chunk(0, tool(0, "{\"a\":\"[PERS"))),
        sse(&chunk(0, tool(1, "{\"b\":\"[PERSON"))),
        format!("data: {}\r\n\r\n", chunk(0, json!({"content": "SON_1] 完 ["}))),
        sse(&chunk(0, tool(0, "ON_1]\"}"))),
        sse(&chunk(0, tool(1, "_1]\"}"))),
        sse(&json!({"id": "x", "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]})),
        sse(&chunk(1, json!({"content": "尾 ["}))),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    let (out, failed) = restore_every_split(Wire::OpenAi, &stream).await;
    assert!(!failed);
    let events = events_of(&out);
    let mut contents: BTreeMap<u64, String> = BTreeMap::new();
    let mut arguments: BTreeMap<u64, String> = BTreeMap::new();
    let mut finished = BTreeSet::new();
    for event in &events {
        for choice in event["choices"].as_array().into_iter().flatten() {
            let index = choice["index"].as_u64().unwrap();
            assert!(!finished.contains(&index), "a delta after finish_reason");
            let delta = &choice["delta"];
            contents
                .entry(index)
                .or_default()
                .push_str(delta["content"].as_str().unwrap_or_default());
            for call in delta["tool_calls"].as_array().into_iter().flatten() {
                arguments
                    .entry(call["index"].as_u64().unwrap())
                    .or_default()
                    .push_str(call["function"]["arguments"].as_str().unwrap_or_default());
            }
            if choice["finish_reason"].is_string() {
                finished.insert(index);
            }
        }
    }
    assert_eq!(contents[&0], format!("见 {QUOTED} 完 ["));
    assert_eq!(contents[&1], format!("{QUOTED}尾 ["));
    for (index, key) in [(0, "a"), (1, "b")] {
        let parsed: Value = serde_json::from_str(&arguments[&index]).unwrap();
        assert_eq!(parsed, json!({key: QUOTED}));
    }
    assert_eq!(events.last().unwrap(), "[DONE]");
    assert!(out.starts_with(": ping\r\n\r\n"));
}

#[tokio::test]
async fn anthropic_streams_restore_the_same_at_every_split() {
    let event = |name: &str, data: Value| format!("event: {name}\ndata: {data}\n\n");
    let delta = |index: u64, delta: Value| {
        event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": delta}),
        )
    };
    let stop = |index: u64| {
        event(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": index}),
        )
    };
    let stream = [
        event("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
        delta(0, json!({"type": "text_delta", "text": "见 [PERSON"})),
        delta(0, json!({"type": "text_delta", "text": "_1] ["})),
        stop(0),
        delta(1, json!({"type": "input_json_delta", "partial_json": "{\"a\":\"[PERSON_1"})),
        delta(1, json!({"type": "input_json_delta", "partial_json": "]\"}"})),
        stop(1),
        event("message_stop", json!({"type": "message_stop"})),
    ]
    .concat();
    let (out, failed) = restore_every_split(Wire::Anthropic, &stream).await;
    assert!(!failed);
    let (text, arguments) = collect_stream(&out);
    assert_eq!(text, format!("见 {QUOTED} ["));
    assert_eq!(
        serde_json::from_str::<Value>(&arguments).unwrap(),
        json!({"a": QUOTED})
    );
    // 扣住的 `[` 在 content_block_stop 之前补发。
    let events = events_of(&out);
    let stop_at = events
        .iter()
        .position(|e| e["type"] == "content_block_stop")
        .unwrap();
    assert_eq!(
        events[stop_at - 1]["delta"],
        json!({"type": "text_delta", "text": "["})
    );
    assert_eq!(events.last().unwrap()["type"], "message_stop");
}

#[tokio::test]
async fn a_mangled_stream_ends_with_an_error_event_at_every_split() {
    let stream = [
        sse(&json!({"choices": [{"index": 0, "delta": {"content": "PERSON_1 "}}]})),
        sse(&json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    let (out, failed) = restore_every_split(Wire::OpenAi, &stream).await;
    assert!(failed);
    assert!(!out.contains("[DONE]"));
    assert_eq!(
        events_of(&out).last().unwrap()["error"]["type"],
        "restore_failed"
    );
}
