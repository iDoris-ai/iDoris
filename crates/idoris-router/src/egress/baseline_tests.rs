//! 没写过策略时逐项不变：下面每个请求的响应头、响应体、事件和上游收到的字节，都和
//! `testdata/unconfigured_baseline.json` 一致。那份文件是在接入 `egress` 之前的代码上生成的
//! （`IDORIS_BLESS_BASELINE=1`），不要在接入之后重新生成。

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request};
use http_body_util::BodyExt;
use idoris_contracts::common::{Capability, PrivacyClass};
use idoris_tenancy::event_log::EventLogStore;
use idoris_tenancy::privacy::PrivacyStore;
use rusqlite::Connection;
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::matchers::{body_partial_json, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::budget::PERSONAL_TENANT_ID;
use crate::{AppState, HEADER_RECORD_ID, build_app};

const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/egress/testdata/unconfigured_baseline.json"
);
const ID: &str = "11010519491231002X";
const ANY: (&str, &str) = ("x-idoris-privacy", "any");
const COMPLEX: (&str, &str) = ("x-idoris-complexity", "complex");

struct Case {
    name: &'static str,
    path: &'static str,
    headers: Vec<(&'static str, &'static str)>,
    kill: bool,
    body: Value,
}

fn cases() -> Vec<Case> {
    let chat = |content: Value| json!({"model": "idoris/daily", "messages": [{"role": "user", "content": content}]});
    let case = |name, path, headers: &[(&'static str, &'static str)], kill, body| Case {
        name,
        path,
        headers: headers.to_vec(),
        kill,
        body,
    };
    const CHAT: &str = "/v1/chat/completions";
    let mut tool = chat(json!("hi"));
    tool["tools"] = json!([{"type": "function", "function": {"name": "f", "parameters": {
        "type": "object", "properties": {"file": {"type": "string"}}}}}]);
    let mut stream = chat(json!("hi"));
    stream["stream"] = json!(true);
    let mut named = chat(json!("hi"));
    named["model"] = json!("ext");
    vec![
        case("clean", CHAT, &[ANY], false, chat(json!("hi"))),
        case("undeclared", CHAT, &[], false, chat(json!("hi"))),
        case(
            "local_only",
            CHAT,
            &[("x-idoris-privacy", "local_only"), COMPLEX],
            false,
            chat(json!("hi")),
        ),
        case("complex", CHAT, &[ANY, COMPLEX], false, chat(json!("hi"))),
        case(
            "destinations_header_is_ignored",
            CHAT,
            &[ANY, COMPLEX, ("x-idoris-destinations", "nowhere")],
            false,
            chat(json!("hi")),
        ),
        case("named_external", CHAT, &[ANY], false, named),
        case("stream", CHAT, &[ANY], false, stream),
        case(
            "image",
            CHAT,
            &[ANY],
            false,
            chat(
                json!([{"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}]),
            ),
        ),
        case("file_tool_parameter", CHAT, &[ANY, COMPLEX], false, tool),
        case(
            "too_large",
            CHAT,
            &[ANY, COMPLEX],
            false,
            chat(json!("x".repeat(256 * 1024 + 1))),
        ),
        case(
            "large_clean",
            CHAT,
            &[ANY],
            false,
            chat(json!("x ".repeat(20 * 1024))),
        ),
        case(
            "mobile",
            CHAT,
            &[ANY, COMPLEX],
            false,
            chat(json!("电话 13812345678")),
        ),
        case(
            "resident_id",
            CHAT,
            &[ANY],
            false,
            chat(json!(format!("证件 {ID}"))),
        ),
        case(
            "kill_switch",
            CHAT,
            &[ANY, COMPLEX],
            true,
            chat(json!("hi")),
        ),
        case(
            "kill_switch_and_id",
            CHAT,
            &[ANY],
            true,
            chat(json!(format!("证件 {ID}"))),
        ),
        case(
            "messages",
            "/v1/messages",
            &[ANY],
            false,
            json!({"model": "m", "max_tokens": 9, "messages": [{"role": "user", "content": "hi"}]}),
        ),
        case(
            "messages_mobile",
            "/v1/messages",
            &[ANY],
            false,
            json!({"model": "m", "max_tokens": 9, "messages": [{"role": "user", "content": "13812345678"}]}),
        ),
        case(
            "messages_stream",
            "/v1/messages",
            &[ANY, COMPLEX],
            false,
            json!({"model": "m", "stream": true, "max_tokens": 9, "messages": [{"role": "user", "content": "hi"}]}),
        ),
        case(
            "embeddings",
            "/v1/embeddings",
            &[ANY],
            false,
            json!({"model": "m", "input": ["hi"]}),
        ),
        case(
            "embeddings_tokens",
            "/v1/embeddings",
            &[ANY],
            false,
            json!({"model": "m", "input": [1, 2]}),
        ),
        case(
            "rerank",
            "/v1/rerank",
            &[ANY],
            false,
            json!({"model": "m", "query": "q", "documents": ["a", "b"]}),
        ),
        case(
            "rerank_mobile",
            "/v1/rerank",
            &[ANY],
            false,
            json!({"model": "m", "query": "q", "documents": ["a", "13812345678"]}),
        ),
    ]
}

async fn upstream(marker: &str) -> MockServer {
    let server = MockServer::start().await;
    let sse = format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{marker} [PERSON_1]\"}}}}]}}\r\n\r\nevent: message_stop\ndata: {{}}\n\ndata: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("{{ \"z\": 1.10, \"marker\": \"{marker} [PERSON_1]\" }}"),
            "application/json",
        ))
        .mount(&server)
        .await;
    server
}

fn sha256(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn headers_of(headers: &HeaderMap) -> BTreeMap<String, String> {
    headers
        .iter()
        .filter(|(name, _)| !name.as_str().eq_ignore_ascii_case(HEADER_RECORD_ID))
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
        .collect()
}

async fn observe(case: &Case, store: Option<Arc<PrivacyStore>>) -> Value {
    let (ext_server, local_server) = tokio::join!(upstream("ext"), upstream("local"));
    let capabilities = vec![Capability::Chat, Capability::Embedding, Capability::Rerank];
    let mut ext = crate::tests::resident_component_card("ext", &ext_server.uri());
    ext.provider.capabilities = capabilities.clone();
    ext.provider.privacy_class = PrivacyClass::Any;
    ext.privacy_class = PrivacyClass::Any;
    let mut local = crate::tests::resident_component_card("local", &local_server.uri());
    local.provider.capabilities = capabilities;
    let event_log = Arc::new(EventLogStore::new(Connection::open_in_memory().unwrap()).unwrap());
    let state = AppState {
        cards: vec![local, ext],
        event_log: Some(event_log.clone()),
        privacy_store: store,
        ..AppState::default()
    };
    state
        .remote_kill_switch
        .store(case.kill, std::sync::atomic::Ordering::SeqCst);
    let mut request = Request::builder()
        .method("POST")
        .uri(case.path)
        .header("content-type", "application/json")
        .header("x-idoris-request-id", "baseline");
    for (name, value) in &case.headers {
        request = request.header(*name, *value);
    }
    let response = build_app(state)
        .oneshot(request.body(Body::from(case.body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let record_id = response.headers()[HEADER_RECORD_ID]
        .to_str()
        .unwrap()
        .to_string();
    let headers = headers_of(response.headers());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let events: Vec<_> = event_log
        .events_for_record(Some(PERSONAL_TENANT_ID), &record_id)
        .unwrap()
        .into_iter()
        .map(|entry| {
            let mut metadata = entry.event.metadata;
            metadata.remove("latency_ms");
            json!({"type": entry.event.event_type.as_str(), "metadata": metadata})
        })
        // 流式的收尾事件由后台任务写，不在这里断言。
        .filter(|event| event["type"] != "audit.finalized")
        .collect();
    let mut received = BTreeMap::new();
    for (name, server) in [("ext", &ext_server), ("local", &local_server)] {
        let requests: Vec<_> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| {
                let mut names: Vec<_> = request.headers.keys().map(ToString::to_string).collect();
                names.sort();
                json!({"headers": names, "sha256": sha256(&request.body)})
            })
            .collect();
        received.insert(name, requests);
    }
    json!({
        "status": status,
        "headers": headers,
        "body": String::from_utf8(body.to_vec()).unwrap(),
        "events": events,
        "received": received,
    })
}

#[tokio::test]
async fn an_unconfigured_tenant_behaves_exactly_as_before() {
    let bless = std::env::var_os("IDORIS_BLESS_BASELINE").is_some();
    let mut golden: BTreeMap<String, Value> = if bless {
        BTreeMap::new()
    } else {
        serde_json::from_str(&std::fs::read_to_string(GOLDEN).unwrap()).unwrap()
    };
    let cases = cases();
    if !bless {
        assert_eq!(golden.len(), cases.len());
    }
    for case in &cases {
        let store = Arc::new(PrivacyStore::open_in_memory().unwrap());
        let without_store = observe(case, None).await;
        let unwritten = observe(case, Some(store.clone())).await;
        assert_eq!(unwritten, without_store, "{}", case.name);
        assert!(
            store
                .list_audit(PERSONAL_TENANT_ID, 0, 10)
                .unwrap()
                .is_empty(),
            "{}",
            case.name
        );
        if bless {
            golden.insert(case.name.to_string(), unwritten);
        } else {
            assert_eq!(unwritten, golden[case.name], "{}", case.name);
        }
    }
    if bless {
        std::fs::write(
            GOLDEN,
            serde_json::to_string_pretty(&golden).unwrap() + "\n",
        )
        .unwrap();
    }
}
