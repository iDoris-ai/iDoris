//! 隐私策略与审计的管理接口（`docs/design/data-protection.md` §8 第 1 条、第 5 条）。
//!
//! 只挂在 Admin API 上，不进数据面，也不做 `/admin` 页面。没打开存储、读写失败、库里是坏行，一律
//! 503 `privacy_store_unavailable`，绝不能答成「没配置」。从没写过策略时 GET 才是 `configured: false`。

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use idoris_contracts::DeployMode;
use idoris_tenancy::privacy::{
    EgressMode, EgressPolicy, PrivacyAuditRecord, PrivacyStoreError, StoredPolicy,
};
use serde::Serialize;

use crate::budget::PERSONAL_TENANT_ID;
use crate::profile::{self, ProfileError};
use crate::{AppState, error_envelope};

const DEFAULT_AUDIT_LIMIT: u32 = 100;
const MAX_AUDIT_LIMIT: i64 = 1000;

/// `GET /admin/api/v1/privacy/policy`。
pub(crate) async fn get_policy(state: &AppState, headers: &HeaderMap) -> Response {
    let tenant = match tenant_id(state, headers) {
        Ok(tenant) => tenant,
        Err(error) => return error.into_response(),
    };
    let Some(store) = state.privacy_store.clone() else {
        return unavailable();
    };
    let read = tokio::task::spawn_blocking(move || store.get_policy(&tenant)).await;
    match read {
        Ok(Ok(stored)) => policy_response(stored),
        Ok(Err(_)) | Err(_) => unavailable(),
    }
}

/// `PUT /admin/api/v1/privacy/policy`。两个字段都必填，未知字段拒绝；成功体与 GET 相同。
pub(crate) async fn put_policy(state: &AppState, headers: &HeaderMap, body: &[u8]) -> Response {
    let tenant = match tenant_id(state, headers) {
        Ok(tenant) => tenant,
        Err(error) => return error.into_response(),
    };
    let policy = match parse_policy_body(body) {
        Ok(policy) => policy,
        Err(()) => return invalid_body(),
    };
    let Some(store) = state.privacy_store.clone() else {
        return unavailable();
    };
    let Some(now_ms) = now_ms() else {
        return unavailable();
    };
    let written =
        tokio::task::spawn_blocking(move || store.put_policy(&tenant, &policy, now_ms)).await;
    match written {
        Ok(Ok(stored)) => policy_response(Some(stored)),
        Ok(Err(PrivacyStoreError::InvalidField(_))) => invalid_body(),
        Ok(Err(_)) | Err(_) => unavailable(),
    }
}

