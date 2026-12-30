//! D1 PR-B：`PUT /admin/api/v1/roles/{role}`（改日常/深度模型）与 `GET /admin/api/v1/roles` 的 `bound_model`。
//!
//! 全部进程内：生命周期卡用 `MockAdapter`，不启动任何真实模型进程，不读真实的 `~/.omlx`（已安装模型由测试注入）。
//! 托管 oMLX 卡写在临时组件目录里，切换成功后核对那张卡被写回。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use idoris_backend::mock::LoadOutcome;
use idoris_backend::{MockAdapter, ModelInfo, RuntimeAdapter};
use idoris_router::admin::{AdminSessionToken, build_admin_app};
use idoris_router::roles::RoleBindings;
use idoris_router::runtime::RuntimeRegistry;
use idoris_router::{AppState, build_app};
use serde_json::{Value, json};
use tower::ServiceExt;

const CARD: &str = r#"provider:
  id: omlx
  family: local
  tier: local
  capabilities: [chat, embedding]
  privacy_class: local_only
  cost: { input_per_m: 0, output_per_m: 0 }
  locality: loopback
form: http_service
endpoint: "http://127.0.0.1:8000"
version_pin: "omlx@0.6.4"
privacy_class: local_only
allowed_egress: [loopback]
fallback_policy: fail_closed
fail_closed: true
load_policy: { mode: on_demand, keepalive: { idle_ttl_s: 300 }, admission: requires_eviction }
extensions:
  _degradation: "Removing these bindings disables role aliases on this backend."
  idoris_managed: { engine: omlx, mode: auto }
  idoris_role_models: { daily: "qwen-daily", deep: "qwen-deep", fast: "qwen-fast" }
"#;

struct Rig {
    admin: Router,
    data: Router,
    adapter: Arc<MockAdapter>,
    secret: String,
    dir: PathBuf,
    _tmp: tempfile::TempDir,
}

fn rig_with_installed(installed: &[&str]) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("components");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("omlx.yaml"), CARD).unwrap();
    let cards = idoris_router::components::load_components(&dir, false).unwrap();
    let adapter = Arc::new(MockAdapter::new(
        [
            ("qwen-daily", 2.0),
            ("qwen-deep", 4.0),
            ("qwen-fast", 1.0),
            ("qwen-new", 1.5),
        ]
        .into_iter()
        .map(|(id, memory_gb)| ModelInfo {
            id: id.to_string(),
            memory_gb,
        })
        .collect(),
    ));
    let factory_adapter = adapter.clone();
    let runtimes = RuntimeRegistry::spawn_with_factory_and_budget(&cards, None, move |_| {
        Ok(factory_adapter.clone() as Arc<dyn RuntimeAdapter>)
    })
    .unwrap();
    let installed: Vec<String> = installed.iter().map(|id| (*id).to_string()).collect();
    let role_bindings = RoleBindings::with_installed_models(&cards, Some(dir.clone()), move || {
        Some(installed.clone())
    });
    let state = AppState {
        cards,
        runtimes,
        role_bindings,
        ..AppState::default()
    };
    let token = AdminSessionToken::mint();
    let secret = token.expose_secret().to_string();
    Rig {
        // 数据面与 Admin 各持一份 `AppState` 的克隆，和门控之后的生产装配一样：绑定靠 `RoleBindings` 内部的 `Arc` 共享。
        data: build_app(state.clone()),
        admin: build_admin_app(state, token),
        adapter,
        secret,
        dir,
        _tmp: tmp,
    }
}

fn rig() -> Rig {
    rig_with_installed(&["qwen-daily", "qwen-deep", "qwen-fast", "qwen-new"])
}

struct Reply {
    status: StatusCode,
    body: Value,
    raw: String,
}

impl Reply {
    fn reason(&self) -> &str {
        self.body["error"]["reason_code"]
            .as_str()
            .unwrap_or("<none>")
    }

    fn error_type(&self) -> &str {
        self.body["error"]["type"].as_str().unwrap_or("<none>")
    }
}

async fn send(app: &Router, method: &str, uri: &str, body: String, bearer: Option<&str>) -> Reply {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(secret) = bearer {
        request = request.header("authorization", format!("Bearer {secret}"));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let raw = String::from_utf8_lossy(&bytes).into_owned();
    Reply {
        status,
        body: serde_json::from_str(&raw).unwrap_or(Value::Null),
        raw,
    }
}

impl Rig {
    async fn put_raw(&self, role: &str, body: String) -> Reply {
        send(
            &self.admin,
            "PUT",
            &format!("/admin/api/v1/roles/{role}"),
            body,
            Some(&self.secret),
        )
        .await
    }

    async fn put(&self, role: &str, model: &str) -> Reply {
        self.put_raw(role, json!({ "model": model }).to_string())
            .await
    }

    async fn roles(&self) -> Value {
        let reply = send(
            &self.admin,
            "GET",
            "/admin/api/v1/roles",
            String::new(),
            Some(&self.secret),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.raw);
        assert!(
            idoris_contracts::parse::<idoris_contracts::admin_v0::AdminRolesResponse>(&reply.body)
                .is_ok(),
            "{}",
            reply.raw
        );
        reply.body
    }

    async fn bound(&self, role: &str) -> Value {
        self.roles()
            .await
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["role"] == role)
            .unwrap()["bound_model"]
            .clone()
    }

    fn card_on_disk(&self) -> serde_yaml::Value {
        read_card(&self.dir)
    }

    async fn chat(&self, model: &str) -> Reply {
        let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
        send(
            &self.data,
            "POST",
            "/v1/chat/completions",
            body.to_string(),
            None,
        )
        .await
    }
}

