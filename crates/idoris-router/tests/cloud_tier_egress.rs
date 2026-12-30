//! 写过隐私策略的 `any` 请求与云端档：只有策略和请求头都准许 `idoris-cloud` 才回落，发出去的是脱敏后的正文，
//! 调用方拿到原值，审计记一条。云和本机的搭法见 `support/cloud_tier_harness.rs`，不连接任何真实的外部服务。
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/cloud_tier_harness.rs"]
mod h;

use std::sync::Arc;

use h::ingress::*;
use h::*;
use idoris_policy::inspect::{Segment, SemanticHit, SemanticKind};
use idoris_router::admin::{AdminSessionToken, build_admin_app};
use idoris_router::budget::PERSONAL_TENANT_ID;
use idoris_router::cloud_tier::CloudTier;
use idoris_router::egress::{SemanticScanError, SemanticScanner};
use idoris_router::{AppState, build_app};
use idoris_tenancy::privacy::{EgressMode, EgressPolicy, PrivacyOutcome, PrivacyStore};
use serde_json::json;
use tower::ServiceExt;

const NAME: &str = "哨兵甲乙";
const PHONE: &str = "13812345678";
const HEADERS: [(&str, &str); 4] = [
    ("x-idoris-privacy", "any"),
    ("x-idoris-complexity", "complex"),
    ("x-idoris-cloud-fallback", "allow"),
    ("x-idoris-destinations", "idoris-cloud"),
];

struct FindsName;

#[async_trait::async_trait]
impl SemanticScanner for FindsName {
    async fn scan(&self, segments: &[Segment<'_>]) -> Result<Vec<SemanticHit>, SemanticScanError> {
        Ok(segments
            .iter()
            .enumerate()
            .filter_map(|(segment, part)| {
                let at = part.text.find(NAME)?;
                Some(SemanticHit {
                    segment,
                    start: part.text[..at].encode_utf16().count(),
                    length: NAME.encode_utf16().count(),
                    kind: SemanticKind::Person,
                })
            })
            .collect())
    }
}

struct Node {
    cloud: TcpCloud,
    store: Arc<PrivacyStore>,
    state: AppState,
    _dir: tempfile::TempDir,
}

/// 本机运行时不在线：每个请求都会走到云端档的门口。
async fn node(allowed: &[&str]) -> Node {
    let reply = completion(
        "ok",
        "已联系 [PERSON_1]，电话 [CN_MOBILE_1]",
        Some(usage(1, 1)),
    );
    let cloud = TcpCloud::start_with(WorldOptions::with_script(vec![
        Behavior::json(200, reply);
        20
    ]))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("cloud-tier");
    let admin = cloud.issue_agent24_admin();
    let code = cloud.mint_pairing_code(&admin, "m-agent-1", 600).await;
    pair_device(&cloud, &state_dir, &code).await.unwrap();
    let tier: Arc<CloudTier> = make_tier(
        parse_tier_config(&tier_config_yaml(&cloud, Some(&state_dir), "")),
        paired_provider(&cloud, &state_dir),
        &dir.path().join("tier.sqlite3"),
    );
    cloud.log.clear();
    let store = Arc::new(PrivacyStore::open_in_memory().unwrap());
    store
        .put_policy(
            PERSONAL_TENANT_ID,
            &EgressPolicy {
                egress_mode: EgressMode::Redact,
                allowed_destinations: allowed.iter().map(ToString::to_string).collect(),
            },
            1,
        )
        .unwrap();
    let state = AppState {
        cards: vec![
            serde_yaml::from_str(include_str!("../../../config/components/omlx.yaml")).unwrap(),
        ],
        routing_policy: policy(POLICY_ALLOWING_REMOTE),
        cloud_tier: Some(tier),
        privacy_store: Some(store.clone()),
        semantic_scanner: Some(Arc::new(FindsName)),
        ..AppState::default()
    };
    Node {
        cloud,
        store,
        state,
        _dir: dir,
    }
}

impl Node {
    async fn send(&self, headers: &[(&str, &str)]) -> Captured {
        let body = json!({"model": "small", "messages": [
            {"role": "user", "content": format!("请{NAME}联系 {PHONE}")}
        ]});
        send_chat(&build_app(self.state.clone()), body, headers).await
    }
}

#[tokio::test]
async fn the_cloud_tier_gets_the_redacted_body_and_the_caller_the_originals() {
    let node = node(&["idoris-cloud"]).await;
    let reply = node.send(&HEADERS).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.header("x-idoris-privacy-outcome"), Some("redacted"));
    assert_eq!(reply.header("x-idoris-redacted"), Some("2"));
    assert!(
        reply
            .text()
            .contains(&format!("已联系 {NAME}，电话 {PHONE}"))
    );
    let sent = node.cloud.log.chats();
    assert_eq!(sent.len(), 1);
    let sent = sent[0].body.as_ref().unwrap().to_string();
    assert!(sent.contains("请[PERSON_1]联系 [CN_MOBILE_1]"));
    assert!(!sent.contains(NAME) && !sent.contains(PHONE));
    let audits = node.store.list_audit(PERSONAL_TENANT_ID, 0, 10).unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].outcome, PrivacyOutcome::Redacted);
    assert_eq!(audits[0].destination.as_deref(), Some("idoris-cloud"));
}

