#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../src/supervisor_stream.rs"]
mod supervisor_stream;

#[path = "support/state_isolation.rs"]
mod state_isolation;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use idoris_contracts::ComponentCard;
use idoris_router::dispatch::BoundSupervisor;
use idoris_router::{AppState, build_app};
use serde_json::{Map, Value, json};
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn card(endpoint: &str) -> ComponentCard {
    let mut card: ComponentCard =
        serde_yaml::from_str(include_str!("../../../config/components/omlx.yaml")).unwrap();
    card.endpoint = endpoint.to_string();
    card.extensions = Some(
        serde_json::from_value(serde_json::json!({
            "_degradation": "Removing these bindings disables aliases.",
            "idoris_role_models": {"daily": "omlx", "fast": "omlx"}
        }))
        .unwrap(),
    );
    card
}

fn request(body: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .header("X-iDoris-Privacy", "local_only")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

#[test]
fn supervisor_stream_validator_accepts_booleans_and_refuses_tools_when_streaming() {
    for body in [
        json!({}),
        json!({"stream": false}),
        json!({"stream": true}),
        json!({"stream": false, "tools": [], "tool_choice": "auto", "parallel_tool_calls": true}),
    ] {
        let object = body.as_object().unwrap();
        assert_eq!(supervisor_stream::validate(object), Ok(()), "{body}");
    }
    for body in [
        json!({"stream": null}),
        json!({"stream": "false"}),
        json!({"stream": 1}),
        json!({"stream": []}),
    ] {
        let object = body.as_object().unwrap();
        let message = supervisor_stream::validate(object).unwrap_err();
        assert!(message.contains("stream must be a boolean"), "{body}");
    }
    for field in ["tools", "tool_choice", "parallel_tool_calls"] {
        let mut body = Map::new();
        body.insert("stream".into(), json!(true));
        body.insert(field.into(), json!([]));
        let message = supervisor_stream::validate(&body).unwrap_err();
        assert!(message.contains("tools"), "{field}");
    }
}

/// The lifecycle endpoints an on_demand oMLX needs before a chat: status, load and the model listing.
async fn mount_lifecycle(upstream: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "loaded_models": [],
            "model_memory_used": 0,
            "model_memory_max": 16,
            "pressure": "ok"
        })))
        .mount(upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/models/omlx/load"))
        .respond_with(ResponseTemplate::new(200))
        .mount(upstream)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [{
                "id": "omlx",
                "loaded": true,
                "pinned": false,
                "estimated_size": 1024_u64 * 1024 * 1024
            }]
        })))
        .mount(upstream)
        .await;
}

fn supervised_app(upstream: &MockServer) -> axum::Router {
    let supervisor = BoundSupervisor::spawn_omlx_in_state_dir(
        &card(&upstream.uri()),
        &state_isolation::fresh_state_dir(),
    )
    .unwrap();
    build_app(AppState {
        cards: vec![card(&upstream.uri())],
        runtimes: Some(supervisor).into(),
        ..AppState::default()
    })
}

const SSE: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"reasoning\":\"think\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
    "data: [DONE]\n\n",
);

async fn chat_path_requests(upstream: &MockServer) -> Vec<wiremock::Request> {
    upstream
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| request.url.path() == "/v1/chat/completions")
        .collect()
}