fn read_card(dir: &Path) -> serde_yaml::Value {
    serde_yaml::from_str(&std::fs::read_to_string(dir.join("omlx.yaml")).unwrap()).unwrap()
}

fn disk_binding(card: &serde_yaml::Value, role: &str) -> Option<String> {
    card["extensions"]["idoris_role_models"][role]
        .as_str()
        .map(str::to_string)
}

#[tokio::test]
async fn a_switch_loads_first_then_moves_the_shared_binding_and_writes_the_card_back() {
    let rig = rig();
    let reply = rig.put("daily", "qwen-new").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.raw);
    assert_eq!(reply.body["role"], "daily");
    assert_eq!(reply.body["model"], "qwen-new");
    assert_eq!(reply.body["previous"], "qwen-daily");
    assert_eq!(reply.body["already_loaded"], false);
    assert!(reply.body["load_ms"].is_u64(), "{}", reply.raw);
    let mut keys: Vec<_> = reply.body.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        ["already_loaded", "load_ms", "model", "previous", "role"]
    );
    assert_eq!(rig.adapter.load_call_count("qwen-new"), 1, "先加载新模型");

    // Admin 看到新绑定；别的角色不动。
    assert_eq!(rig.bound("daily").await, "qwen-new");
    assert_eq!(rig.bound("deep").await, "qwen-deep");
    assert_eq!(rig.bound("fast").await, "qwen-fast");

    // 卡被写回：daily 换了，deep、fast 和托管声明原样。
    let card = rig.card_on_disk();
    assert_eq!(disk_binding(&card, "daily").as_deref(), Some("qwen-new"));
    assert_eq!(disk_binding(&card, "deep").as_deref(), Some("qwen-deep"));
    assert_eq!(disk_binding(&card, "fast").as_deref(), Some("qwen-fast"));
    assert_eq!(card["extensions"]["idoris_managed"]["engine"], "omlx");
    // 写回的卡仍能被服务加载。
    idoris_router::components::load_components(&rig.dir, false).unwrap();

    // 数据面（另一份 `AppState` 克隆）的 `idoris/daily` 解析到新模型。
    let chat = rig.chat("idoris/daily").await;
    assert_eq!(chat.status, StatusCode::OK, "{}", chat.raw);
    assert_eq!(chat.body["model"], "qwen-new", "{}", chat.raw);
    assert_eq!(rig.adapter.load_call_count("qwen-daily"), 0);

    // 再切一次：previous 是上一次的新值；模型已加载。
    let again = rig.put("daily", "qwen-deep").await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.raw);
    assert_eq!(again.body["previous"], "qwen-new");
}

#[tokio::test]
async fn a_switch_to_an_already_loaded_model_reports_already_loaded() {
    let rig = rig();
    rig.adapter.preload("qwen-new");
    // 先让 Supervisor 接手这个已在引擎里的模型（预热同款）。
    let first = rig.put("deep", "qwen-new").await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.raw);
    let second = rig.put("daily", "qwen-new").await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.raw);
    assert_eq!(second.body["already_loaded"], true, "{}", second.raw);
}

#[tokio::test]
async fn a_failed_load_leaves_the_binding_and_the_card_as_they_were() {
    let rig = rig();
    rig.adapter
        .set_load_script("qwen-new", vec![LoadOutcome::Fail]);
    let before = std::fs::read_to_string(rig.dir.join("omlx.yaml")).unwrap();
    let reply = rig.put("daily", "qwen-new").await;
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.raw
    );
    assert_eq!(
        reply.error_type(),
        "local_only_unavailable",
        "{}",
        reply.raw
    );
    assert_eq!(rig.bound("daily").await, "qwen-daily");
    assert_eq!(
        std::fs::read_to_string(rig.dir.join("omlx.yaml")).unwrap(),
        before
    );
    let chat = rig.chat("idoris/daily").await;
    assert_eq!(chat.status, StatusCode::OK, "{}", chat.raw);
    assert_eq!(chat.body["model"], "qwen-daily");
}

#[tokio::test]
async fn a_model_that_is_not_installed_is_400_and_nothing_is_loaded() {
    let rig = rig_with_installed(&["qwen-daily", "qwen-deep"]);
    let reply = rig.put("daily", "qwen-new").await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.raw);
    assert_eq!(reply.reason(), "model_not_installed");
    assert_eq!(rig.adapter.load_call_count("qwen-new"), 0);
    assert_eq!(rig.bound("daily").await, "qwen-daily");
}