/// `GET /admin/api/v1/privacy/audit?after=<id>&limit=<n>`。
pub(crate) async fn get_audit(
    state: &AppState,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Response {
    let tenant = match tenant_id(state, headers) {
        Ok(tenant) => tenant,
        Err(error) => return error.into_response(),
    };
    let (after, limit) = match parse_audit_query(query) {
        Ok(page) => page,
        Err(()) => return invalid_query(),
    };
    let Some(store) = state.privacy_store.clone() else {
        return unavailable();
    };
    let read = tokio::task::spawn_blocking(move || store.list_audit(&tenant, after, limit)).await;
    match read {
        Ok(Ok(records)) => audit_response(records),
        Ok(Err(_)) | Err(_) => unavailable(),
    }
}

/// 个人形态固定本机默认租户，带了 `X-iDoris-Tenant`（包括空值）就拒绝。
/// 租户形态走数据面同一个 [`profile::require_data_plane_tenant`]。
fn tenant_id(state: &AppState, headers: &HeaderMap) -> Result<String, ProfileError> {
    match state.deploy_mode {
        DeployMode::Personal => {
            if headers.contains_key("x-idoris-tenant") {
                return Err(ProfileError {
                    status: StatusCode::BAD_REQUEST,
                    error_type: "tenant_not_allowed",
                    message:
                        "personal mode does not accept X-iDoris-Tenant on privacy admin routes"
                            .to_string(),
                });
            }
            Ok(PERSONAL_TENANT_ID.to_string())
        }
        DeployMode::Tenant => profile::require_data_plane_tenant(headers),
    }
}

fn parse_policy_body(body: &[u8]) -> Result<EgressPolicy, ()> {
    let value: serde_json::Value = serde_json::from_slice(body).map_err(|_| ())?;
    let Some(object) = value.as_object() else {
        return Err(());
    };
    if object.len() != 2
        || !object.contains_key("egress_mode")
        || !object.contains_key("allowed_destinations")
    {
        return Err(());
    }
    let mode = object
        .get("egress_mode")
        .and_then(serde_json::Value::as_str)
        .ok_or(())?;
    let egress_mode = EgressMode::parse(mode).ok_or(())?;
    let destinations = object
        .get("allowed_destinations")
        .and_then(serde_json::Value::as_array)
        .ok_or(())?;
    let mut allowed_destinations = Vec::with_capacity(destinations.len());
    for destination in destinations {
        let Some(id) = destination.as_str() else {
            return Err(());
        };
        allowed_destinations.push(id.to_string());
    }
    Ok(EgressPolicy {
        egress_mode,
        allowed_destinations,
    })
}

/// `after` 缺省 0，负数或非数字拒绝。`limit` 缺省 100，小于 1 或非数字拒绝，大于 1000 按 1000。
fn parse_audit_query(query: Option<&str>) -> Result<(i64, u32), ()> {
    let mut after = None;
    let mut limit = None;
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "after" => {
                    if after.is_some() {
                        return Err(());
                    }
                    let parsed: i64 = value.parse().map_err(|_| ())?;
                    if parsed < 0 {
                        return Err(());
                    }
                    after = Some(parsed);
                }
                "limit" => {
                    if limit.is_some() {
                        return Err(());
                    }
                    let parsed: i64 = value.parse().map_err(|_| ())?;
                    if parsed <= 0 {
                        return Err(());
                    }
                    limit = Some(parsed.min(MAX_AUDIT_LIMIT));
                }
                _ => {}
            }
        }
    }
    let limit = u32::try_from(limit.unwrap_or(i64::from(DEFAULT_AUDIT_LIMIT))).map_err(|_| ())?;
    Ok((after.unwrap_or(0), limit))
}

fn now_ms() -> Option<i64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis();
    i64::try_from(millis).ok()
}

fn policy_response(stored: Option<StoredPolicy>) -> Response {
    let body = match stored {
        None => PolicyBody {
            configured: false,
            egress_mode: EgressMode::Block.as_str(),
            allowed_destinations: Vec::new(),
            updated_at: None,
        },
        Some(stored) => PolicyBody {
            configured: true,
            egress_mode: stored.policy.egress_mode.as_str(),
            allowed_destinations: stored.policy.allowed_destinations,
            updated_at: Some(stored.updated_at_ms),
        },
    };
    Json(body).into_response()
}

fn audit_response(records: Vec<PrivacyAuditRecord>) -> Response {
    let records = records
        .into_iter()
        .map(|record| AuditRecordBody {
            id: record.id,
            ts: record.ts_ms,
            request_id: record.request_id,
            destination: record.destination,
            kinds: record.kinds,
            outcome: record.outcome.as_str(),
            reason: record.reason,
        })
        .collect();
    Json(AuditBody { records }).into_response()
}

fn invalid_body() -> Response {
    error_envelope(
        StatusCode::BAD_REQUEST,
        "invalid_body",
        "privacy policy body must be an object with egress_mode (block or redact) and allowed_destinations",
    )
}

fn invalid_query() -> Response {
    error_envelope(
        StatusCode::BAD_REQUEST,
        "invalid_query",
        "after must be a non-negative integer and limit must be a positive integer",
    )
}

fn unavailable() -> Response {
    error_envelope(
        StatusCode::SERVICE_UNAVAILABLE,
        "privacy_store_unavailable",
        "privacy store is unavailable",
    )
}

#[derive(Serialize)]
struct PolicyBody {
    configured: bool,
    egress_mode: &'static str,
    allowed_destinations: Vec<String>,
    updated_at: Option<i64>,
}

#[derive(Serialize)]
struct AuditBody {
    records: Vec<AuditRecordBody>,
}