#[tokio::test]
async fn stream_true_forwards_the_upstream_sse_unchanged() {
    let upstream = MockServer::start().await;
    mount_lifecycle(&upstream).await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(SSE, "text/event-stream"))
        .mount(&upstream)
        .await;

    let response = supervised_app(&upstream)
        .oneshot(request(
            r#"{"model":"idoris/daily","stream":true,"stream_options":{"include_usage":true},"disable_thinking":true,"chat_template_kwargs":{"enable_thinking":false},"messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(headers.get("content-type").unwrap(), "text/event-stream");
    assert_eq!(headers.get("X-iDoris-Served-Locality").unwrap(), "loopback");
    assert!(headers.get("X-iDoris-Record-Id").is_some());
    assert!(headers.get("X-iDoris-Cost-Minor").is_none());
    assert_eq!(bytes.as_ref(), SSE.as_bytes());

    let chats = chat_path_requests(&upstream).await;
    assert_eq!(chats.len(), 1);
    let forwarded: Value = chats[0].body_json().unwrap();
    assert_eq!(forwarded["stream"], true);
    assert_eq!(forwarded["stream_options"], json!({"include_usage": true}));
    assert_eq!(forwarded["disable_thinking"], true);
    assert_eq!(
        forwarded["chat_template_kwargs"],
        json!({"enable_thinking": false})
    );
}

#[tokio::test]
async fn an_upstream_stream_without_done_ends_with_one_abort_frame() {
    let upstream = MockServer::start().await;
    mount_lifecycle(&upstream).await;
    let partial = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(partial, "text/event-stream"))
        .mount(&upstream)
        .await;

    let response = supervised_app(&upstream)
        .oneshot(request(
            r#"{"model":"idoris/daily","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let rest = text
        .strip_prefix(partial)
        .expect("upstream bytes come first, unchanged");
    assert!(!rest.contains("[DONE]"), "{text}");
    assert_eq!(rest.matches("upstream_stream_aborted").count(), 1, "{text}");
    let frame: Value = serde_json::from_str(rest.trim().strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(frame["error"]["type"], "upstream_stream_aborted");
}

#[tokio::test]
async fn an_upstream_error_before_headers_is_a_json_error_not_a_stream() {
    let upstream = MockServer::start().await;
    mount_lifecycle(&upstream).await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(500).set_body_string("engine exploded"))
        .mount(&upstream)
        .await;

    let response = supervised_app(&upstream)
        .oneshot(request(
            r#"{"model":"idoris/daily","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    assert!(!String::from_utf8_lossy(&bytes).contains("engine exploded"));
}

#[tokio::test]
async fn refused_stream_requests_never_reach_the_engine() {
    let bodies = [
        r#"{"model":"idoris/daily","stream":true,"tools":[{"type":"function","function":{"name":"f"}}],"messages":[{"role":"user","content":"hi"}]}"#,
        r#"{"model":"idoris/daily","stream":true,"tool_choice":"auto","messages":[{"role":"user","content":"hi"}]}"#,
        r#"{"model":"idoris/daily","stream":true,"parallel_tool_calls":false,"messages":[{"role":"user","content":"hi"}]}"#,
        r#"{"model":"idoris/daily","stream":false,"stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"}]}"#,
        r#"{"model":"idoris/daily","stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"}]}"#,
        r#"{"model":"idoris/daily","stream":true,"stream_options":{"include_usage":"yes"},"messages":[{"role":"user","content":"hi"}]}"#,
        r#"{"model":"idoris/daily","stream":true,"stream_options":{"include_usage":true,"extra":1},"messages":[{"role":"user","content":"hi"}]}"#,
        r#"{"model":"idoris/daily","stream":true,"stream_options":true,"messages":[{"role":"user","content":"hi"}]}"#,
    ];
    for body in bodies {
        let upstream = MockServer::start().await;
        let response = supervised_app(&upstream)
            .oneshot(request(body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        let error: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            matches!(
                error["error"]["reason_code"].as_str(),
                Some("unsupported_stream" | "unsupported_parameter")
            ),
            "{body}: {error}"
        );
        assert!(
            chat_path_requests(&upstream).await.is_empty(),
            "{body}: no chat may reach the engine"
        );
        assert!(
            upstream
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|request| !request.url.path().ends_with("/load")),
            "{body}: no load may happen"
        );
    }
}

#[tokio::test]
async fn stream_false_uses_buffered_omlx_completion() {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "loaded_models": [],
            "model_memory_used": 0,
            "model_memory_max": 16,
            "pressure": "ok"
        })))
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/models/omlx/load"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&upstream)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [{
                "id": "omlx",
                "loaded": true,
                "pinned": false,
                "estimated_size": 1024_u64 * 1024 * 1024
            }]
        })))
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "omlx",
            "choices": [{"message": {"content": "buffered answer"}}]
        })))
        .mount(&upstream)
        .await;
    let supervisor = BoundSupervisor::spawn_omlx_in_state_dir(
        &card(&upstream.uri()),
        &state_isolation::fresh_state_dir(),
    )
    .unwrap();
    let app = build_app(AppState {
        cards: vec![card(&upstream.uri())],
        runtimes: Some(supervisor).into(),
        ..AppState::default()
    });

    let response = app
        .oneshot(request(
            r#"{"model":"idoris/daily","stream":false,"messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "buffered answer");
    let requests = upstream.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .any(|request| request.url.path() == "/v1/chat/completions")
    );
}

#[tokio::test]
async fn malformed_stream_values_are_400_without_supervisor_work() {
    for stream in [Value::Null, json!("true"), json!(1), json!([])] {
        let upstream = MockServer::start().await;
        let mut body = Map::new();
        body.insert("model".to_string(), json!("idoris/daily"));
        body.insert("stream".to_string(), stream);
        body.insert("messages".to_string(), json!([]));
        let app = build_app(AppState {
            cards: vec![card(&upstream.uri())],
            // If validation runs after dispatch, the request fails later with
            // 503; the 400 proves malformed stream values stop at admission.
            ..AppState::default()
        });
        let response = app
            .oneshot(request(&Value::Object(body).to_string()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(upstream.received_requests().await.unwrap().is_empty());
    }
}