#[tokio::test]
async fn a_second_switch_while_one_is_loading_is_409_and_not_queued() {
    let rig = rig();
    rig.adapter
        .set_load_delay("qwen-new", Duration::from_millis(800));
    let admin = rig.admin.clone();
    let secret = rig.secret.clone();
    let first = tokio::spawn(async move {
        send(
            &admin,
            "PUT",
            "/admin/api/v1/roles/daily",
            json!({"model": "qwen-new"}).to_string(),
            Some(&secret),
        )
        .await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while rig.adapter.load_call_count("qwen-new") == 0 {
        assert!(
            Instant::now() < deadline,
            "first switch never started loading"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let second = rig.put("deep", "qwen-fast").await;
    assert_eq!(second.status, StatusCode::CONFLICT, "{}", second.raw);
    assert_eq!(second.reason(), "role_switch_in_progress");
    assert_eq!(
        rig.adapter.load_call_count("qwen-fast"),
        0,
        "不排队、不加载"
    );
    let first = first.await.unwrap();
    assert_eq!(first.status, StatusCode::OK, "{}", first.raw);
    assert_eq!(rig.bound("daily").await, "qwen-new");
    assert_eq!(rig.bound("deep").await, "qwen-deep");
    // 锁已释放：下一次切换照常。
    let third = rig.put("deep", "qwen-fast").await;
    assert_eq!(third.status, StatusCode::OK, "{}", third.raw);
}

#[cfg(unix)]
#[tokio::test]
async fn a_card_that_cannot_be_written_rolls_the_binding_back() {
    use std::os::unix::fs::PermissionsExt;
    let rig = rig();
    let before = std::fs::read_to_string(rig.dir.join("omlx.yaml")).unwrap();
    std::fs::set_permissions(&rig.dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let reply = rig.put("daily", "qwen-new").await;
    std::fs::set_permissions(&rig.dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        reply.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        reply.raw
    );
    assert_eq!(reply.reason(), "role_persist_failed");
    assert_eq!(rig.adapter.load_call_count("qwen-new"), 1, "加载在写盘之前");
    assert_eq!(rig.bound("daily").await, "qwen-daily", "内存绑定改回原值");
    assert_eq!(
        std::fs::read_to_string(rig.dir.join("omlx.yaml")).unwrap(),
        before
    );
    let chat = rig.chat("idoris/daily").await;
    assert_eq!(chat.body["model"], "qwen-daily", "{}", chat.raw);
}

#[tokio::test]
async fn only_daily_and_deep_can_be_switched() {
    let rig = rig();
    for role in ["fast", "embed", "auto", "nope"] {
        let reply = rig.put(role, "qwen-new").await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{role}: {}", reply.raw);
    }
    assert_eq!(rig.adapter.load_call_count("qwen-new"), 0);
}

#[tokio::test]
async fn a_body_other_than_a_single_model_field_is_400_unsupported_field() {
    let rig = rig();
    for body in [
        json!({"model": "qwen-new", "extra": 1}).to_string(),
        json!({}).to_string(),
        json!({"model": ""}).to_string(),
        json!({"model": 7}).to_string(),
        json!({"model": "idoris/deep"}).to_string(),
        json!({"model": " qwen-new"}).to_string(),
        "not json".to_string(),
        json!(["qwen-new"]).to_string(),
    ] {
        let reply = rig.put_raw("daily", body.clone()).await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            reply.raw
        );
        assert_eq!(reply.error_type(), "unsupported_field", "{body}");
    }
    assert_eq!(rig.adapter.load_call_count("qwen-new"), 0);
    assert_eq!(rig.bound("daily").await, "qwen-daily");
}

#[tokio::test]
async fn get_roles_reports_each_roles_bound_model() {
    let rig = rig();
    let roles = rig.roles().await;
    let bound: Vec<(String, Value)> = roles
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["role"].as_str().unwrap().to_string(),
                entry["bound_model"].clone(),
            )
        })
        .collect();
    let expect = |role: &str| {
        bound
            .iter()
            .find(|(name, _)| name == role)
            .map(|(_, model)| model.clone())
            .unwrap()
    };
    assert_eq!(expect("daily"), "qwen-daily");
    assert_eq!(expect("deep"), "qwen-deep");
    assert_eq!(expect("fast"), "qwen-fast");
    assert_eq!(expect("embed"), Value::Null);
    assert_eq!(expect("auto"), Value::Null);
    // 现有字段不变。
    let daily = roles
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["role"] == "daily")
        .unwrap();
    assert_eq!(daily["aliases"], json!(["idoris/daily"]));
    assert_eq!(daily["catalog_role"], true);
}

#[tokio::test]
async fn without_an_admin_token_the_write_is_401() {
    let rig = rig();
    let reply = send(
        &rig.admin,
        "PUT",
        "/admin/api/v1/roles/daily",
        json!({"model": "qwen-new"}).to_string(),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(rig.adapter.load_call_count("qwen-new"), 0);
}