#[tokio::test]
async fn the_cloud_tier_stays_shut_unless_policy_and_request_both_allow_it() {
    let simple = [HEADERS[0], HEADERS[2], HEADERS[3]];
    let elsewhere = [
        HEADERS[0],
        HEADERS[1],
        HEADERS[2],
        ("x-idoris-destinations", "ext"),
    ];
    let no_consent = [HEADERS[0], HEADERS[1], HEADERS[3]];
    for (allowed, headers) in [
        (vec!["ext"], HEADERS.to_vec()),
        (vec!["ext", "idoris-cloud"], elsewhere.to_vec()),
        (vec!["idoris-cloud"], simple.to_vec()),
        (vec!["idoris-cloud"], no_consent.to_vec()),
    ] {
        let node = node(&allowed).await;
        let reply = node.send(&headers).await;
        assert_eq!(reply.status, 503, "{headers:?}");
        assert_eq!(reply.header("x-idoris-privacy-outcome"), Some("local"));
        assert_eq!(node.cloud.log.count(), 0, "{headers:?}");
        let audits = node.store.list_audit(PERSONAL_TENANT_ID, 0, 10).unwrap();
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].outcome, PrivacyOutcome::Local);
    }

    let mut node = node(&["idoris-cloud"]).await;
    node.state.semantic_scanner = None;
    let reply = node.send(&HEADERS).await;
    assert_eq!(
        reply.header("x-idoris-privacy-reason"),
        Some("semantic_check_unavailable")
    );
    assert_eq!(node.cloud.log.count(), 0);
}

#[tokio::test]
async fn a_cloud_that_cannot_be_reached_is_not_recorded_as_external() {
    let mut node = node(&["idoris-cloud"]).await;
    node.cloud.stop().await;
    let reply = node.send(&HEADERS).await;
    assert_eq!(reply.header("x-idoris-cloud-attempt"), Some("unreachable"));
    assert_eq!(reply.header("x-idoris-privacy-outcome"), Some("local"));
    let audits = node.store.list_audit(PERSONAL_TENANT_ID, 0, 10).unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].outcome, PrivacyOutcome::Local);
    assert_eq!(audits[0].destination, None);
}

/// 云形态的请求路径不执行这套策略，所以也不能让管理员存下一份不生效的策略。
#[tokio::test]
async fn the_cloud_form_has_no_privacy_admin_routes() {
    let world = World::new(WorldOptions::plenty()).await;
    let local = AppState {
        privacy_store: Some(Arc::new(PrivacyStore::open_in_memory().unwrap())),
        ..AppState::default()
    };
    let cloud = AppState {
        cloud: Some(world.cloud.clone()),
        cloud_ingress: Some(world.ingress.clone()),
        ..local.clone()
    };
    for (state, expected) in [(local, 200), (cloud, 404)] {
        let token = AdminSessionToken::mint();
        let bearer = format!("Bearer {}", token.expose_secret());
        let admin = build_admin_app(state, token);
        for path in ["policy", "audit"] {
            let request = axum::http::Request::builder()
                .uri(format!("/admin/api/v1/privacy/{path}"))
                .header("host", "127.0.0.1")
                .header("authorization", &bearer)
                .body(axum::body::Body::empty())
                .unwrap();
            let response = admin.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status().as_u16(), expected, "{path}");
        }
    }
}