#[derive(Serialize)]
struct AuditRecordBody {
    id: i64,
    ts: i64,
    request_id: String,
    destination: Option<String>,
    kinds: BTreeMap<String, u64>,
    outcome: &'static str,
    reason: Option<String>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{HeaderValue, Method, Request, StatusCode, header::AUTHORIZATION};
    use http_body_util::BodyExt;
    use idoris_compute_contracts::form::DeploymentForm;
    use idoris_contracts::DeployMode;
    use idoris_tenancy::privacy::{
        EgressMode, EgressPolicy, NewPrivacyAudit, PrivacyOutcome, PrivacyStore,
    };
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::admin::{AdminSessionToken, build_admin_app};
    use crate::budget::PERSONAL_TENANT_ID;
    use crate::startup_form::StartupForm;
    use crate::storage::{bootstrap, bootstrap_with_form};
    use crate::{AppState, build_app};

    const POLICY: &str = "/admin/api/v1/privacy/policy";
    const AUDIT: &str = "/admin/api/v1/privacy/audit";

    fn state(mode: DeployMode, store: Option<Arc<PrivacyStore>>) -> AppState {
        AppState {
            deploy_mode: mode,
            privacy_store: store,
            ..AppState::default()
        }
    }

    fn admin(mode: DeployMode, store: Option<Arc<PrivacyStore>>) -> (axum::Router, String) {
        let token = AdminSessionToken::mint();
        let secret = token.expose_secret().to_string();
        let app = build_admin_app(state(mode, store), token);
        (app, secret)
    }

    fn file_store(path: &std::path::Path) -> Arc<PrivacyStore> {
        Arc::new(PrivacyStore::open(path).unwrap())
    }

    async fn call(
        app: &axum::Router,
        method: Method,
        uri: &str,
        secret: Option<&str>,
        tenant: Option<&str>,
        body: Option<&[u8]>,
    ) -> (StatusCode, String) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(secret) = secret {
            builder = builder.header(AUTHORIZATION, format!("Bearer {secret}"));
        }
        if let Some(tenant) = tenant {
            builder = builder.header("x-idoris-tenant", tenant);
        }
        let request = builder
            .body(Body::from(body.unwrap_or_default().to_vec()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn policy_json(mode: &str, destinations: &[&str]) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "egress_mode": mode,
            "allowed_destinations": destinations,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn missing_token_is_401() {
        let (app, _) = admin(
            DeployMode::Personal,
            Some(PrivacyStore::open_in_memory().unwrap().into()),
        );
        for (method, uri) in [
            (Method::GET, POLICY),
            (Method::PUT, POLICY),
            (Method::GET, AUDIT),
        ] {
            let label = format!("{method} {uri}");
            let (status, _) = call(&app, method, uri, None, None, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{label}");
        }
    }

    #[tokio::test]
    async fn first_get_is_unconfigured_then_empty_put_sticks_across_restart() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("state.sqlite3");
        let opened = bootstrap(&db, None, DeployMode::Personal).unwrap();
        let (app, secret) = admin(DeployMode::Personal, Some(opened.privacy_store.clone()));

        let (status, body) = call(&app, Method::GET, POLICY, Some(&secret), None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({
                "configured": false,
                "egress_mode": "block",
                "allowed_destinations": [],
                "updated_at": null,
            })
        );

        let written = policy_json("block", &[]);
        let (status, body) = call(
            &app,
            Method::PUT,
            POLICY,
            Some(&secret),
            None,
            Some(&written),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let first: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(first["configured"], true);
        assert_eq!(first["egress_mode"], "block");
        assert_eq!(first["allowed_destinations"], json!([]));
        let updated_at = first["updated_at"].as_i64().unwrap();

        tokio::time::sleep(Duration::from_millis(30)).await;
        let (status, body) = call(
            &app,
            Method::PUT,
            POLICY,
            Some(&secret),
            None,
            Some(&written),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let second: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(second, first);
        assert_eq!(second["updated_at"].as_i64().unwrap(), updated_at);

        drop(app);
        drop(opened);
        let reopened = bootstrap(&db, None, DeployMode::Personal).unwrap();
        let (app, secret) = admin(DeployMode::Personal, Some(reopened.privacy_store));
        let (status, body) = call(&app, Method::GET, POLICY, Some(&secret), None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), first);
    }

    #[tokio::test]
    async fn invalid_policy_bodies_are_400_and_do_not_echo_the_submission() {
        let (app, secret) = admin(
            DeployMode::Personal,
            Some(PrivacyStore::open_in_memory().unwrap().into()),
        );
        let cases = [
            (
                r#"{"egress_mode":"block","allowed_destinations":[],"SENTINEL_FIELD_ZZ":1}"#,
                "SENTINEL_FIELD_ZZ",
            ),
            (
                r#"{"allowed_destinations":["SENTINEL_MISSING_ZZ"]}"#,
                "SENTINEL_MISSING_ZZ",
            ),
            (
                r#"{"egress_mode":"SENTINEL_MODE_ZZ","allowed_destinations":[]}"#,
                "SENTINEL_MODE_ZZ",
            ),
            (
                r#"{"egress_mode":"block","allowed_destinations":["SENTINEL_DEST_ZZ,"]}"#,
                "SENTINEL_DEST_ZZ",
            ),
            ("SENTINEL_RAW_ZZ", "SENTINEL_RAW_ZZ"),
        ];
        for (body, sentinel) in cases {
            let (status, response) = call(
                &app,
                Method::PUT,
                POLICY,
                Some(&secret),
                None,
                Some(body.as_bytes()),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{sentinel}");
            let json: Value = serde_json::from_str(&response).unwrap();
            assert_eq!(json["error"]["type"], "invalid_body");
            assert!(
                !response.contains(sentinel),
                "response echoed a submitted value"
            );
            assert!(!response.contains("missing field"));
            assert!(!response.contains("unknown field"));
        }
    }

    #[tokio::test]
    async fn personal_mode_rejects_a_tenant_header_even_when_empty() {
        let (app, secret) = admin(
            DeployMode::Personal,
            Some(PrivacyStore::open_in_memory().unwrap().into()),
        );
        for tenant in ["", " ", "SENTINEL_TENANT_ZZ"] {
            let (status, body) =
                call(&app, Method::GET, POLICY, Some(&secret), Some(tenant), None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let json: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(json["error"]["type"], "tenant_not_allowed");
            assert!(!body.contains("SENTINEL_TENANT_ZZ"));
        }
    }

    #[tokio::test]
    async fn tenant_mode_requires_one_tenant_and_tenants_do_not_see_each_other() {
        let store = Arc::new(PrivacyStore::open_in_memory().unwrap());
        let (app, secret) = admin(DeployMode::Tenant, Some(store.clone()));
        let (status, body) = call(&app, Method::GET, POLICY, Some(&secret), None, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error"]["type"],
            "tenant_missing"
        );

        let (status, body) = call(&app, Method::GET, POLICY, Some(&secret), Some(" "), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error"]["type"],
            "tenant_missing"
        );
        assert!(!body.contains("configured"));

        let mut duplicate = Request::builder()
            .uri(POLICY)
            .header(AUTHORIZATION, format!("Bearer {secret}"))
            .body(Body::empty())
            .unwrap();
        duplicate.headers_mut().append(
            "x-idoris-tenant",
            HeaderValue::from_static("SENTINEL_TENANT_A"),
        );
        duplicate.headers_mut().append(
            "x-idoris-tenant",
            HeaderValue::from_static("SENTINEL_TENANT_B"),
        );
        let response = app.clone().oneshot(duplicate).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error"]["type"],
            "tenant_missing"
        );
        assert!(!body.contains("SENTINEL_TENANT_"));

        let acme = policy_json("block", &["openai"]);
        let beta = policy_json("redact", &["anthropic"]);
        let (status, _) = call(
            &app,
            Method::PUT,
            POLICY,
            Some(&secret),
            Some("acme"),
            Some(&acme),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(
            &app,
            Method::PUT,
            POLICY,
            Some(&secret),
            Some("beta"),
            Some(&beta),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) =
            call(&app, Method::GET, POLICY, Some(&secret), Some("acme"), None).await;
        assert_eq!(status, StatusCode::OK);
        let acme_policy: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(acme_policy["egress_mode"], "block");
        assert_eq!(acme_policy["allowed_destinations"], json!(["openai"]));
        assert!(!body.contains("anthropic"));

        let (status, body) =
            call(&app, Method::GET, POLICY, Some(&secret), Some("beta"), None).await;
        assert_eq!(status, StatusCode::OK);
        let beta_policy: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(beta_policy["egress_mode"], "redact");
        assert_eq!(beta_policy["allowed_destinations"], json!(["anthropic"]));
        assert!(!body.contains("openai"));

        let mut kinds = BTreeMap::new();
        kinds.insert("person".to_string(), 2);
        for (tenant, request_id) in [("acme", "req-acme"), ("beta", "req-beta")] {
            store
                .append_audit(
                    tenant,
                    &NewPrivacyAudit {
                        ts_ms: 10,
                        request_id: request_id.to_string(),
                        destination: None,
                        kinds: kinds.clone(),
                        outcome: PrivacyOutcome::Local,
                        reason: None,
                    },
                )
                .unwrap();
        }
        let (status, body) =
            call(&app, Method::GET, AUDIT, Some(&secret), Some("acme"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("req-acme"));
        assert!(!body.contains("req-beta"));
        let (status, body) =
            call(&app, Method::GET, AUDIT, Some(&secret), Some("beta"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("req-beta"));
        assert!(!body.contains("req-acme"));
    }

    #[tokio::test]
    async fn audit_pages_and_rejects_limit_bounds() {
        let store = Arc::new(PrivacyStore::open_in_memory().unwrap());
        let (app, secret) = admin(DeployMode::Personal, Some(store.clone()));
        let mut kinds = BTreeMap::new();
        kinds.insert("person".to_string(), 2);
        for index in 0..1001 {
            store
                .append_audit(
                    PERSONAL_TENANT_ID,
                    &NewPrivacyAudit {
                        ts_ms: index,
                        request_id: format!("r{index}"),
                        destination: (index == 0).then(|| "openai".to_string()),
                        kinds: kinds.clone(),
                        outcome: PrivacyOutcome::Local,
                        reason: (index == 0).then(|| "egress_blocked_by_policy".to_string()),
                    },
                )
                .unwrap();
        }

        let (status, body) = call(&app, Method::GET, AUDIT, Some(&secret), None, None).await;
        assert_eq!(status, StatusCode::OK);
        let page: Value = serde_json::from_str(&body).unwrap();
        let records = page["records"].as_array().unwrap();
        assert_eq!(records.len(), 100);
        assert_eq!(records[0]["id"], 1);
        assert_eq!(records[0]["ts"], 0);
        assert_eq!(records[0]["request_id"], "r0");
        assert_eq!(records[0]["destination"], "openai");
        assert_eq!(records[0]["kinds"], json!({"person": 2}));
        assert_eq!(records[0]["outcome"], "local");
        assert_eq!(records[0]["reason"], "egress_blocked_by_policy");
        assert_eq!(records[1]["destination"], Value::Null);
        assert_eq!(records[1]["reason"], Value::Null);
        assert_eq!(records.last().unwrap()["id"], 100);

        let (status, body) = call(
            &app,
            Method::GET,
            "/admin/api/v1/privacy/audit?after=0",
            Some(&secret),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["records"]
                .as_array()
                .unwrap()
                .len(),
            100
        );

        let (status, body) = call(
            &app,
            Method::GET,
            "/admin/api/v1/privacy/audit?limit=1",
            Some(&secret),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["records"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        for limit in ["1000", "1001", "5000"] {
            let (status, body) = call(
                &app,
                Method::GET,
                &format!("/admin/api/v1/privacy/audit?limit={limit}"),
                Some(&secret),
                None,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{limit}");
            let records = serde_json::from_str::<Value>(&body).unwrap();
            assert_eq!(
                records["records"].as_array().unwrap().len(),
                1000,
                "{limit}"
            );
            assert_eq!(records["records"][999]["id"], 1000);
        }

        let (status, body) = call(
            &app,
            Method::GET,
            "/admin/api/v1/privacy/audit?after=1000",
            Some(&secret),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let records = serde_json::from_str::<Value>(&body).unwrap()["records"].clone();
        assert_eq!(records.as_array().unwrap().len(), 1);
        assert_eq!(records[0]["id"], 1001);

        for query in [
            "limit=0",
            "limit=-1",
            "after=-1",
            "limit=SENTINEL_QUERY_ZZ",
            "after=SENTINEL_QUERY_ZZ",
        ] {
            let (status, body) = call(
                &app,
                Method::GET,
                &format!("/admin/api/v1/privacy/audit?{query}"),
                Some(&secret),
                None,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
            let json: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(json["error"]["type"], "invalid_query");
            assert!(!body.contains("SENTINEL_QUERY_ZZ"));
        }
    }

    #[tokio::test]
    async fn a_corrupt_row_is_unavailable_and_not_unconfigured() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("privacy.sqlite3");
        drop(PrivacyStore::open(&db).unwrap());
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO privacy_policies (tenant_id, egress_mode, allowed_destinations, updated_at_ms)
             VALUES ('personal', ?1, '[]', 1)",
            ["SENTINEL_MODE_ZZ"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO privacy_audit (tenant_id, ts_ms, request_id, destination, kinds, outcome, reason)
             VALUES ('personal', 1, 'req', NULL, ?1, 'local', NULL)",
            ["SENTINEL_KINDS_ZZ"],
        )
        .unwrap();
        drop(conn);

        let (app, secret) = admin(DeployMode::Personal, Some(file_store(&db)));
        for uri in [POLICY, AUDIT] {
            let (status, body) = call(&app, Method::GET, uri, Some(&secret), None, None).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            let json: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(json["error"]["type"], "privacy_store_unavailable");
            assert!(!body.contains("configured"));
            assert!(!body.contains("SENTINEL_"));
        }
    }

    #[tokio::test]
    async fn a_missing_store_is_unavailable_and_not_unconfigured() {
        let (app, secret) = admin(DeployMode::Personal, None);
        let written = policy_json("block", &[]);
        for (method, uri, body) in [
            (Method::GET, POLICY, None),
            (Method::PUT, POLICY, Some(written.as_slice())),
            (Method::GET, AUDIT, None),
        ] {
            let label = format!("{method} {uri}");
            let (status, response) = call(&app, method, uri, Some(&secret), None, body).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{label}");
            let json: Value = serde_json::from_str(&response).unwrap();
            assert_eq!(json["error"]["type"], "privacy_store_unavailable");
            assert!(!response.contains("configured"));
        }
    }

    #[tokio::test]
    async fn the_data_plane_does_not_mount_privacy_admin_routes() {
        let app = build_app(state(
            DeployMode::Personal,
            Some(PrivacyStore::open_in_memory().unwrap().into()),
        ));
        for (method, uri) in [
            (Method::GET, POLICY),
            (Method::PUT, POLICY),
            (Method::GET, AUDIT),
        ] {
            let label = format!("{method} {uri}");
            let (status, body) = call(&app, method, uri, None, None, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{label}");
            assert_eq!(
                serde_json::from_str::<Value>(&body).unwrap()["error"]["type"],
                "not_found"
            );
        }
    }

    #[test]
    fn both_connection_profiles_open_privacy_on_the_event_log_database() {
        let dir = tempfile::TempDir::new().unwrap();
        let legacy_db = dir.path().join("legacy.sqlite3");
        let legacy = bootstrap(&legacy_db, None, DeployMode::Personal).unwrap();
        legacy
            .privacy_store
            .put_policy(
                PERSONAL_TENANT_ID,
                &EgressPolicy {
                    egress_mode: EgressMode::Redact,
                    allowed_destinations: vec!["openai".to_string()],
                },
                40,
            )
            .unwrap();
        drop(legacy);
        let reopened = bootstrap(&legacy_db, None, DeployMode::Personal).unwrap();
        let stored = reopened
            .privacy_store
            .get_policy(PERSONAL_TENANT_ID)
            .unwrap()
            .unwrap();
        assert_eq!(stored.policy.egress_mode, EgressMode::Redact);
        assert_eq!(stored.updated_at_ms, 40);

        let config = dir.path().join("tenants.yaml");
        std::fs::write(
            &config,
            "tenants:\n  - tenant_id: acme\n    limit_minor: 1\n    billing_timezone: UTC\n",
        )
        .unwrap();
        let org_db = dir.path().join("org.sqlite3");
        let startup =
            StartupForm::declared(DeployMode::Tenant, DeploymentForm::Organization).unwrap();
        let opened = bootstrap_with_form(&org_db, Some(&config), startup).unwrap();
        assert!(opened.privacy_store.get_policy("acme").unwrap().is_none());
        let tables: i64 = Connection::open(&org_db)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('privacy_policies','privacy_audit')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 2);

        let broken = dir.path().join("broken.sqlite3");
        Connection::open(&broken)
            .unwrap()
            .execute_batch("CREATE TABLE privacy_schema_migrations (broken INTEGER);")
            .unwrap();
        let err = bootstrap(&broken, None, DeployMode::Personal)
            .err()
            .unwrap();
        assert!(err.contains("无法打开隐私策略数据库"), "{err}");
    }
}
