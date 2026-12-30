//! Rust skeleton for the iDoris router. R1 scope only: binds to a
//! hardcoded loopback address, serves `GET /health` in the shape PR #46
//! settled on, tags every response with a server-generated
//! `X-iDoris-Record-Id`, and answers every other route with `501` in the
//! unified error envelope from the interface spec §3.11. No routing,
//! backend dispatch, or policy logic is ported here — see the root
//! `README.md`.

/// Control-plane header parsing (R2-D task 1).
pub mod profile;

/// Packaged binary command-line parsing.
pub mod cli;

/// `idoris setup <engine>`: the engine-agnostic flow (adopt, auto-detect, managed) and its validated
/// components-dir writer (IDORIS-CORE S4).
pub mod setup_engine;
/// `idoris setup omlx`: oMLX as the first `setup_engine::SetupEngine`.
pub mod setup_omlx;
/// `idoris setup upstream` (minimal form): an OpenAI-compatible loopback upstream as the second `SetupEngine`.
pub mod setup_upstream;

/// Offline intent embedding primitives (B1 task 09).
pub mod intent;

/// Component card loading from `IDORIS_COMPONENTS_DIR` (R2-D task 2); wired
/// into `AppState`/`/health`'s `components` count in a follow-up PR.
pub mod components;
/// Executable-relative bundled config resolution with explicit-path overrides.
pub mod config;

/// Validated chat-request correlation identifiers for later Event Log use.
pub mod correlation;

/// Routing-policy loading from `IDORIS_ROUTING_POLICY` (R2-D task 2); wired
/// into `AppState` in a follow-up PR.
pub mod routing_policy;

/// The local decision + execution path (R2-D task 3): `decide()` → (if
/// needed) `Supervisor` load → `Supervisor` chat.
pub mod dispatch;
#[cfg(test)]
mod role_binding_tests;

/// Read-only Admin API v0 status facts. HTTP exposure is intentionally
/// deferred until the dedicated loopback + session-token listener slice.
pub mod admin;

mod privacy_admin;

/// Per-card runtime construction for lifecycle-managed providers.
pub mod runtime;
pub mod runtime_launch_config;

/// Atomic reserve/settle/release around a paid candidate (R2-D task 4); not
/// yet wired into `dispatch`/the request path — a follow-up PR does that.
pub mod budget;

/// Per-provider cooldown for models discovery.
pub mod health;

/// `GET /v1/models` (R2-G): aggregates every registered `http_service`
/// card's own model listing.
pub mod models;

/// Metadata-only audit validation and tenant-scoped persistence (B1 task19).
pub mod audit;
mod audit_body;
/// Trusted Authorization bearer -> virtual-key caller identity.
pub mod auth;
/// Injectable `/capabilities` provider boundary (B1 task32). Live capacity
/// aggregation is wired by task33.
pub mod capabilities;
/// 常驻服务（D1）启动时自算的内存预算（设计文档 d1-resident-service.md「内存预算」）。
pub mod host_budget;
pub mod host_facts;
/// Offline, local-only virtual-key issuance. Plaintext is returned once to
/// the caller and is never persisted.
pub mod key_issue;
pub mod key_manage;
/// Stable four-way routing/audit reason taxonomy.
pub mod reason;
pub mod recommendation;
/// Deployment form (`IDORIS_FORM`) wired into start-up (compute service S1).
pub mod startup_form;

/// IDORIS-CORE S1（接口规范 §2.7.1–§2.7.3、§2.11.1、§2.12.1，修订 1.6；wire 契约 1.3.0 的一部分，
/// `contract_version` 自 v0.6.0 起为 1.3.0）：`--launcher-stdin` 帧、`instance_nonce`、发现文件、
/// 引擎种类与 `/health` 的就绪快照。
pub mod discovery;
pub mod engine_kind;
pub mod instance_nonce;
pub mod launcher_frame;
pub mod legacy_import;
/// IDORIS-CORE S5（接口规范 §2.7.6、§2.7.7）：引擎管理器（状态机、退避、熔断、探测、所有权与孤儿接管、私有 key、
/// 围栏）与启动门控。和发现文件（`discovery`）一样只支持 unix。
pub mod lifecycle;
pub mod preflight;
pub mod readiness;
/// IDORIS-CORE S2（接口规范 §2.10，修订 1.6）：向 agent24d 登记与心跳（UDS 客户端）、发现文件自愈、孤儿计时。
pub mod register;
/// D1 PR-B：日常/深度模型的共享绑定与 `PUT /admin/api/v1/roles/{role}`。
pub mod roles;
/// 发版前集成审计（规范勘误十二）：优雅停止的原因只锁存一次、同时成立时按 5 > 4 > 3 > 启动失败 > 信号取一个，
/// 退出码、`bye`、对自有引擎的处置都从这一个结果推出；`stop_on_exit:"never"` 在排空期间保留所有权句柄。
pub mod stop;
/// Persistent record/budget storage bootstrap (B1 task18).
pub mod storage;
/// IDORIS-CORE S5（接口规范 §2.7.6）：可原子替换的服务体。启动门控期间服务「starting 体」，引擎落定（就绪，或终局的失败）之后换成完整的 Router。
pub mod swap;
mod usage;
/// IDORIS-CORE S8（接口规范 §2.11.2，修订 1.6 勘误八）：`POST /v1/models/warmup`——让模型进入可用状态，不生成 token。
mod warmup;
#[cfg(test)]
mod warmup_tests;

pub mod egress;
mod event_identifier;
mod feedback;
mod inspect;
mod protocol_events;
/// Direct HTTP forwarding for a generic `http_service` component card's
/// `POST /v1/chat/completions` (R2-G) — retries, idempotency cache; wired
/// into `chat_completions`/`AppState` below (see the module's own doc for
/// why this is a genuinely separate path from `dispatch::dispatch_local`).
pub mod proxy;
pub mod queries;

mod sse;
mod supervisor_parameters;
mod supervisor_stream;

/// Per-connection deadlines for stalled HTTP response writes.
pub mod write_timeout;

/// Real TCP connection lifetime and per-request cancellation tokens.
pub mod connection;

/// Subscription registration/runtime/dispatch gates.
pub mod subscription;

/// idoris.ai/api compute service S4: the cloud upstream (OpenAI-compatible
/// third-party endpoints driven by the `idoris-compute-contracts` state
/// machine). Default off: `AppState::cloud` is `None` unless
/// `IDORIS_CLOUD_UPSTREAM_CONFIG` is set, and then nothing else changes.
pub mod cloud;

/// idoris.ai/api compute service S2: the write-side control plane
/// (`/control/v1`, separate from the read-only Admin v0) and the data-plane
/// credential gate. Default off: `AppState::control` is `None` unless the
/// organization or cloud form is declared (`IDORIS_FORM`), and then the
/// personal form and every legacy tenant deployment behave exactly as before.
pub mod control;

/// idoris.ai/api compute service S7: the local / organization **cloud tier** — a fallback channel from this node to
/// idoris.ai/api for requests whose privacy class allows it, whose caller explicitly consented and which this node
/// cannot serve. Default off: `AppState::cloud_tier` is `None` unless `IDORIS_CLOUD_TIER_CONFIG` is set, and then every
/// existing route, header and error body is exactly as it was (the hooks in `chat_completions` return the local
/// response untouched). `local_only` requests never reach it.
pub mod cloud_tier;

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use idoris_backend::{BackendError, ChatMessage};
use idoris_contracts::common::{Capability, PrivacyClass};
use idoris_policy::Rejection;
use idoris_tenancy::budget::{BUDGET_EXCEEDED_REASON_CODE, BudgetError};
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use dispatch::{
    DispatchError, DispatchFailure, LocalExecutionContext, ObservedDispatchError, Selected,
    dispatch_local_preselected_observed, dispatch_local_stream_observed, reason_header_value,
};
use profile::{ParsedProfile, ProfileError, parse_profile};

const HEADER_SERVED_LOCALITY: &str = "X-iDoris-Served-Locality";
const HEADER_REASON: &str = "X-iDoris-Reason";
const HEADER_DEGRADED: &str = "X-iDoris-Degraded";
const HEADER_COST_MINOR: &str = "X-iDoris-Cost-Minor";
const HEADER_HEADROOM_BREACH: &str = "x-idoris-headroom-breach";
const HEADER_REQUEST_ID: &str = "x-idoris-request-id";
const HEADER_SESSION: &str = "x-idoris-session";
const HEADER_CACHED: &str = "X-iDoris-Cached";
const HEADER_ORIGIN_RECORD_ID: &str = "X-iDoris-Origin-Record-Id";

/// Production default port (T4.1/FU-13, PR #46): `IDORIS_PORT` unset/blank
/// falls back to this. `8765`/`8796`/`8088`/`11434` were all already taken by
/// other local daemons on the reference dev machine.
pub const DEFAULT_PORT: u16 = 8740;

/// Bind address is hardcoded loopback — never configurable, this touches
/// security (see `packages/router/src/server.ts`'s `BIND_HOST` comment).
pub const BIND_HOST: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

const HEADER_RECORD_ID: &str = "X-iDoris-Record-Id";

/// Everything that can go wrong turning `IDORIS_PORT` into a port number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortError(pub String);

impl std::fmt::Display for PortError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for PortError {}

/// Parses `IDORIS_PORT`. Unset or blank (after trimming) means
/// [`DEFAULT_PORT`]; anything else must be a plain base-10 integer in
/// `0..=65535`.
///
/// `0` asks the kernel for a free port (接口规范 §2.7.2，修订 1.6；v0.5.0 的解析会拒绝它)。
/// 请求值 `0` 不是端口：实际端口只以绑定之后的 `local_addr()` 为准，经发现文件传出；
/// 1 到 65535 的取值与固定端口路径不变。
///
/// **Never silently falls back to the default on an invalid value** — a
/// silent fallback would make an operator believe the service is listening
/// on the port they configured when it's actually on [`DEFAULT_PORT`], and a
/// downstream client would then fail to connect with no clue why.
pub fn parse_port(raw: Option<&str>) -> Result<u16, PortError> {
    let raw = match raw {
        None => return Ok(DEFAULT_PORT),
        Some(raw) => raw.trim(),
    };
    if raw.is_empty() {
        return Ok(DEFAULT_PORT);
    }
    let out_of_range = || {
        PortError(format!(
            "IDORIS_PORT 不是合法的端口号：\"{raw}\"。请设置为 0-65535 之间的整数（0 表示由内核分配动态端口），或不设置以使用默认值 {DEFAULT_PORT}。"
        ))
    };
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(out_of_range());
    }
    let port: u64 = raw.parse().map_err(|_| out_of_range())?;
    u16::try_from(port).map_err(|_| out_of_range())
}

/// `GET /health`。前七个字段是 Agent24 的就绪校验依赖的（`status` 恒为 `"ok"`，语义是「进程活着并在服务」，
/// **不是**「模型可用」）；后五个是 wire 契约 1.3.0 的新增（接口规范 §2.11.1）：模型可用看 `ready`（等于
/// `phase == "ready"`）。`instance_id` 是公开的实例标识；`instance_nonce` 永远不出现在这里或任何响应里。
///
/// 新字段在 IDORIS-CORE 开发期间（切片 S1 起）就出现，当时 `contract_version` 仍是 1.2.0；v0.6.0 起是 1.3.0
/// （规范 §2.11）。调用方仍按字段是否存在判断，不要看版本号，这样对预发布构建也成立。
#[derive(Debug, Clone, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub service: &'static str,
    pub version: String,
    pub contract_version: &'static str,
    pub instance_id: String,
    pub components: usize,
    pub dev_no_key_enabled: bool,
    pub phase: &'static str,
    pub ready: bool,
    pub started_at_ms: u64,
    pub registered: bool,
    pub upstreams: Vec<readiness::UpstreamStatus>,
    /// 常驻服务首次自动配置没有绑上 `daily` 时的原因码（例如 `model_not_installed`、
    /// `recommendation_unavailable`，或推荐自己的 `reason`）。没跑首次配置、或者已经绑上时不出现。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_unbound_reason: Option<String>,
}

/// Shared server state. `instance_id` is generated once per process and
/// reported by `/health` — Agent24 uses it to detect a router restart.
/// `Debug` is hand-written (below) since `BudgetLedger` doesn't implement
/// it.
#[derive(Clone)]
pub struct AppState {
    pub instance_id: String,
    /// Resolved once at construction (from `IDORIS_DEPLOY_MODE`), not
    /// re-read per request — mirrors `RouterOptions.env` in `server.ts`:
    /// production reads real process env exactly once; tests override this
    /// field directly instead of mutating process-global env (which would
    /// race across parallel tests).
    pub deploy_mode: idoris_contracts::DeployMode,
    /// Loaded once at startup via [`components::load_components`]; empty by
    /// default (`AppState::default()` does no filesystem/env I/O, matching
    /// every existing test's expectation of a `components: 0` `/health`
    /// response with no real directory involved). `/health`'s `components`
    /// count is always `cards.len()` — a single source of truth instead of
    /// a separately-tracked counter that could drift from this list.
    pub cards: Vec<idoris_contracts::ComponentCard>,
    /// Startup-validated YAML routing policy. Tests use an in-memory local
    /// default so `AppState::default()` performs no filesystem I/O.
    pub routing_policy: idoris_contracts::RoutingPolicy,
    /// Lifecycle runtimes keyed by provider id. Missing selected providers
    /// fail closed instead of falling through to another backend.
    pub runtimes: runtime::RuntimeRegistry,
    /// Gates every candidate, including zero cost, through the ledger's
    /// SpendGate. `None` fails paid candidates closed while free candidates
    /// remain usable without a ledger. `Arc`
    /// because `BudgetLedger` (wraps a `Mutex<Connection>`) isn't `Clone`.
    pub budget_ledger: Option<Arc<idoris_tenancy::budget::BudgetLedger>>,
    /// Tenant-scoped audit/usage record store. Startup installs it together
    /// with `budget_ledger` from the same SQLite path.
    pub record_store: Option<Arc<std::sync::Mutex<idoris_tenancy::store::TenantStore>>>,
    /// Production installs the persistent B5 verifier. Library tests may
    /// leave this unset to preserve pre-B5 request behavior.
    pub virtual_key_authenticator: Option<auth::VirtualKeyAuthenticator>,
    /// Non-loopback data listeners require a valid virtual key on every
    /// registered data-plane route except `/health`.
    pub remote_bind_requires_auth: bool,
    /// Explicit loopback-only developer escape hatch. Production startup
    /// leaves this false unless `IDORIS_DEV_NO_KEY=1` was set once.
    pub dev_no_key_enabled: bool,
    /// M5 remote kill switch: while engaged, gate one treats remote egress as
    /// not allowed, so every request is pinned to `local_only`. Shared so an
    /// operator surface can flip it at runtime; startup engages it from
    /// `IDORIS_REMOTE_KILL_SWITCH=1`.
    pub remote_kill_switch: Arc<AtomicBool>,
    /// Persistent B6 Event Log capability. This slice only bootstraps and
    /// carries the handle; request event emission is wired separately.
    pub event_log: Option<Arc<idoris_tenancy::event_log::EventLogStore>>,
    /// Privacy policy and audit on the same database file as `event_log`
    /// (`docs/design/data-protection.md` §8). `None` means the store was not
    /// opened (library tests only; startup always installs it). The admin API
    /// then answers 503, never "unconfigured".
    pub privacy_store: Option<Arc<idoris_tenancy::privacy::PrivacyStore>>,
    /// L1 semantic scan for tenants with a privacy policy. `None` (always, at
    /// startup, until an implementation exists) keeps every request that needs
    /// an external model on this machine: `semantic_check_unavailable`.
    pub semantic_scanner: Option<Arc<dyn egress::SemanticScanner>>,
    /// Best-effort audit persistence failures. Audit must not alter the HTTP
    /// result already produced by routing/backend execution.
    pub audit_failures: Arc<AtomicU64>,
    /// Outbound HTTP client for `GET /v1/models` (this PR) and the direct
    /// `http_service` chat-forwarding path (follow-up PR) — one client
    /// shared across requests so its connection pool is actually reused,
    /// matching `reqwest::Client`'s own documented cloning contract (cheap,
    /// `Arc`-backed clone, not a new connection pool per clone).
    pub http_client: reqwest::Client,
    /// Shared across requests and AppState clones.
    pub models_health: Arc<health::HealthTracker>,
    /// Capacity surface provider. `None` is deliberately unavailable rather
    /// than a fake static snapshot; task33 installs the live implementation.
    pub capabilities: Option<Arc<dyn capabilities::CapabilitiesProvider>>,
    /// 接口规范 §2.9（wire 1.2.0）：`GET /v1/recommendation`、`GET /v1/models/local` 的数据源。
    /// `None`（默认）时两条路由返回 503 `recommendation_unavailable`；只读，不改任何状态。
    pub local_chat: Option<Arc<recommendation::LocalChatSource>>,
    /// Authorized subscription CLI runtimes. Empty means default-off/disabled.
    pub subscriptions: subscription::runtime::SubscriptionRuntimeRegistry,
    /// R2-G: direct-forward path for a `LoadMode::Resident` `http_service`
    /// candidate (see `dispatch::select`/`is_resident_http_service`'s doc).
    /// `Arc` because `ChatProxy` holds a `Mutex`-guarded cache, same reason
    /// `budget_ledger` above is `Arc`-wrapped rather than `Clone`.
    pub proxy: Arc<proxy::ChatProxy>,
    /// idoris.ai/api cloud upstream (S4). `None` (the default) leaves every
    /// existing route and behavior exactly as it was; `Some` replaces the
    /// `POST /v1/chat/completions` handler with the cloud one in `build_app`.
    pub cloud: Option<Arc<cloud::CloudUpstream>>,
    /// idoris.ai/api control plane (S2). `None` (the default, and always in the
    /// personal form and in legacy tenant deployments) mounts nothing; `Some`
    /// makes `build_app` merge the `/control/v1` routes in.
    pub control: Option<Arc<control::ControlPlane>>,
    /// idoris.ai/api cloud ingress (S5): the public `/api/v1` surface, credential-derived callers, the three-level
    /// limits and the public abuse protection. `None` (the default, and always outside the cloud form) leaves
    /// `build_app` exactly as it was; `Some` makes `build_app` hand over to [`cloud::ingress::build_cloud_app`].
    pub cloud_ingress: Option<Arc<cloud::ingress::CloudIngress>>,
    /// idoris.ai/api cloud tier (S7): the local node's fallback channel to the cloud. `None` (the default) leaves every
    /// existing behaviour byte-for-byte as it was; `Some` is consulted only after the local path has failed, and only
    /// for requests that pass the privacy gate and carry the caller's explicit consent (see `cloud_tier`).
    pub cloud_tier: Option<Arc<cloud_tier::CloudTier>>,
    /// `/health` 的就绪快照（接口规范 §2.11.1；新字段从 S1 起出现，`contract_version` 到 v0.6.0 发版才升 1.3.0）：
    /// `phase`、`ready`、`started_at_ms`、`registered`、`upstreams`。默认没有任何上游（库调用方与测试）；
    /// 启动时由 `idoris` 二进制按组件卡装配并起后台探测器（`readiness::spawn_prober`）。
    /// `/health` 只读它，O(1)，不做任何上游 I/O。
    ///
    /// 它也是数据面判断「这张托管卡现在能不能把请求交给引擎」的依据（[`readiness::HealthState::managed_failure`]，IDORIS-CORE
    /// S6）：**每个请求读此刻的快照**，没有就绪的托管引擎（降级放行时就没起来的，或者运行期失败、被 Admin 停下、重启中、
    /// 端口换了主人的）路由到它的请求不碰引擎，直接 503 `local_only_unavailable`，原因码是 `reason`（没有稳定原因码的失败
    /// 沿用已有的 `supervisor_unavailable`），见 [`managed_unavailable_response`]。
    pub health_state: readiness::HealthState,
    /// 见 [`HealthResponse::daily_unbound_reason`]。默认 `None`，`/health` 不输出这个字段。
    pub daily_unbound_reason: Option<String>,
    /// D1 PR-B：托管 oMLX 主卡的 `daily`/`deep` 绑定，数据面与 Admin 共用一份（内部是 `Arc`，`AppState` 的克隆共享它）。
    /// 每个请求选卡前经 [`AppState::role_bound_cards`] 把它叠到卡上；`PUT /admin/api/v1/roles/{role}` 改它。缺省没有托管卡，
    /// 卡原样使用。
    pub role_bindings: roles::RoleBindings,
}

impl AppState {
    /// 选卡用的卡集：托管 oMLX 主卡的 `daily`/`deep` 换成此刻的共享绑定（[`roles::RoleBindings`]），其余原样。
    /// 绑定与卡里一致时不复制。
    pub(crate) fn role_bound_cards(
        &self,
    ) -> std::borrow::Cow<'_, [idoris_contracts::ComponentCard]> {
        self.role_bindings.apply(&self.cards)
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("instance_id", &self.instance_id)
            .field("deploy_mode", &self.deploy_mode)
            .field("cards", &self.cards)
            .field("routing_policy", &self.routing_policy)
            .field("runtimes", &self.runtimes)
            .field(
                "budget_ledger",
                &self.budget_ledger.as_ref().map(|_| "BudgetLedger { .. }"),
            )
            .field(
                "record_store",
                &self.record_store.as_ref().map(|_| "TenantStore { .. }"),
            )
            .field("event_log", &self.event_log.as_ref().map(|_| "configured"))
            .field(
                "privacy_store",
                &self.privacy_store.as_ref().map(|_| "configured"),
            )
            .field(
                "semantic_scanner",
                &self.semantic_scanner.as_ref().map(|_| "configured"),
            )
            .field(
                "virtual_key_authenticator",
                &self
                    .virtual_key_authenticator
                    .as_ref()
                    .map(|_| "configured"),
            )
            .field("dev_no_key_enabled", &self.dev_no_key_enabled)
            .field(
                "audit_failures",
                &self.audit_failures.load(Ordering::Relaxed),
            )
            .field("http_client", &self.http_client)
            .field(
                "capabilities",
                &self.capabilities.as_ref().map(|_| "configured"),
            )
            .field("subscriptions", &self.subscriptions.len())
            .field("proxy", &"ChatProxy { .. }")
            .field("cloud", &self.cloud.as_ref().map(|_| "configured"))
            .field("control", &self.control.as_ref().map(|_| "configured"))
            .field(
                "cloud_ingress",
                &self.cloud_ingress.as_ref().map(|_| "configured"),
            )
            .field(
                "cloud_tier",
                &self.cloud_tier.as_ref().map(|_| "configured"),
            )
            .field("health_state", &self.health_state)
            .field("daily_unbound_reason", &self.daily_unbound_reason)
            .field("role_bindings", &self.role_bindings)
            .finish()
    }
}

impl Default for AppState {
    fn default() -> Self {
        let http_client = match idoris_upstream::http_client() {
            Ok(client) => client,
            Err(_) => panic!("failed to build the router upstream HTTP client"),
        };
        Self {
            instance_id: Uuid::new_v4().to_string(),
            deploy_mode: profile::deploy_mode_from_env(
                std::env::var("IDORIS_DEPLOY_MODE").ok().as_deref(),
            ),
            cards: Vec::new(),
            routing_policy: idoris_contracts::RoutingPolicy {
                routing_policy: idoris_contracts::routing_policy::RoutingPolicyInner {
                    version: 1,
                    rules: Vec::new(),
                    default: idoris_contracts::routing_policy::Action {
                        tiers: Some(vec![idoris_contracts::common::Tier::Local]),
                        fail_closed: Some(true),
                        ..Default::default()
                    },
                },
            },
            runtimes: runtime::RuntimeRegistry::default(),
            budget_ledger: None,
            record_store: None,
            virtual_key_authenticator: None,
            remote_bind_requires_auth: false,
            dev_no_key_enabled: false,
            remote_kill_switch: Arc::new(AtomicBool::new(false)),
            event_log: None,
            privacy_store: None,
            semantic_scanner: None,
            audit_failures: Arc::new(AtomicU64::new(0)),
            models_health: Arc::new(health::HealthTracker::default()),
            capabilities: None,
            local_chat: None,
            subscriptions: subscription::runtime::SubscriptionRuntimeRegistry::default(),
            proxy: Arc::new(proxy::ChatProxy::new(http_client.clone())),
            cloud: None,
            control: None,
            cloud_ingress: None,
            cloud_tier: None,
            health_state: readiness::HealthState::default(),
            daily_unbound_reason: None,
            http_client,
            role_bindings: roles::RoleBindings::default(),
        }
    }
}

/// Builds the full axum app: `GET /health`, `POST /v1/chat/completions`, a
/// `501` fallback for everything else, and the `X-iDoris-Record-Id`
/// middleware applied to every response.
pub fn build_app(state: AppState) -> Router {
    // Cloud form (S5): the public data plane is a different router (`/api/v1`, credential-derived callers, the
    // ingress guards); nothing of the local pipeline below is mounted there.
    if let Some(ingress) = state.cloud_ingress.clone() {
        return cloud::ingress::build_cloud_app(state, ingress);
    }
    let state = Arc::new(state);
    // Cloud upstream (S4): only when configured; otherwise the router is built exactly as before.
    let chat_completions_route = if state.cloud.is_some() {
        post(cloud::chat_completions).fallback(not_found)
    } else {
        post(chat_completions).fallback(not_found)
    };
    // S6：云形态打开时，这三条旧的推理路由没有儿童安全管线，对处理儿童数据的租户一律关闭（不然换个路径就绕过了）。
    // S8：预热（`POST /v1/models/warmup`）同属本地流水线、不带儿童安全管线，与这三条同一道守卫；它不处理任何内容，
    // 但处理儿童数据的租户本来就不该用本地流水线。云形态没打开时一字不变：路由、顺序、层都和以前一样。
    let legacy_inference_routes = Router::new()
        .route("/v1/embeddings", post(embeddings).fallback(not_found))
        .route("/v1/rerank", post(rerank).fallback(not_found))
        .route("/v1/messages", post(messages).fallback(not_found))
        .route(
            warmup::WARMUP_PATH,
            post(warmup::warmup).fallback(not_found),
        );
    let legacy_inference_routes = if state.cloud.is_some() {
        legacy_inference_routes.route_layer(middleware::from_fn_with_state(
            state.clone(),
            cloud::child_route_guard,
        ))
    } else {
        legacy_inference_routes
    };
    // Control plane (S2): merged in *after* the data-plane layers below, so it never passes through the
    // data-plane middleware (it authenticates and authorizes every request itself). Absent = nothing is mounted.
    let control = state.control.clone();
    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(list_models).fallback(not_found))
        .route(
            "/v1/models/local",
            get(recommendation::get_local_models).fallback(not_found),
        )
        .route(
            "/v1/recommendation",
            get(recommendation::get_recommendation).fallback(not_found),
        )
        .route("/capabilities", get(get_capabilities).fallback(not_found))
        .route(
            "/idoris/tenants/{tenant_id}/usage",
            get(get_tenant_usage).fallback(not_found),
        )
        .route(
            "/idoris/tenants/{tenant_id}/audit",
            get(get_tenant_audit).fallback(not_found),
        )
        .route(
            "/idoris/tenants/{tenant_id}/requests/{record_id}",
            get(get_request_events).fallback(not_found),
        )
        .route(
            "/idoris/tenants/{tenant_id}/budget",
            get(get_tenant_budget).fallback(not_found),
        )
        .route("/v1/chat/completions", chat_completions_route)
        .route("/v1/feedback", post(post_feedback).fallback(not_found))
        .route(
            "/v1/inspect",
            post(inspect::post_inspect).fallback(not_found),
        )
        .merge(legacy_inference_routes)
        .fallback(not_found)
        .layer(middleware::from_fn(
            connection::request_lifecycle_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            remote_bind_auth_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            record_id_middleware,
        ))
        .with_state(state);
    match control {
        Some(plane) => app.merge(control::router(plane)),
        None => app,
    }
}

/// `Retry-After`（秒）：启动门控期间数据面的 503 给调用方的重试建议。
const STARTING_RETRY_AFTER_SECONDS: &str = "2";

/// 启动期的「starting 体」（接口规范 §2.7.6）：托管引擎还没有落定（还在启动中），完整的 Router（它的 Supervisor 要在引擎落定之后才能
/// 创建）还没有替换上去。`GET /health` 照常回答（`phase` 是 `starting` 或 `degraded`，上游状态来自引擎管理器写的快照，
/// O(1)，不做任何上游 I/O）；其余任何路径一律 503，`error.type` 与 `error.reason_code` 都是 `idoris_starting`，带
/// `Retry-After`。不经过鉴权、审计与记录存储：它只回答固定的内容，不碰任何状态。
pub fn build_starting_app(state: AppState) -> Router {
    let state = Arc::new(state);
    Router::new()
        .route("/health", get(health))
        .fallback(idoris_starting)
        .layer(middleware::from_fn(starting_record_id_middleware))
        .with_state(state)
}

/// 启动期数据面的 503（接口规范 §2.11.1）。
async fn idoris_starting() -> Response {
    let mut response = error_envelope_with_reason(
        StatusCode::SERVICE_UNAVAILABLE,
        "idoris_starting",
        "idoris_starting",
        "iDoris 正在启动它托管的模型引擎，稍后重试（/health 的 phase 与 upstreams 说明进度）",
    );
    response.headers_mut().insert(
        axum::http::header::RETRY_AFTER,
        HeaderValue::from_static(STARTING_RETRY_AFTER_SECONDS),
    );
    response
}

/// 和完整 Router 一样，每个响应都带服务端生成的 `X-iDoris-Record-Id`（不写任何审计记录）。
async fn starting_record_id_middleware(request: Request<Body>, next: Next) -> Response {
    let mut response = next.run(request).await;
    if let Ok(value) = HeaderValue::from_str(&Uuid::new_v4().to_string()) {
        response.headers_mut().insert(HEADER_RECORD_ID, value);
    }
    response
}

async fn post_feedback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<feedback::FeedbackRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(request) = match body {
        Ok(body) => body,
        Err(_) => {
            return error_envelope(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                "feedback body must be valid JSON matching the feedback schema",
            );
        }
    };
    let tenant_id = match state.deploy_mode {
        idoris_contracts::DeployMode::Personal => budget::PERSONAL_TENANT_ID.to_string(),
        idoris_contracts::DeployMode::Tenant => match query_scope_header(&headers) {
            Some(tenant_id) if feedback::valid_event_identifier(tenant_id) => tenant_id.to_string(),
            None => {
                return error_envelope(
                    StatusCode::BAD_REQUEST,
                    "invalid_tenant_scope",
                    "feedback requires exactly one non-empty X-iDoris-Tenant",
                );
            }
            Some(_) => {
                return error_envelope(
                    StatusCode::BAD_REQUEST,
                    "invalid_tenant_scope",
                    "feedback tenant identifier is invalid",
                );
            }
        },
    };
    if let Err(err) = request.validate() {
        return error_envelope(StatusCode::BAD_REQUEST, "invalid_feedback", err.to_string());
    }
    let Some(event_log) = state.event_log.clone() else {
        return event_log_unavailable_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        feedback::append_metadata_feedback(&event_log, &tenant_id, request)
    })
    .await;
    match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(feedback::FeedbackError::InvalidRecordId)) => error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_record_id",
            "record_id is invalid",
        ),
        Ok(Err(feedback::FeedbackError::NotFound)) => error_envelope(
            StatusCode::NOT_FOUND,
            "request_not_found",
            "request record was not found",
        ),
        Ok(Err(feedback::FeedbackError::EventLog(_))) | Err(_) => event_log_unavailable_response(),
        Ok(Err(feedback::FeedbackError::Invalid(_))) => error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_feedback",
            "feedback payload is invalid",
        ),
    }
}

async fn remote_bind_auth_middleware(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    if request.uri().path() == "/health" {
        return next.run(request).await;
    }
    let has_bearer = request
        .headers()
        .contains_key(axum::http::header::AUTHORIZATION);
    let tenant_mode = state.deploy_mode == idoris_contracts::DeployMode::Tenant;
    if tenant_mode
        && matches!(
            request.uri().path(),
            "/v1/chat/completions"
                | "/v1/embeddings"
                | "/v1/rerank"
                | "/v1/messages"
                | warmup::WARMUP_PATH
        )
        && query_scope_header(request.headers()).is_none()
    {
        return error_envelope_with_reason(
            StatusCode::BAD_REQUEST,
            "tenant_missing",
            "tenant_missing",
            "deploy_mode=tenant requires a single, non-blank X-iDoris-Tenant; no default tenant fallback",
        );
    }
    if state.dev_no_key_enabled && !state.remote_bind_requires_auth && !has_bearer && !tenant_mode {
        return next.run(request).await;
    }
    let Some(authenticator) = &state.virtual_key_authenticator else {
        return if state.remote_bind_requires_auth || tenant_mode {
            virtual_key_unauthorized_response()
        } else {
            // Library callers may intentionally omit the production
            // authenticator; production startup always installs one.
            next.run(request).await
        };
    };
    let identity = match authenticator.authenticate(request.headers()).await {
        Ok(identity) => identity,
        Err(_) => return virtual_key_unauthorized_response(),
    };
    // An explicit tenant grant remains a ceiling in personal deployments.
    if state.deploy_mode == idoris_contracts::DeployMode::Personal
        && let Some(bound_tenant) = identity.scope.tenant_id.as_deref()
        && (bound_tenant != budget::PERSONAL_TENANT_ID
            || (request.headers().contains_key("x-idoris-tenant")
                && query_scope_header(request.headers()) != Some(bound_tenant)))
    {
        return virtual_key_scope_response(auth::VirtualKeyScopeError::TenantForbidden);
    }
    if tenant_mode {
        let tenant_header = request.headers().get_all("x-idoris-tenant");
        if tenant_header.iter().next().is_some() {
            let Some(requested_tenant) = query_scope_header(request.headers()) else {
                return error_envelope(
                    StatusCode::BAD_REQUEST,
                    "invalid_tenant_scope",
                    "request requires exactly one non-empty X-iDoris-Tenant",
                );
            };
            if !feedback::valid_event_identifier(requested_tenant) {
                return error_envelope(
                    StatusCode::BAD_REQUEST,
                    "invalid_tenant_scope",
                    "tenant identifier is invalid",
                );
            }
            if identity.scope.tenant_id.as_deref() != Some(requested_tenant) {
                return error_envelope(
                    StatusCode::FORBIDDEN,
                    "tenant_scope_forbidden",
                    "virtual key does not authorize this tenant",
                );
            }
        }
    }
    let verified_tenant_identity = tenant_mode.then(|| identity.clone());
    request.extensions_mut().insert(identity);
    let mut response = next.run(request).await;
    if let Some(identity) = verified_tenant_identity {
        response.extensions_mut().insert(identity);
    }
    response
}

async fn enforce_protocol_key_scope(
    state: &AppState,
    headers: &HeaderMap,
    remote_identity: Option<&idoris_tenancy::virtual_key::store::AuthenticatedVirtualKey>,
    parsed: &profile::ParsedProfile,
) -> Result<(), Response> {
    let privacy = parsed.task.privacy.unwrap_or(PrivacyClass::LocalOnly);
    enforce_key_scope_with(state, headers, remote_identity, privacy, |identity| {
        auth::enforce_scope(identity, parsed)
    })
    .await
}

/// The authentication half of [`enforce_protocol_key_scope`] with the scope
/// check injected, for endpoints whose authority is not role-shaped
/// (`/v1/inspect` only needs the privacy ceiling).
async fn enforce_key_scope_with(
    state: &AppState,
    headers: &HeaderMap,
    remote_identity: Option<&idoris_tenancy::virtual_key::store::AuthenticatedVirtualKey>,
    privacy: PrivacyClass,
    check: impl Fn(
        &idoris_tenancy::virtual_key::store::AuthenticatedVirtualKey,
    ) -> Result<(), auth::VirtualKeyScopeError>,
) -> Result<(), Response> {
    if let Some(identity) = remote_identity {
        return check(identity).map_err(virtual_key_scope_response);
    }
    let has_bearer = headers.contains_key(axum::http::header::AUTHORIZATION);
    if state.dev_no_key_enabled && !has_bearer {
        return if privacy == PrivacyClass::LocalOnly {
            Ok(())
        } else {
            Err(dev_no_key_scope_response())
        };
    }
    if let Some(authenticator) = &state.virtual_key_authenticator {
        let identity = authenticator
            .authenticate(headers)
            .await
            .map_err(|_| virtual_key_unauthorized_response())?;
        return check(&identity).map_err(virtual_key_scope_response);
    }
    if state.dev_no_key_enabled && has_bearer {
        return Err(virtual_key_unauthorized_response());
    }
    Ok(())
}

fn bound_http_body(
    parsed: &ParsedProfile,
    value: &serde_json::Value,
    card: &idoris_contracts::ComponentCard,
) -> Result<serde_json::Value, DispatchError> {
    let mut body = value.clone();
    if parsed.role.is_some() {
        let target = dispatch::backend_model_id(
            parsed,
            value.get("model").and_then(serde_json::Value::as_str),
            card,
        )?;
        body["model"] = serde_json::Value::String(target);
    }
    Ok(body)
}

fn model_resolution_error(error: DispatchError) -> Response {
    match error {
        DispatchError::Rejection(rejection) => rejection_response(rejection),
        DispatchError::Internal(_) => error_envelope(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "backend model resolution failed",
        ),
    }
}

/// Inspects a protocol endpoint body after gate one, offloading large scans.
async fn protocol_inspection(
    state: &AppState,
    value: &serde_json::Value,
    raw_len: usize,
    declared: PrivacyClass,
) -> inspect::Inspection {
    inspect::inspect_body_on_request_path(
        value,
        raw_len,
        declared,
        state.remote_kill_switch.load(Ordering::SeqCst),
    )
    .await
}
async fn embeddings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    remote_identity: Option<Extension<idoris_tenancy::virtual_key::store::AuthenticatedVirtualKey>>,
    Extension(RequestRecordId(record_id)): Extension<RequestRecordId>,
    body: Bytes,
) -> Response {
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return error_envelope(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                "request body is not valid JSON",
            );
        }
    };
    let Some(object) = value.as_object() else {
        return error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body must be a JSON object",
        );
    };
    let model = object.get("model").and_then(serde_json::Value::as_str);
    let mut parsed = match parse_profile(&headers, model, state.deploy_mode) {
        Ok(parsed) => parsed,
        Err(error) => return error.into_response(),
    };
    // The protocol endpoint is authoritative for the required capability.
    // Caller headers may further constrain routing elsewhere, but they cannot
    // turn an embeddings request into a chat/rerank dispatch.
    parsed.task.capabilities = Some(vec![Capability::Embedding]);
    if let Err(response) = enforce_protocol_key_scope(
        &state,
        &headers,
        remote_identity.as_ref().map(|identity| &identity.0),
        &parsed,
    )
    .await
    {
        return response;
    }
    let events = match protocol_events::ProtocolEvents::begin(
        &state,
        &headers,
        parsed.tenant_id.as_deref(),
        &record_id,
    )
    .await
    {
        Ok(events) => events,
        Err(response) => return response,
    };
    let egress::Admitted {
        body: value,
        inspection,
        mut egress,
    } = egress::admit(
        &state,
        &headers,
        &mut parsed,
        &record_id,
        egress::Wire::OpenAi,
        idoris_policy::Role::Embed,
        value,
        body.len(),
    )
    .await;
    let response = embeddings_admitted(
        &state,
        &headers,
        remote_identity
            .as_ref()
            .map(|identity| identity.0.key_id.as_str()),
        &record_id,
        parsed,
        value,
        inspection,
        egress.as_mut(),
        events,
    )
    .await;
    egress::finish(egress, response).await
}

/// The rest of [`embeddings`]: sees only the body [`egress::admit`] let through.
#[allow(clippy::too_many_arguments)]
async fn embeddings_admitted(
    state: &AppState,
    headers: &HeaderMap,
    key_id: Option<&str>,
    record_id: &str,
    mut parsed: ParsedProfile,
    mut value: serde_json::Value,
    inspection: inspect::Inspection,
    mut egress: Option<&mut egress::Egress>,
    events: Option<protocol_events::ProtocolEvents>,
) -> Response {
    let request_id = headers
        .get(HEADER_REQUEST_ID)
        .and_then(|value| value.to_str().ok());
    if let Some(events) = &events
        && events.inspected(&inspection).await.is_err()
    {
        return event_log_unavailable_response();
    }
    parsed.task.privacy = Some(inspection.effective);
    if let Some(events) = &events
        && events.profiled(&parsed).await.is_err()
    {
        return event_log_unavailable_response();
    }

    let exit = egress::Exit {
        path: "/v1/embeddings",
        request_id,
        resident_only: true,
        settles_paid: false,
        completion_tokens: budget::RESERVED_COMPLETION_TOKENS,
    };
    if let Some(egress) = egress.as_deref_mut() {
        egress.settle_named(state, &mut parsed, &mut value, &exit);
    }
    let egress = egress.as_deref();

    let policy = dispatch::policy_cards(&state.role_bound_cards(), &state.routing_policy, &parsed);
    let route = policy.route;
    let mut cards = policy
        .cards
        .into_iter()
        .filter(dispatch::is_resident_http_service)
        .collect::<Vec<_>>();
    if let Some(egress) = egress {
        egress.retain_candidates(&mut cards, &exit);
    }
    let mut blocked = state.proxy.blocked_cards(&cards);
    state.proxy.unmask_idempotent_bindings(
        &cards,
        &mut blocked,
        parsed.tenant_id.as_deref(),
        request_id,
        "/v1/embeddings",
    );
    let selection = dispatch::select_with_gate_fallback_and_completion(
        &cards,
        &parsed,
        "",
        None,
        &Default::default(),
        &blocked,
        exit.completion_tokens,
        inspection.tightened && !inspection.killed,
        egress.and_then(egress::Egress::external_route),
    );
    let reason = match &selection {
        Ok(_) => None,
        Err(DispatchError::Rejection(rejection)) => Some(rejection.error_type()),
        Err(DispatchError::Internal(_)) => Some("internal_error"),
    };
    if let Some(events) = &events
        && events
            .decided(&route, selection.as_ref().ok(), reason)
            .await
            .is_err()
    {
        return event_log_unavailable_response();
    }
    let selected = match selection {
        Ok(selected) => selected,
        Err(DispatchError::Rejection(rejection)) => return rejection_response(rejection),
        Err(DispatchError::Internal(message)) => {
            return error_envelope(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message);
        }
    };
    // 这个请求是为哪一代引擎准入的：**在状态门之前读**（Codex 终审 H3），所以它只可能比状态门看到的那一刻旧，不会新；之后绑定到首次发送、
    // 每一次重试（`generation::scoped`：`outbound` 读它）。请求通过状态门后可以停在事件日志的写入、连接失败后的退避里，那时
    // restart 若完成了，下一次发送就会拿到新引擎的 key、把旧请求的正文发给新进程；绑定之后它被拒绝，不发。
    let admitted = models::admission_generation(&selected.card);
    if let Some(response) = managed_unavailable_response(state, &selected) {
        return response;
    }

    // B7-02 reuses the direct buffered transport. Paid embeddings need a
    // distinct usage-settlement contract (OpenAI embeddings do not report
    // chat completion_tokens), so this slice must fail closed before egress.
    let value = match bound_http_body(&parsed, &value, &selected.card) {
        Ok(body) => body,
        Err(error) => return model_resolution_error(error),
    };

    let cost = &selected.card.provider.cost;
    if cost.input_per_m != 0.0 || cost.output_per_m != 0.0 {
        return error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "paid_proxy_unavailable",
            "paid embeddings are unavailable until embeddings usage settlement is defined",
        );
    }
    // Recorded under the real virtual key (from the authenticated identity the middleware attached)
    // and the model forwarded upstream (S1).
    let budget_identity =
        budget::BudgetIdentity::for_request(key_id, &value, &selected.card.provider.id);
    let _reservation = match dispatch::ReservationGuard::reserve(
        state.budget_ledger.as_deref(),
        parsed.tenant_id.as_deref(),
        &budget_identity,
        &selected.card.provider.id,
        selected.estimated_cost_minor,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            return budget_error_response(
                &err,
                &dispatch::ChatOutcome {
                    decision: selected.decision.clone(),
                    served_locality: selected.served_locality,
                    result: Err(DispatchFailure::Budget(err.clone())),
                    actual_cost_minor: None,
                },
            );
        }
    };

    let opts = proxy::ForwardOpts {
        request_id: headers
            .get(HEADER_REQUEST_ID)
            .and_then(|value| value.to_str().ok()),
        tenant_id: parsed.tenant_id.as_deref(),
        record_id,
        provider_id: selected.card.provider.id.as_str(),
        served_locality: selected.served_locality,
        privacy: parsed.task.privacy.unwrap_or(PrivacyClass::LocalOnly),
        require_openai_usage: false,
        attach_omlx_key: models::is_loopback_omlx(&selected.card),
    };
    let dispatched = AtomicBool::new(false);
    let dispatched_ref = &dispatched;
    let events_ref = events.as_ref();
    let selected_ref = &selected;
    let outcome = match idoris_backend::generation::scoped(
        admitted,
        state.proxy.forward_buffered_path_finalized(
            &selected.card.endpoint,
            proxy::BufferedUpstreamPath::EMBEDDINGS,
            &value,
            &opts,
            |_| Ok(()),
            (
                || async {
                    if let Some(events) = events_ref {
                        events.dispatched(selected_ref).await?;
                        dispatched.store(true, Ordering::Release);
                    }
                    if let Some(egress) = egress {
                        egress.sending(&selected_ref.card);
                    }
                    Ok::<(), ()>(())
                },
                |outcome| async move {
                    if dispatched_ref.load(Ordering::Acquire)
                        && let Some(events) = events_ref
                    {
                        events.completed(selected_ref, &outcome).await?;
                    }
                    Ok::<(), ()>(())
                },
            ),
        ),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(()) => return event_log_unavailable_response(),
    };
    if let Some(egress) = egress {
        egress.settled(&selected.card, outcome.execution);
    }
    let status = StatusCode::from_u16(outcome.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response = (status, outcome.body).into_response();
    let content_type = outcome
        .content_type
        .as_deref()
        .unwrap_or("application/json");
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(locality_str(
        outcome
            .replayed_served_locality
            .unwrap_or(selected.served_locality),
    )) {
        response.headers_mut().insert(HEADER_SERVED_LOCALITY, value);
    }
    if outcome.cached {
        response.extensions_mut().insert(usage::UsageFact::cached());
        response
            .headers_mut()
            .insert(HEADER_CACHED, HeaderValue::from_static("true"));
        if let Some(origin) = outcome.origin_record_id
            && let Ok(value) = HeaderValue::from_str(&origin)
        {
            response
                .headers_mut()
                .insert(HEADER_ORIGIN_RECORD_ID, value);
        }
    } else if status.is_success() {
        response
            .extensions_mut()
            .insert(usage::UsageFact::inference(Some(0)));
    }
    response
}

async fn rerank(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    remote_identity: Option<Extension<idoris_tenancy::virtual_key::store::AuthenticatedVirtualKey>>,
    Extension(RequestRecordId(record_id)): Extension<RequestRecordId>,
    body: Bytes,
) -> Response {
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return error_envelope(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                "request body is not valid JSON",
            );
        }
    };
    let Some(object) = value.as_object() else {
        return error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body must be a JSON object",
        );
    };
    let model = object.get("model").and_then(serde_json::Value::as_str);
    let mut parsed = match parse_profile(&headers, model, state.deploy_mode) {
        Ok(parsed) => parsed,
        Err(error) => return error.into_response(),
    };
    parsed.task.capabilities = Some(vec![Capability::Rerank]);
    if let Err(response) = enforce_protocol_key_scope(
        &state,
        &headers,
        remote_identity.as_ref().map(|identity| &identity.0),
        &parsed,
    )
    .await
    {
        return response;
    }
    let events = match protocol_events::ProtocolEvents::begin(
        &state,
        &headers,
        parsed.tenant_id.as_deref(),
        &record_id,
    )
    .await
    {
        Ok(events) => events,
        Err(response) => return response,
    };
    let egress::Admitted {
        body: value,
        inspection,
        mut egress,
    } = egress::admit(
        &state,
        &headers,
        &mut parsed,
        &record_id,
        egress::Wire::OpenAi,
        idoris_policy::Role::Rerank,
        value,
        body.len(),
    )
    .await;
    let response = rerank_admitted(
        &state,
        &headers,
        remote_identity
            .as_ref()
            .map(|identity| identity.0.key_id.as_str()),
        &record_id,
        parsed,
        value,
        inspection,
        egress.as_mut(),
        events,
    )
    .await;
    egress::finish(egress, response).await
}

/// The rest of [`rerank`]: sees only the body [`egress::admit`] let through.
#[allow(clippy::too_many_arguments)]
async fn rerank_admitted(
    state: &AppState,
    headers: &HeaderMap,
    key_id: Option<&str>,
    record_id: &str,
    mut parsed: ParsedProfile,
    mut value: serde_json::Value,
    inspection: inspect::Inspection,
    mut egress: Option<&mut egress::Egress>,
    events: Option<protocol_events::ProtocolEvents>,
) -> Response {
    let request_id = headers
        .get(HEADER_REQUEST_ID)
        .and_then(|value| value.to_str().ok());
    if let Some(events) = &events
        && events.inspected(&inspection).await.is_err()
    {
        return event_log_unavailable_response();
    }
    parsed.task.privacy = Some(inspection.effective);
    if let Some(events) = &events
        && events.profiled(&parsed).await.is_err()
    {
        return event_log_unavailable_response();
    }

    let exit = egress::Exit {
        path: "/v1/rerank",
        request_id,
        resident_only: true,
        settles_paid: false,
        completion_tokens: budget::RESERVED_COMPLETION_TOKENS,
    };
    if let Some(egress) = egress.as_deref_mut() {
        egress.settle_named(state, &mut parsed, &mut value, &exit);
    }
    let egress = egress.as_deref();

    let policy = dispatch::policy_cards(&state.role_bound_cards(), &state.routing_policy, &parsed);
    let route = policy.route;
    let mut cards = policy
        .cards
        .into_iter()
        .filter(dispatch::is_resident_http_service)
        .collect::<Vec<_>>();
    if let Some(egress) = egress {
        egress.retain_candidates(&mut cards, &exit);
    }
    let mut blocked = state.proxy.blocked_cards(&cards);
    state.proxy.unmask_idempotent_bindings(
        &cards,
        &mut blocked,
        parsed.tenant_id.as_deref(),
        request_id,
        "/v1/rerank",
    );
    let selection = dispatch::select_with_gate_fallback_and_completion(
        &cards,
        &parsed,
        "",
        None,
        &Default::default(),
        &blocked,
        exit.completion_tokens,
        inspection.tightened && !inspection.killed,
        egress.and_then(egress::Egress::external_route),
    );
    let reason = match &selection {
        Ok(_) => None,
        Err(DispatchError::Rejection(rejection)) => Some(rejection.error_type()),
        Err(DispatchError::Internal(_)) => Some("internal_error"),
    };
    if let Some(events) = &events
        && events
            .decided(&route, selection.as_ref().ok(), reason)
            .await
            .is_err()
    {
        return event_log_unavailable_response();
    }
    let selected = match selection {
        Ok(selected) => selected,
        Err(DispatchError::Rejection(rejection)) => return rejection_response(rejection),
        Err(DispatchError::Internal(message)) => {
            return error_envelope(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message);
        }
    };
    // 这个请求是为哪一代引擎准入的：**在状态门之前读**（Codex 终审 H3），所以它只可能比状态门看到的那一刻旧，不会新；之后绑定到首次发送、
    // 每一次重试（`generation::scoped`：`outbound` 读它）。请求通过状态门后可以停在事件日志的写入、连接失败后的退避里，那时
    // restart 若完成了，下一次发送就会拿到新引擎的 key、把旧请求的正文发给新进程；绑定之后它被拒绝，不发。
    let admitted = models::admission_generation(&selected.card);
    if let Some(response) = managed_unavailable_response(state, &selected) {
        return response;
    }

    let value = match bound_http_body(&parsed, &value, &selected.card) {
        Ok(body) => body,
        Err(error) => return model_resolution_error(error),
    };

    let cost = &selected.card.provider.cost;
    if cost.input_per_m != 0.0 || cost.output_per_m != 0.0 {
        return error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "paid_proxy_unavailable",
            "paid rerank is unavailable until rerank usage settlement is defined",
        );
    }
    // Recorded under the real virtual key (from the authenticated identity the middleware attached)
    // and the model forwarded upstream (S1).
    let budget_identity =
        budget::BudgetIdentity::for_request(key_id, &value, &selected.card.provider.id);
    let _reservation = match dispatch::ReservationGuard::reserve(
        state.budget_ledger.as_deref(),
        parsed.tenant_id.as_deref(),
        &budget_identity,
        &selected.card.provider.id,
        selected.estimated_cost_minor,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            return budget_error_response(
                &err,
                &dispatch::ChatOutcome {
                    decision: selected.decision.clone(),
                    served_locality: selected.served_locality,
                    result: Err(DispatchFailure::Budget(err.clone())),
                    actual_cost_minor: None,
                },
            );
        }
    };

    let opts = proxy::ForwardOpts {
        request_id: headers
            .get(HEADER_REQUEST_ID)
            .and_then(|value| value.to_str().ok()),
        tenant_id: parsed.tenant_id.as_deref(),
        record_id,
        provider_id: selected.card.provider.id.as_str(),
        served_locality: selected.served_locality,
        privacy: parsed.task.privacy.unwrap_or(PrivacyClass::LocalOnly),
        require_openai_usage: false,
        attach_omlx_key: models::is_loopback_omlx(&selected.card),
    };
    let dispatched = AtomicBool::new(false);
    let dispatched_ref = &dispatched;
    let events_ref = events.as_ref();
    let selected_ref = &selected;
    let outcome = match idoris_backend::generation::scoped(
        admitted,
        state.proxy.forward_buffered_path_finalized(
            &selected.card.endpoint,
            proxy::BufferedUpstreamPath::RERANK,
            &value,
            &opts,
            |_| Ok(()),
            (
                || async {
                    if let Some(events) = events_ref {
                        events.dispatched(selected_ref).await?;
                        dispatched.store(true, Ordering::Release);
                    }
                    if let Some(egress) = egress {
                        egress.sending(&selected_ref.card);
                    }
                    Ok::<(), ()>(())
                },
                |outcome| async move {
                    if dispatched_ref.load(Ordering::Acquire)
                        && let Some(events) = events_ref
                    {
                        events.completed(selected_ref, &outcome).await?;
                    }
                    Ok::<(), ()>(())
                },
            ),
        ),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(()) => return event_log_unavailable_response(),
    };
    if let Some(egress) = egress {
        egress.settled(&selected.card, outcome.execution);
    }
    let status = StatusCode::from_u16(outcome.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response = (status, outcome.body).into_response();
    let content_type = outcome
        .content_type
        .as_deref()
        .unwrap_or("application/json");
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(locality_str(
        outcome
            .replayed_served_locality
            .unwrap_or(selected.served_locality),
    )) {
        response.headers_mut().insert(HEADER_SERVED_LOCALITY, value);
    }
    if outcome.cached {
        response.extensions_mut().insert(usage::UsageFact::cached());
        response
            .headers_mut()
            .insert(HEADER_CACHED, HeaderValue::from_static("true"));
        if let Some(origin) = outcome.origin_record_id
            && let Ok(value) = HeaderValue::from_str(&origin)
        {
            response
                .headers_mut()
                .insert(HEADER_ORIGIN_RECORD_ID, value);
        }
    } else if status.is_success() {
        response
            .extensions_mut()
            .insert(usage::UsageFact::inference(Some(0)));
    }
    response
}

async fn messages(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    remote_identity: Option<Extension<idoris_tenancy::virtual_key::store::AuthenticatedVirtualKey>>,
    Extension(RequestRecordId(record_id)): Extension<RequestRecordId>,
    body: Bytes,
) -> Response {
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return error_envelope(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                "request body is not valid JSON",
            );
        }
    };
    let Some(object) = value.as_object() else {
        return error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body must be a JSON object",
        );
    };
    let stream_requested = match object.get("stream") {
        None => false,
        Some(stream) => match stream.as_bool() {
            Some(value) => value,
            None => {
                return error_envelope_with_reason(
                    StatusCode::BAD_REQUEST,
                    "unsupported_field",
                    "unsupported_stream",
                    "stream must be a boolean",
                );
            }
        },
    };
    let model = object.get("model").and_then(serde_json::Value::as_str);
    let mut parsed = match parse_profile(&headers, model, state.deploy_mode) {
        Ok(parsed) => parsed,
        Err(error) => return error.into_response(),
    };
    parsed.task.capabilities = Some(vec![Capability::Chat]);
    if let Err(response) = enforce_protocol_key_scope(
        &state,
        &headers,
        remote_identity.as_ref().map(|identity| &identity.0),
        &parsed,
    )
    .await
    {
        return response;
    }
    let events = match protocol_events::ProtocolEvents::begin(
        &state,
        &headers,
        parsed.tenant_id.as_deref(),
        &record_id,
    )
    .await
    {
        Ok(events) => events,
        Err(response) => return response,
    };
    let egress::Admitted {
        body: value,
        inspection,
        mut egress,
    } = egress::admit(
        &state,
        &headers,
        &mut parsed,
        &record_id,
        egress::Wire::Anthropic,
        idoris_policy::Role::Daily,
        value,
        body.len(),
    )
    .await;
    let response = messages_admitted(
        &state,
        &headers,
        remote_identity
            .as_ref()
            .map(|identity| identity.0.key_id.as_str()),
        &record_id,
        parsed,
        value,
        stream_requested,
        inspection,
        egress.as_mut(),
        events,
    )
    .await;
    egress::finish(egress, response).await
}

/// The rest of [`messages`]: sees only the body [`egress::admit`] let through.
#[allow(clippy::too_many_arguments)]
async fn messages_admitted(
    state: &AppState,
    headers: &HeaderMap,
    key_id: Option<&str>,
    record_id: &str,
    mut parsed: ParsedProfile,
    mut value: serde_json::Value,
    stream_requested: bool,
    inspection: inspect::Inspection,
    mut egress: Option<&mut egress::Egress>,
    events: Option<protocol_events::ProtocolEvents>,
) -> Response {
    let request_id = headers
        .get(HEADER_REQUEST_ID)
        .and_then(|value| value.to_str().ok());
    if let Some(events) = &events
        && events.inspected(&inspection).await.is_err()
    {
        return event_log_unavailable_response();
    }
    parsed.task.privacy = Some(inspection.effective);
    if let Some(events) = &events
        && events.profiled(&parsed).await.is_err()
    {
        return event_log_unavailable_response();
    }

    let exit = egress::Exit {
        path: "/v1/messages",
        request_id,
        resident_only: true,
        settles_paid: false,
        completion_tokens: budget::RESERVED_COMPLETION_TOKENS,
    };
    if let Some(egress) = egress.as_deref_mut() {
        egress.settle_named(state, &mut parsed, &mut value, &exit);
    }
    let egress = egress.as_deref();

    let policy = dispatch::policy_cards(&state.role_bound_cards(), &state.routing_policy, &parsed);
    let route = policy.route;
    let mut cards = policy
        .cards
        .into_iter()
        .filter(dispatch::is_resident_http_service)
        .collect::<Vec<_>>();
    if let Some(egress) = egress {
        egress.retain_candidates(&mut cards, &exit);
    }
    let mut blocked = state.proxy.blocked_cards(&cards);
    state.proxy.unmask_idempotent_bindings(
        &cards,
        &mut blocked,
        parsed.tenant_id.as_deref(),
        request_id,
        "/v1/messages",
    );
    let selection = dispatch::select_with_gate_fallback_and_completion(
        &cards,
        &parsed,
        "",
        None,
        &Default::default(),
        &blocked,
        exit.completion_tokens,
        inspection.tightened && !inspection.killed,
        egress.and_then(egress::Egress::external_route),
    );
    let reason = match &selection {
        Ok(_) => None,
        Err(DispatchError::Rejection(rejection)) => Some(rejection.error_type()),
        Err(DispatchError::Internal(_)) => Some("internal_error"),
    };
    if let Some(events) = &events
        && events
            .decided(&route, selection.as_ref().ok(), reason)
            .await
            .is_err()
    {
        return event_log_unavailable_response();
    }
    let selected = match selection {
        Ok(selected) => selected,
        Err(DispatchError::Rejection(rejection)) => return rejection_response(rejection),
        Err(DispatchError::Internal(message)) => {
            return error_envelope(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message);
        }
    };
    // 这个请求是为哪一代引擎准入的：**在状态门之前读**（Codex 终审 H3），所以它只可能比状态门看到的那一刻旧，不会新；之后绑定到首次发送、
    // 每一次重试（`generation::scoped`：`outbound` 读它）。请求通过状态门后可以停在事件日志的写入、连接失败后的退避里，那时
    // restart 若完成了，下一次发送就会拿到新引擎的 key、把旧请求的正文发给新进程；绑定之后它被拒绝，不发。
    let admitted = models::admission_generation(&selected.card);
    if let Some(response) = managed_unavailable_response(state, &selected) {
        return response;
    }

    let value = match bound_http_body(&parsed, &value, &selected.card) {
        Ok(body) => body,
        Err(error) => return model_resolution_error(error),
    };

    let cost = &selected.card.provider.cost;
    if cost.input_per_m != 0.0 || cost.output_per_m != 0.0 {
        return error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "paid_proxy_unavailable",
            "paid messages are unavailable until Anthropic usage settlement is defined",
        );
    }
    // Recorded under the real virtual key (from the authenticated identity the middleware attached)
    // and the model forwarded upstream (S1).
    let budget_identity =
        budget::BudgetIdentity::for_request(key_id, &value, &selected.card.provider.id);
    let _reservation = match dispatch::ReservationGuard::reserve(
        state.budget_ledger.as_deref(),
        parsed.tenant_id.as_deref(),
        &budget_identity,
        &selected.card.provider.id,
        selected.estimated_cost_minor,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            return budget_error_response(
                &err,
                &dispatch::ChatOutcome {
                    decision: selected.decision.clone(),
                    served_locality: selected.served_locality,
                    result: Err(DispatchFailure::Budget(err.clone())),
                    actual_cost_minor: None,
                },
            );
        }
    };

    if stream_requested {
        return idoris_backend::generation::scoped(
            admitted,
            messages_stream(state, &selected, &value, events.as_ref(), egress),
        )
        .await;
    }
    let opts = proxy::ForwardOpts {
        request_id: headers
            .get(HEADER_REQUEST_ID)
            .and_then(|value| value.to_str().ok()),
        tenant_id: parsed.tenant_id.as_deref(),
        record_id,
        provider_id: selected.card.provider.id.as_str(),
        served_locality: selected.served_locality,
        privacy: parsed.task.privacy.unwrap_or(PrivacyClass::LocalOnly),
        require_openai_usage: false,
        attach_omlx_key: models::is_loopback_omlx(&selected.card),
    };
    let dispatched = AtomicBool::new(false);
    let dispatched_ref = &dispatched;
    let events_ref = events.as_ref();
    let selected_ref = &selected;
    let outcome = match idoris_backend::generation::scoped(
        admitted,
        state.proxy.forward_buffered_path_finalized(
            &selected.card.endpoint,
            proxy::BufferedUpstreamPath::MESSAGES,
            &value,
            &opts,
            |_| Ok(()),
            (
                || async {
                    if let Some(events) = events_ref {
                        events.dispatched(selected_ref).await?;
                        dispatched.store(true, Ordering::Release);
                    }
                    if let Some(egress) = egress {
                        egress.sending(&selected_ref.card);
                    }
                    Ok::<(), ()>(())
                },
                |outcome| async move {
                    if dispatched_ref.load(Ordering::Acquire)
                        && let Some(events) = events_ref
                    {
                        events.completed(selected_ref, &outcome).await?;
                    }
                    Ok::<(), ()>(())
                },
            ),
        ),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(()) => return event_log_unavailable_response(),
    };
    if let Some(egress) = egress {
        egress.settled(&selected.card, outcome.execution);
    }
    let status = StatusCode::from_u16(outcome.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response = (status, outcome.body).into_response();
    let content_type = outcome
        .content_type
        .as_deref()
        .unwrap_or("application/json");
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(locality_str(
        outcome
            .replayed_served_locality
            .unwrap_or(selected.served_locality),
    )) {
        response.headers_mut().insert(HEADER_SERVED_LOCALITY, value);
    }
    if outcome.cached {
        response.extensions_mut().insert(usage::UsageFact::cached());
        response
            .headers_mut()
            .insert(HEADER_CACHED, HeaderValue::from_static("true"));
        if let Some(origin) = outcome.origin_record_id
            && let Ok(value) = HeaderValue::from_str(&origin)
        {
            response
                .headers_mut()
                .insert(HEADER_ORIGIN_RECORD_ID, value);
        }
    } else if status.is_success() {
        response
            .extensions_mut()
            .insert(usage::UsageFact::inference(Some(0)));
    }
    response
}

async fn messages_stream(
    state: &AppState,
    selected: &Selected,
    body_value: &serde_json::Value,
    events: Option<&protocol_events::ProtocolEvents>,
    egress: Option<&egress::Egress>,
) -> Response {
    let outcome = state
        .proxy
        .forward_stream_path_observed(
            &selected.card.endpoint,
            proxy::StreamingUpstreamPath::MESSAGES,
            body_value,
            proxy::ProviderRef::of_card(&selected.card),
            || async {
                if let Some(events) = events {
                    events.dispatched(selected).await?;
                }
                if let Some(egress) = egress {
                    egress.sending(&selected.card);
                }
                Ok::<(), ()>(())
            },
        )
        .await;
    let Ok(outcome) = outcome else {
        return event_log_unavailable_response();
    };
    match outcome {
        proxy::StreamOutcome::Buffered {
            status,
            body,
            content_type,
            execution,
        } => {
            if let Some(egress) = egress {
                egress.settled(&selected.card, execution);
            }
            if let Some(events) = events
                && let Err(()) = events.completed_failure(selected).await
            {
                return event_log_unavailable_response();
            }
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut response = (status, body).into_response();
            let content_type = content_type.as_deref().unwrap_or("application/json");
            if let Ok(value) = HeaderValue::from_str(content_type) {
                response
                    .headers_mut()
                    .insert(axum::http::header::CONTENT_TYPE, value);
            }
            if let Ok(value) = HeaderValue::from_str(locality_str(selected.served_locality)) {
                response.headers_mut().insert(HEADER_SERVED_LOCALITY, value);
            }
            response
        }
        proxy::StreamOutcome::Stream {
            status,
            content_type,
            response: upstream,
        } => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            let completed = events.map(protocol_events::ProtocolEvents::completed_context);
            let body = completion_observed_body(
                sse::ensure_event_terminated(upstream.into_data_stream(), b"message_stop"),
                completed,
                selected.card.provider.id.clone(),
                selected.served_locality,
            );
            let mut response = Response::builder()
                .status(status)
                .body(body)
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            let content_type = content_type.as_deref().unwrap_or("text/event-stream");
            if let Ok(value) = HeaderValue::from_str(content_type) {
                response
                    .headers_mut()
                    .insert(axum::http::header::CONTENT_TYPE, value);
            }
            response.extensions_mut().insert(egress::Streamed);
            if let Ok(value) = HeaderValue::from_str(locality_str(selected.served_locality)) {
                response.headers_mut().insert(HEADER_SERVED_LOCALITY, value);
            }
            if status.is_success() {
                response
                    .extensions_mut()
                    .insert(usage::UsageFact::inference(Some(0)));
            }
            response
        }
    }
}

async fn get_tenant_usage(
    State(state): State<Arc<AppState>>,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
    query: Result<Query<queries::usage::UsageQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(_) => {
            return error_envelope(
                StatusCode::BAD_REQUEST,
                "invalid_query",
                "usage query must contain only period=YYYY-MM",
            );
        }
    };
    let scope_tenant = query_scope_header(&headers).map(str::to_string);
    let (Some(store), Some(ledger)) = (state.record_store.clone(), state.budget_ledger.clone())
    else {
        return error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "usage_unavailable",
            "tenant usage storage is not configured",
        );
    };
    let result = tokio::task::spawn_blocking(move || {
        let guard = store
            .lock()
            .map_err(|_| queries::usage::UsageQueryError::StorePoisoned)?;
        queries::usage::query_usage(&guard, &ledger, &tenant_id, scope_tenant.as_deref(), &query)
    })
    .await;
    match result {
        Ok(Ok(usage)) => Json(usage).into_response(),
        Ok(Err(
            err @ (queries::usage::UsageQueryError::ScopeRequired
            | queries::usage::UsageQueryError::ScopeMismatch),
        )) => error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_tenant_scope",
            err.to_string(),
        ),
        Ok(Err(queries::usage::UsageQueryError::Billing(
            idoris_tenancy::billing::BillingAggregateError::Period(err),
        ))) => error_envelope(StatusCode::BAD_REQUEST, "invalid_query", err.to_string()),
        Ok(Err(queries::usage::UsageQueryError::Budget(
            idoris_tenancy::budget::BudgetError::TenantNotConfigured { tenant_id },
        ))) => error_envelope(
            StatusCode::NOT_FOUND,
            "tenant_not_found",
            format!("tenant {tenant_id:?} is not configured"),
        ),
        Ok(Err(err)) => error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "usage_unavailable",
            err.to_string(),
        ),
        Err(_) => error_envelope(
            StatusCode::INTERNAL_SERVER_ERROR,
            "usage_unavailable",
            "usage query worker failed",
        ),
    }
}

async fn get_tenant_audit(
    State(state): State<Arc<AppState>>,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
    query: Result<Query<queries::audit::AuditQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(_) => {
            return error_envelope(
                StatusCode::BAD_REQUEST,
                "invalid_query",
                "audit query accepts only from, to, limit, and record_id",
            );
        }
    };
    let scope_tenant = query_scope_header(&headers).map(str::to_string);
    let Some(store) = state.event_log.clone() else {
        return error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "audit_unavailable",
            "tenant audit storage is not configured",
        );
    };
    let result = tokio::task::spawn_blocking(move || {
        queries::audit::query_event_audit(&store, &tenant_id, scope_tenant.as_deref(), &query)
    })
    .await;
    match result {
        Ok(Ok(audit)) => Json(audit).into_response(),
        Ok(Err(
            err @ (queries::audit::AuditQueryError::ScopeRequired
            | queries::audit::AuditQueryError::ScopeMismatch),
        )) => error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_tenant_scope",
            err.to_string(),
        ),
        Ok(Err(
            err @ (queries::audit::AuditQueryError::InvalidLimit
            | queries::audit::AuditQueryError::InvalidRange),
        )) => error_envelope(StatusCode::BAD_REQUEST, "invalid_query", err.to_string()),
        Ok(Err(err)) => error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "audit_unavailable",
            err.to_string(),
        ),
        Err(_) => error_envelope(
            StatusCode::INTERNAL_SERVER_ERROR,
            "audit_unavailable",
            "audit query worker failed",
        ),
    }
}

async fn get_request_events(
    State(state): State<Arc<AppState>>,
    Path((tenant_id, record_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let scope_tenant = query_scope_header(&headers).map(str::to_string);
    if scope_tenant.as_deref() != Some(tenant_id.as_str()) {
        return error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_tenant_scope",
            "request event query requires matching X-iDoris-Tenant",
        );
    }
    let Some(event_log) = state.event_log.clone() else {
        return event_log_query_unavailable_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        queries::event_log::query_request_events(
            &event_log,
            &tenant_id,
            scope_tenant.as_deref(),
            &record_id,
        )
    })
    .await;
    match result {
        Ok(Ok(events)) => Json(events).into_response(),
        Ok(Err(
            err @ (queries::event_log::RequestEventsQueryError::ScopeRequired
            | queries::event_log::RequestEventsQueryError::ScopeMismatch),
        )) => error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_tenant_scope",
            err.to_string(),
        ),
        Ok(Err(queries::event_log::RequestEventsQueryError::InvalidRecordId)) => error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_record_id",
            "record_id is invalid",
        ),
        Ok(Err(queries::event_log::RequestEventsQueryError::NotFound)) => error_envelope(
            StatusCode::NOT_FOUND,
            "request_not_found",
            "request record was not found",
        ),
        Ok(Err(queries::event_log::RequestEventsQueryError::EventLog(_))) | Err(_) => {
            event_log_query_unavailable_response()
        }
    }
}

async fn get_tenant_budget(
    State(state): State<Arc<AppState>>,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let scope_tenant = query_scope_header(&headers).map(str::to_string);
    let Some(ledger) = state.budget_ledger.clone() else {
        return error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "budget_unavailable",
            "tenant budget storage is not configured",
        );
    };
    let result = tokio::task::spawn_blocking(move || {
        queries::budget::query_budget(&ledger, &tenant_id, scope_tenant.as_deref())
    })
    .await;
    match result {
        Ok(Ok(view)) => Json(view).into_response(),
        Ok(Err(
            err @ (queries::budget::BudgetQueryError::ScopeRequired
            | queries::budget::BudgetQueryError::ScopeMismatch),
        )) => error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_tenant_scope",
            err.to_string(),
        ),
        Ok(Err(queries::budget::BudgetQueryError::Budget(
            idoris_tenancy::budget::BudgetError::TenantNotConfigured { tenant_id },
        ))) => error_envelope(
            StatusCode::NOT_FOUND,
            "tenant_not_found",
            format!("tenant {tenant_id:?} is not configured"),
        ),
        Ok(Err(err)) => error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "budget_unavailable",
            err.to_string(),
        ),
        Err(_) => error_envelope(
            StatusCode::INTERNAL_SERVER_ERROR,
            "budget_unavailable",
            "budget query worker failed",
        ),
    }
}

fn query_scope_header(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all("x-idoris-tenant").iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn session_affinity_key(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(HEADER_SESSION)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

async fn get_capabilities(State(state): State<Arc<AppState>>) -> Response {
    let Some(provider) = state.capabilities.as_ref() else {
        return error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "capabilities_unavailable",
            "capacity provider is not configured",
        );
    };
    match provider.snapshot().await {
        Ok(entries) => Json(entries).into_response(),
        Err(_) => error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "capabilities_unavailable",
            "capacity snapshot is unavailable",
        ),
    }
}

/// `GET /v1/models` (interface spec — `owned_by` is each card's
/// `provider.id`, matching `server.ts`). Delegates to [`models::list_models`];
/// authentication failures surface as structured upstream errors.
async fn list_models(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    // 此刻没在服务的托管卡不探测（接口规范 §2.7.6，勘误六、勘误十）：它的引擎没起来、被停下了、在重启，或者那个端口上的东西没有
    // 通过属主校验、不能给它发 key；探测只会得到错误（一个 401 就会把整个列表变成 502）。别的卡照常列出。
    // 每次请求读此刻的状态，不用完整的 Router 创建时拍下的名单（IDORIS-CORE S6，G1）。
    // 每张卡被准入时的引擎代际**先于**挑选这批卡的状态检查读（Codex 终审 M6）：逐卡请求发出前，端点被停了或者换了代就不发。
    let admitted: models::AdmittedGenerations = state
        .cards
        .iter()
        .filter_map(|card| {
            models::admission_generation(card)
                .map(|generation| (card.provider.id.clone(), generation))
        })
        .collect();
    let cards: Vec<idoris_contracts::ComponentCard> = state
        .cards
        .iter()
        .filter(|card| state.health_state.failure_of_card(card).is_none())
        .cloned()
        .collect();
    match models::list_models_with_subscriptions_admitted(
        &state.http_client,
        &cards,
        &admitted,
        &state.models_health,
        &state.subscriptions,
        state.remote_kill_switch.load(Ordering::SeqCst),
    )
    .await
    {
        Ok(models) => Json(models).into_response(),
        Err(models::ModelsError::UpstreamAuthenticationFailed { locality, .. }) => {
            let mut response = error_envelope_with_reason(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                "upstream_authentication_failed",
                "Model discovery authentication failed; set IDORIS_OMLX_API_KEY or auth.api_key in ~/.omlx/settings.json (no retry)",
            );
            response.headers_mut().insert(
                HEADER_SERVED_LOCALITY,
                HeaderValue::from_static(locality_str(locality)),
            );
            response
        }
    }
}

async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    // O(1)：只读后台探测器写好的快照，不做任何上游 I/O（Agent24 对 `/health` 有 2 秒超时，连续 3 次超时判卡死）。
    let view = state.health_state.view();
    Json(HealthResponse {
        status: "ok",
        service: "idoris",
        version: env!("CARGO_PKG_VERSION").to_string(),
        contract_version: idoris_contracts::CONTRACT_VERSION,
        instance_id: state.instance_id.clone(),
        components: state.cards.len(),
        dev_no_key_enabled: state.dev_no_key_enabled,
        phase: view.phase.as_str(),
        ready: view.ready,
        started_at_ms: view.started_at_ms,
        registered: view.registered,
        upstreams: view.upstreams,
        daily_unbound_reason: state.daily_unbound_reason.clone(),
    })
}

/// Every unmatched route/method combination (interface spec's routes are
/// exhaustively wired below; there is no separate "known but not
/// implemented yet" tier). Mirrors `packages/router/src/server.ts`'s own
/// catch-all exactly: `json(res, 404, { error: { type: "not_found" } })` —
/// plain `404`, no `rule_id`/`reason_code`/`evidence`/`remediation` fields
/// (`conformance/tests/response-headers.test.ts` locks `404` for an unknown
/// path). This used to be a Rust-only `501 not_implemented` placeholder for
/// routes the R1 skeleton hadn't ported yet; every route the TS reference
/// actually has is now wired (R2-G), so the only thing left to fall through
/// to this handler is genuinely "no such route", same as TS.
async fn not_found() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": { "type": "not_found" } })),
    )
        .into_response()
}

/// The unified error envelope from the interface spec §3.11:
/// `{error: {type, rule_id, reason_code, evidence, remediation}}`.
/// `reason_code` mirrors `error_type` here — this crate doesn't yet have a
/// richer machine-readable code distinct from the `type` value itself, and
/// `rule_id`/`evidence` stay `null` until a rule engine produces them.
fn error_envelope(
    status: StatusCode,
    error_type: &'static str,
    remediation: impl Into<String>,
) -> Response {
    error_envelope_with_reason(status, error_type, error_type, remediation)
}

/// As [`error_envelope`], but with a `reason_code` distinct from `type` —
/// for a local backend failure, `type` stays the spec-level
/// `local_only_unavailable` while `reason_code` carries the backend's own
/// more granular [`BackendError::reason_code`] (e.g. `model_not_found`,
/// `oom`) for diagnostics.
fn error_envelope_with_reason(
    status: StatusCode,
    error_type: &'static str,
    reason_code: &str,
    remediation: impl Into<String>,
) -> Response {
    let body = json!({
        "error": {
            "type": error_type,
            "rule_id": null,
            "reason_code": reason_code,
            "evidence": null,
            "remediation": remediation.into(),
        }
    });
    (status, Json(body)).into_response()
}

impl IntoResponse for ProfileError {
    fn into_response(self) -> Response {
        error_envelope(self.status, self.error_type, self.message)
    }
}

/// Request body `messages` → backend [`ChatMessage`]s — only entries whose
/// `role`/`content` are both strings are kept, matching `server.ts`'s
/// `toMessages` (malformed entries are silently dropped, not a 400).
fn extract_messages(object: &serde_json::Map<String, serde_json::Value>) -> Vec<ChatMessage> {
    let Some(raw) = object.get("messages").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    raw.iter()
        .filter_map(|item| {
            let role = item.get("role")?.as_str()?.to_string();
            let content = item.get("content")?.as_str()?.to_string();
            Some(ChatMessage { role, content })
        })
        .collect()
}

/// Very rough token estimate (`ceil(UTF-16 code units / 4)`), matching the same
/// order-of-magnitude heuristic `packages/adapters/subscription/relay.ts`
/// uses for its own OpenAI-shaped response — a real per-model tokenizer
/// isn't wired in at this layer. Purely informational (`usage` in the
/// response body); no billing decision reads this.
fn rough_token_estimate(text: &str) -> u64 {
    if text.is_empty() {
        0
    } else {
        (text.encode_utf16().count() as u64).div_ceil(4).max(1)
    }
}

/// Builds an OpenAI `chat.completion`-shaped body, mirroring
/// `openAIChatCompletion` (`packages/adapters/subscription/relay.ts`).
/// The returned model is the backend's resolved identity, never the caller's
/// alias or requested value.
fn openai_chat_completion(
    content: &str,
    served_model: &str,
    prompt: &str,
) -> (serde_json::Value, u64, u64) {
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let prompt_tokens = rough_token_estimate(prompt);
    let completion_tokens = rough_token_estimate(content);
    let body = json!({
        "id": format!("chatcmpl-idoris-{}", Uuid::new_v4()),
        "object": "chat.completion",
        "created": created,
        "model": served_model,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens,
        },
    });
    (body, prompt_tokens, completion_tokens)
}

/// Sets `X-iDoris-Served-Locality` (always, once a candidate is chosen —
/// interface spec §3.12) plus best-effort `X-iDoris-Reason`/`X-iDoris-Degraded`
/// (observability, not yet a formal wire contract) on `response`.
fn apply_decision_headers(response: &mut Response, outcome: &dispatch::ChatOutcome) {
    apply_selected_headers(response, outcome.served_locality, &outcome.decision);
}

/// [`apply_decision_headers`] for callers that have a selected candidate but no [`dispatch::ChatOutcome`]
/// (`POST /v1/models/warmup`).
fn apply_selected_headers(
    response: &mut Response,
    served_locality: idoris_contracts::provider::Locality,
    decision: &idoris_policy::Decision,
) {
    let headers = response.headers_mut();
    if let Ok(v) = HeaderValue::from_str(locality_str(served_locality)) {
        headers.insert(HEADER_SERVED_LOCALITY, v);
    }
    let reason = reason_header_value(&decision.reason_codes);
    if !reason.is_empty()
        && let Ok(v) = HeaderValue::from_str(&reason)
    {
        headers.insert(HEADER_REASON, v);
    }
    if decision.is_degraded() {
        headers.insert(HEADER_DEGRADED, HeaderValue::from_static("true"));
    }
}

fn locality_str(locality: idoris_contracts::provider::Locality) -> &'static str {
    match locality {
        idoris_contracts::provider::Locality::Loopback => "loopback",
        idoris_contracts::provider::Locality::Lan => "lan",
        idoris_contracts::provider::Locality::Remote => "remote",
    }
}

/// A local backend failure after a candidate was already chosen: per R2-D
/// task 3, this always surfaces as 503 `local_only_unavailable` (the
/// spec-level outcome from the caller's point of view is indistinguishable
/// from "no usable local candidate"), carrying the backend's own
/// `reason_code()` for diagnostics and — critically — still setting
/// `X-iDoris-Served-Locality`, since a candidate genuinely was selected.
fn backend_error_response(err: &BackendError, outcome: &dispatch::ChatOutcome) -> Response {
    let mut response = backend_error_body(err);
    apply_decision_headers(&mut response, outcome);
    response
}

/// [`backend_error_response`] without the decision headers (`PUT /admin/api/v1/roles/{role}` has no selected candidate).
fn backend_error_body(err: &BackendError) -> Response {
    // Same status as every other lifecycle admission refusal, but a distinct
    // type so the caller knows to ask the user instead of giving up.
    if matches!(err, BackendError::HeadroomConfirmationRequired { .. }) {
        return error_envelope_with_reason(
            StatusCode::SERVICE_UNAVAILABLE,
            "headroom_confirmation_required",
            err.reason_code(),
            "This request needs the reserved memory headroom. Ask the user to confirm, \
             then retry it with the header `X-iDoris-Headroom-Breach: confirmed`.",
        );
    }
    error_envelope_with_reason(
        StatusCode::SERVICE_UNAVAILABLE,
        "local_only_unavailable",
        err.reason_code(),
        err.to_string(),
    )
}

/// A budget-ledger failure gating a selected candidate.
/// `BudgetError::Exceeded` is the one genuine spend decision — 402
/// `budget_exceeded` with `Budget402Body`'s fields folded in (contract-
/// tenancy §4's "结构化" requirement). Every other variant is a setup/
/// defensive gap, not expected against a correctly configured ledger, so
/// it maps to a generic 500. `X-iDoris-Served-Locality` is still set.
fn budget_error_response(err: &BudgetError, outcome: &dispatch::ChatOutcome) -> Response {
    let mut response = match err.to_402_body() {
        Some(body) => {
            #[allow(clippy::unwrap_used)] // Budget402Body's fields all serialize infallibly
            let mut value = serde_json::to_value(body).unwrap();
            if let Some(obj) = value.as_object_mut() {
                obj.insert("type".to_string(), json!(BUDGET_EXCEEDED_REASON_CODE));
                obj.insert("rule_id".to_string(), json!(null));
                obj.insert("evidence".to_string(), json!(null));
                obj.insert("remediation".to_string(), json!(err.to_string()));
            }
            (
                StatusCode::PAYMENT_REQUIRED,
                Json(json!({ "error": value })),
            )
                .into_response()
        }
        None => error_envelope_with_reason(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "budget_ledger_error",
            err.to_string(),
        ),
    };
    apply_decision_headers(&mut response, outcome);
    response
}

/// Per-request override for `POST /v1/chat/completions` only: exactly one
/// header value, exactly `confirmed` (ASCII case-insensitive). Anything else
/// counts as absent; nothing is remembered between requests.
fn headroom_breach_confirmed(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(HEADER_HEADROOM_BREACH).iter();
    matches!(
        (values.next(), values.next()),
        (Some(value), None) if value.as_bytes().eq_ignore_ascii_case(b"confirmed")
    )
}

/// 路由到了一个此刻没在服务的托管引擎（降级放行时就没起来的，或者运行期失败、被 Admin 停下、重启中、端口换了主人的；接口规范
/// §2.7.6 勘误六、勘误十）：不碰引擎，直接 503 `local_only_unavailable`（和别的本地失败同一个 `type`），原因码是该上游在
/// `/health` 里的 `reason`（`engine_not_found`、`budget_zero`、`crash_loop`、`port_in_use`……都是已有的原因码，不新增错误码）；
/// 没有稳定原因码的失败（例如模型目录取不到、被停下、重启中）沿用这条路径上已有的 `supervisor_unavailable`。这张卡不是
/// 没在服务的托管卡时返回 `None`。
///
/// **每个请求读此刻的状态**（[`readiness::HealthState::managed_failure`]），不用完整的 Router 创建时拍下的名单：名单在引擎
/// 运行期失败之后就是错的（请求还会发给已经换了主人的端口）。这一步在选定候选之后、转发之前：resident 的托管卡也走这里，所以
/// **请求不会发给一个没有通过属主校验、被停下、或者根本没起来的端口**。
fn managed_unavailable_response(
    state: &AppState,
    selected: &dispatch::Selected,
) -> Option<Response> {
    // 共用这个引擎的卡（伴生卡）继承它的失败：见 [`readiness::HealthState::failure_of_card`]。
    let failure = state.health_state.failure_of_card(&selected.card)?;
    let reason_code = failure
        .reason
        .map_or("supervisor_unavailable", readiness::UpstreamReason::as_str);
    let mut response = error_envelope_with_reason(
        StatusCode::SERVICE_UNAVAILABLE,
        "local_only_unavailable",
        reason_code,
        format!(
            "the managed {} engine behind \"{}\" is {} and does not serve requests now",
            failure.engine_kind,
            selected.card.provider.id,
            failure.state.as_str()
        ),
    );
    // 候选已经选定：和别的本地失败一样带上 served-locality 与 reason 头。
    if let Ok(value) = HeaderValue::from_str(locality_str(selected.served_locality)) {
        response.headers_mut().insert(HEADER_SERVED_LOCALITY, value);
    }
    let reason = reason_header_value(&selected.decision.reason_codes);
    if !reason.is_empty()
        && let Ok(value) = HeaderValue::from_str(&reason)
    {
        response.headers_mut().insert(HEADER_REASON, value);
    }
    Some(response)
}

fn dispatch_failure_response(
    failure: &DispatchFailure,
    outcome: &dispatch::ChatOutcome,
) -> Response {
    match failure {
        DispatchFailure::Backend(err) => backend_error_response(err, outcome),
        DispatchFailure::Budget(err) => budget_error_response(err, outcome),
    }
}

fn rejection_response(rejection: Rejection) -> Response {
    error_envelope(
        StatusCode::from_u16(rejection.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        rejection.error_type(),
        format!("{rejection:?}"),
    )
}

fn virtual_key_unauthorized_response() -> Response {
    error_envelope_with_reason(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "VIRTUAL_KEY_UNAUTHORIZED",
        "virtual key authentication failed",
    )
}

fn virtual_key_scope_response(error: auth::VirtualKeyScopeError) -> Response {
    error_envelope_with_reason(
        StatusCode::FORBIDDEN,
        "policy_violation",
        error.reason_code(),
        "virtual key scope forbids this request",
    )
}

fn dev_no_key_scope_response() -> Response {
    error_envelope_with_reason(
        StatusCode::FORBIDDEN,
        "policy_violation",
        "DEV_NO_KEY_SCOPE_FORBIDDEN",
        "developer no-key mode permits only free loopback local_only requests",
    )
}

fn correlation_error_response(error: correlation::CorrelationError) -> Response {
    error_envelope_with_reason(
        StatusCode::BAD_REQUEST,
        "invalid_correlation_header",
        error.reason_code(),
        "invalid correlation header",
    )
}

fn event_log_unavailable_response() -> Response {
    error_envelope_with_reason(
        StatusCode::SERVICE_UNAVAILABLE,
        "event_log_unavailable",
        "EVENT_LOG_APPEND_UNAVAILABLE",
        "event log unavailable",
    )
}

fn event_log_query_unavailable_response() -> Response {
    error_envelope_with_reason(
        StatusCode::SERVICE_UNAVAILABLE,
        "event_log_unavailable",
        "EVENT_LOG_QUERY_UNAVAILABLE",
        "event log unavailable",
    )
}

async fn run_event_log_write<F>(write: F) -> Result<(), ()>
where
    F: FnOnce() -> Result<(), idoris_tenancy::event_log::EventLogError> + Send + 'static,
{
    tokio::task::spawn_blocking(write)
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn append_request_received(
    store: Arc<idoris_tenancy::event_log::EventLogStore>,
    tenant_id: String,
    record_id: String,
    request_id: String,
    correlation: &correlation::RequestCorrelation,
) -> Result<(), ()> {
    let ts_utc_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .ok_or(())?;
    let event = idoris_tenancy::event_log::NewEvent {
        event_id: Uuid::new_v4().to_string(),
        tenant_id: tenant_id.clone(),
        record_id,
        event_type: idoris_tenancy::event_log::EventType::RequestReceived,
        ts_utc_ms,
        request_id: Some(request_id),
        session_id: correlation.session_id.clone(),
        trace_id: correlation.trace_id.clone(),
        parent_id: correlation.parent_id.clone(),
        origin_record_id: None,
        metadata: Default::default(),
    };
    run_event_log_write(move || store.append(Some(&tenant_id), &event).map(|_| ())).await
}

async fn append_profiled(
    store: Arc<idoris_tenancy::event_log::EventLogStore>,
    tenant_id: String,
    record_id: String,
    correlation: &correlation::RequestCorrelation,
    parsed: &ParsedProfile,
) -> Result<(), ()> {
    let privacy = match parsed
        .task
        .privacy
        .unwrap_or(idoris_contracts::common::PrivacyClass::LocalOnly)
    {
        idoris_contracts::common::PrivacyClass::LocalOnly => "local_only",
        idoris_contracts::common::PrivacyClass::Any => "any",
    };
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("privacy".to_string(), json!(privacy));
    if let Some(intent) = parsed.task.intent.as_deref() {
        metadata.insert("intent".to_string(), json!(intent));
    }
    let ts_utc_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .ok_or(())?;
    let event = idoris_tenancy::event_log::NewEvent {
        event_id: Uuid::new_v4().to_string(),
        tenant_id: tenant_id.clone(),
        record_id,
        event_type: idoris_tenancy::event_log::EventType::Profiled,
        ts_utc_ms,
        request_id: None,
        session_id: correlation.session_id.clone(),
        trace_id: correlation.trace_id.clone(),
        parent_id: correlation.parent_id.clone(),
        origin_record_id: None,
        metadata,
    };
    run_event_log_write(move || store.append(Some(&tenant_id), &event).map(|_| ())).await
}

fn event_reason_code(reason: &idoris_policy::ReasonCode) -> String {
    match reason {
        idoris_policy::ReasonCode::PrivacyLoopbackOnly => "privacy_loopback_only".to_string(),
        idoris_policy::ReasonCode::PrivacyTightenedByContent => {
            "privacy_tightened_by_content".to_string()
        }
        idoris_policy::ReasonCode::RoleMatched(role) => {
            format!("role_matched:{}", role.as_str())
        }
        idoris_policy::ReasonCode::RoleFallbackCapabilityOnly => {
            "role_fallback_capability_only".to_string()
        }
        idoris_policy::ReasonCode::PriceUnknownExcluded => "price_unknown_excluded".to_string(),
        idoris_policy::ReasonCode::BudgetWithinLimit => "budget_within_limit".to_string(),
        idoris_policy::ReasonCode::BudgetNoTenantContext => "budget_no_tenant_context".to_string(),
        idoris_policy::ReasonCode::BudgetFallbackToFreeCandidate => {
            "budget_fallback_to_free_candidate".to_string()
        }
        idoris_policy::ReasonCode::AdmissionReady => "admission_ready".to_string(),
        idoris_policy::ReasonCode::AdmissionRequiresEviction => {
            "admission_requires_eviction".to_string()
        }
    }
}

async fn append_decided(
    store: Arc<idoris_tenancy::event_log::EventLogStore>,
    tenant_id: String,
    record_id: String,
    correlation: &correlation::RequestCorrelation,
    route: &routing_policy::RouteDecision,
    selected: Option<&Selected>,
    rejection_reason: Option<&str>,
) -> Result<(), ()> {
    let mut metadata = std::collections::BTreeMap::new();
    let rule_id = match route.matched_rule {
        routing_policy::MatchedRule::Rule(index) => format!("rule:{index}"),
        routing_policy::MatchedRule::Default => "default".to_string(),
    };
    metadata.insert("rule_id".to_string(), json!(rule_id));
    match selected {
        Some(selected) => {
            metadata.insert("status".to_string(), json!("selected"));
            metadata.insert(
                "provider_id".to_string(),
                json!(selected.card.provider.id.as_str()),
            );
            metadata.insert("tier".to_string(), json!(selected.card.provider.tier));
            metadata.insert(
                "served_locality".to_string(),
                json!(selected.served_locality),
            );
            metadata.insert(
                "degraded".to_string(),
                json!(selected.decision.is_degraded()),
            );
            if !selected.decision.reason_codes.is_empty() {
                let reason_codes = selected
                    .decision
                    .reason_codes
                    .iter()
                    .map(event_reason_code)
                    .collect::<Vec<_>>();
                metadata.insert("reason_codes".to_string(), json!(reason_codes));
            }
        }
        None => {
            metadata.insert("status".to_string(), json!("rejected"));
            metadata.insert(
                "reason".to_string(),
                json!(rejection_reason.unwrap_or("no_candidate")),
            );
        }
    }
    let ts_utc_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .ok_or(())?;
    let event = idoris_tenancy::event_log::NewEvent {
        event_id: Uuid::new_v4().to_string(),
        tenant_id: tenant_id.clone(),
        record_id,
        event_type: idoris_tenancy::event_log::EventType::Decided,
        ts_utc_ms,
        request_id: None,
        session_id: correlation.session_id.clone(),
        trace_id: correlation.trace_id.clone(),
        parent_id: correlation.parent_id.clone(),
        origin_record_id: None,
        metadata,
    };
    run_event_log_write(move || store.append(Some(&tenant_id), &event).map(|_| ())).await
}

#[derive(Clone)]
pub(crate) struct BudgetReservedEventContext {
    event_log: Arc<idoris_tenancy::event_log::EventLogStore>,
    tenant_id: String,
    record_id: String,
    correlation: correlation::RequestCorrelation,
}

pub(crate) async fn append_budget_reserved(
    context: &BudgetReservedEventContext,
    selected: &Selected,
) -> Result<(), ()> {
    if !budget::is_paid(Some(selected.estimated_cost_minor)) {
        return Ok(());
    }
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert(
        "reserved_minor".to_string(),
        json!(selected.estimated_cost_minor),
    );
    metadata.insert(
        "provider_id".to_string(),
        json!(selected.card.provider.id.as_str()),
    );
    let ts_utc_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .ok_or(())?;
    let event = idoris_tenancy::event_log::NewEvent {
        event_id: Uuid::new_v4().to_string(),
        tenant_id: context.tenant_id.clone(),
        record_id: context.record_id.clone(),
        event_type: idoris_tenancy::event_log::EventType::BudgetReserved,
        ts_utc_ms,
        request_id: None,
        session_id: context.correlation.session_id.clone(),
        trace_id: context.correlation.trace_id.clone(),
        parent_id: context.correlation.parent_id.clone(),
        origin_record_id: None,
        metadata,
    };
    let store = context.event_log.clone();
    let tenant_id = context.tenant_id.clone();
    run_event_log_write(move || store.append(Some(&tenant_id), &event).map(|_| ())).await
}

#[derive(Clone)]
pub(crate) struct DispatchedEventContext {
    event_log: Arc<idoris_tenancy::event_log::EventLogStore>,
    tenant_id: String,
    record_id: String,
    correlation: correlation::RequestCorrelation,
}

/// Persist the proxy-side dispatch-attempt fact.
///
/// `dispatched` means the router passed every knowable local/preflight gate
/// and durably committed to the first real upstream send attempt. It does NOT
/// prove TCP connected, request bytes reached the peer, or upstream execution
/// occurred; an exhausted connect failure may therefore still finish as
/// `ExecutionDisposition::NotExecuted` after this event exists.
pub(crate) async fn append_dispatched(
    context: &DispatchedEventContext,
    selected: &Selected,
) -> Result<(), ()> {
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("status".to_string(), json!("attempted"));
    metadata.insert(
        "provider_id".to_string(),
        json!(selected.card.provider.id.as_str()),
    );
    metadata.insert(
        "served_locality".to_string(),
        json!(selected.served_locality),
    );
    let ts_utc_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .ok_or(())?;
    let event = idoris_tenancy::event_log::NewEvent {
        event_id: Uuid::new_v4().to_string(),
        tenant_id: context.tenant_id.clone(),
        record_id: context.record_id.clone(),
        event_type: idoris_tenancy::event_log::EventType::Dispatched,
        ts_utc_ms,
        request_id: None,
        session_id: context.correlation.session_id.clone(),
        trace_id: context.correlation.trace_id.clone(),
        parent_id: context.correlation.parent_id.clone(),
        origin_record_id: None,
        metadata,
    };
    let store = context.event_log.clone();
    let tenant_id = context.tenant_id.clone();
    run_event_log_write(move || store.append(Some(&tenant_id), &event).map(|_| ())).await
}

#[derive(Clone)]
pub(crate) struct CompletedEventContext {
    event_log: Arc<idoris_tenancy::event_log::EventLogStore>,
    tenant_id: String,
    record_id: String,
    correlation: correlation::RequestCorrelation,
}

pub(crate) async fn append_completed(
    context: &CompletedEventContext,
    selected: &Selected,
    status: &'static str,
) -> Result<(), ()> {
    append_completed_fields(
        context,
        selected.card.provider.id.as_str(),
        selected.served_locality,
        status,
        None,
    )
    .await
}

pub(crate) async fn append_completed_with_usage(
    context: &CompletedEventContext,
    selected: &Selected,
    status: &'static str,
    tokens_in: u64,
    tokens_out: u64,
) -> Result<(), ()> {
    append_completed_fields(
        context,
        selected.card.provider.id.as_str(),
        selected.served_locality,
        status,
        Some((tokens_in, tokens_out)),
    )
    .await
}

async fn append_completed_fields(
    context: &CompletedEventContext,
    provider_id: &str,
    served_locality: idoris_contracts::provider::Locality,
    status: &'static str,
    usage: Option<(u64, u64)>,
) -> Result<(), ()> {
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("status".to_string(), json!(status));
    metadata.insert("provider_id".to_string(), json!(provider_id));
    metadata.insert("served_locality".to_string(), json!(served_locality));
    if let Some((tokens_in, tokens_out)) = usage {
        metadata.insert("tokens_in".to_string(), json!(tokens_in));
        metadata.insert("tokens_out".to_string(), json!(tokens_out));
        metadata.insert("token_estimator".to_string(), json!("conservative"));
    }
    let ts_utc_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .ok_or(())?;
    let event = idoris_tenancy::event_log::NewEvent {
        event_id: Uuid::new_v4().to_string(),
        tenant_id: context.tenant_id.clone(),
        record_id: context.record_id.clone(),
        event_type: idoris_tenancy::event_log::EventType::Completed,
        ts_utc_ms,
        request_id: None,
        session_id: context.correlation.session_id.clone(),
        trace_id: context.correlation.trace_id.clone(),
        parent_id: context.correlation.parent_id.clone(),
        origin_record_id: None,
        metadata,
    };
    let store = context.event_log.clone();
    let tenant_id = context.tenant_id.clone();
    run_event_log_write(move || store.append(Some(&tenant_id), &event).map(|_| ())).await
}

#[derive(Clone)]
pub(crate) struct BudgetSettledEventContext {
    event_log: Arc<idoris_tenancy::event_log::EventLogStore>,
    tenant_id: String,
    record_id: String,
    correlation: correlation::RequestCorrelation,
}

pub(crate) async fn append_budget_settled(
    context: &BudgetSettledEventContext,
    selected: &Selected,
    settled_minor: i64,
) -> Result<(), ()> {
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("settled_minor".to_string(), json!(settled_minor));
    metadata.insert(
        "provider_id".to_string(),
        json!(selected.card.provider.id.as_str()),
    );
    let ts_utc_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .ok_or(())?;
    let event = idoris_tenancy::event_log::NewEvent {
        event_id: Uuid::new_v4().to_string(),
        tenant_id: context.tenant_id.clone(),
        record_id: context.record_id.clone(),
        event_type: idoris_tenancy::event_log::EventType::BudgetSettled,
        ts_utc_ms,
        request_id: None,
        session_id: context.correlation.session_id.clone(),
        trace_id: context.correlation.trace_id.clone(),
        parent_id: context.correlation.parent_id.clone(),
        origin_record_id: None,
        metadata,
    };
    let store = context.event_log.clone();
    let tenant_id = context.tenant_id.clone();
    run_event_log_write(move || store.append(Some(&tenant_id), &event).map(|_| ())).await
}

/// `POST /v1/chat/completions`. Order (locked by conformance): non-JSON
/// body -> `invalid_json`; valid JSON that isn't an object -> `invalid_body`;
/// only then are control-plane headers parsed (see [`profile::parse_profile`]).
/// YAML tier policy constrains candidates before selection; privacy and intent
/// remain enforced by the policy pipeline. Resident `http_service` candidates
/// forward directly ([`chat_via_proxy`]); all others use
/// [`dispatch::dispatch_local`].
async fn chat_completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(RequestRecordId(record_id)): Extension<RequestRecordId>,
    Extension(lifecycle): Extension<connection::RequestLifecycle>,
    body: Bytes,
) -> Response {
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return error_envelope(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                "request body is not valid JSON",
            );
        }
    };
    let Some(object) = value.as_object() else {
        return error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body must be a JSON object",
        );
    };
    let model = object.get("model").and_then(|v| v.as_str());

    let parsed = match parse_profile(&headers, model, state.deploy_mode) {
        Ok(parsed) => parsed,
        Err(err) => return err.into_response(),
    };
    let correlation = match correlation::parse(&headers) {
        Ok(context) => context,
        Err(error) => return correlation_error_response(error),
    };
    let authorization_present = headers.contains_key(axum::http::header::AUTHORIZATION);
    let dev_no_key_request = state.dev_no_key_enabled && !authorization_present;
    // The id of the virtual key that authenticated this request (S1): the budget records the
    // reservation under it instead of a placeholder. `None` = no virtual key was involved.
    let mut budget_key_id: Option<String> = None;
    if dev_no_key_request {
        if parsed.task.privacy.unwrap_or(PrivacyClass::LocalOnly) != PrivacyClass::LocalOnly {
            return dev_no_key_scope_response();
        }
    } else if let Some(authenticator) = &state.virtual_key_authenticator {
        let identity = match authenticator.authenticate(&headers).await {
            Ok(identity) => identity,
            Err(_) => return virtual_key_unauthorized_response(),
        };
        if let Err(error) = auth::enforce_scope(&identity, &parsed) {
            return virtual_key_scope_response(error);
        }
        budget_key_id = Some(identity.key_id);
    } else if state.dev_no_key_enabled && authorization_present {
        return virtual_key_unauthorized_response();
    }
    let completion_reservation = match budget::completion_reservation_tokens(&value) {
        Ok(completion) => completion,
        Err("n") => {
            return error_envelope(
                StatusCode::BAD_REQUEST,
                "unsupported_completion_count",
                "n must be the integer 1 or null; multiple completions are not supported",
            );
        }
        Err(field) => {
            return error_envelope(
                StatusCode::BAD_REQUEST,
                "invalid_completion_cap",
                format!("{field} must be an integer between 0 and 9007199254740992"),
            );
        }
    };

    let event_request_id = event_request_id(header_text(&headers, HEADER_REQUEST_ID), &record_id);
    let event_context = if let Some(event_log) = state.event_log.clone() {
        let tenant_id = match state.deploy_mode {
            idoris_contracts::DeployMode::Personal => budget::PERSONAL_TENANT_ID.to_string(),
            idoris_contracts::DeployMode::Tenant => match parsed.tenant_id.clone() {
                Some(tenant_id) => tenant_id,
                None => return event_log_unavailable_response(),
            },
        };
        if append_request_received(
            event_log.clone(),
            tenant_id.clone(),
            record_id.clone(),
            event_request_id,
            &correlation,
        )
        .await
        .is_err()
        {
            return event_log_unavailable_response();
        }
        Some((event_log, tenant_id))
    } else {
        None
    };

    // INSPECTED: after the key scope admitted the declared privacy, before
    // profiling, routing policy, or a remote intent detector can see `any`.
    let mut parsed = parsed;
    let egress::Admitted {
        body: value,
        inspection,
        mut egress,
    } = egress::admit(
        &state,
        &headers,
        &mut parsed,
        &record_id,
        egress::Wire::OpenAi,
        idoris_policy::Role::Daily,
        value,
        body.len(),
    )
    .await;
    let response = chat_admitted(
        &state,
        &headers,
        &record_id,
        &lifecycle,
        ChatCaller {
            dev_no_key: dev_no_key_request,
            budget_key_id,
            completion_reservation,
            events: event_context,
            correlation,
        },
        parsed,
        value,
        inspection,
        egress.as_mut(),
    )
    .await;
    egress::finish(egress, response).await
}

/// What [`chat_completions`] settled about the caller before inspecting the body.
struct ChatCaller {
    dev_no_key: bool,
    budget_key_id: Option<String>,
    completion_reservation: u64,
    events: Option<(Arc<idoris_tenancy::event_log::EventLogStore>, String)>,
    correlation: correlation::RequestCorrelation,
}

/// The rest of [`chat_completions`]: sees only the body [`egress::admit`] let through.
#[allow(clippy::too_many_arguments)]
async fn chat_admitted(
    state: &AppState,
    headers: &HeaderMap,
    record_id: &str,
    lifecycle: &connection::RequestLifecycle,
    caller: ChatCaller,
    mut parsed: ParsedProfile,
    mut value: serde_json::Value,
    inspection: inspect::Inspection,
    mut egress: Option<&mut egress::Egress>,
) -> Response {
    let ChatCaller {
        dev_no_key: dev_no_key_request,
        budget_key_id,
        completion_reservation,
        events: event_context,
        correlation,
    } = caller;
    if let Some((event_log, tenant_id)) = event_context.as_ref()
        && inspect::append_inspected(
            event_log.clone(),
            tenant_id.clone(),
            record_id.to_string(),
            &correlation,
            &inspection,
        )
        .await
        .is_err()
    {
        return event_log_unavailable_response();
    }
    parsed.task.privacy = Some(inspection.effective);
    let affinity_key = session_affinity_key(headers);

    let messages = value.as_object().map(extract_messages).unwrap_or_default();
    let mut parsed = intent::resolve_profile(parsed, &messages).await;
    if let Some((event_log, tenant_id)) = event_context.as_ref()
        && append_profiled(
            event_log.clone(),
            tenant_id.clone(),
            record_id.to_string(),
            &correlation,
            &parsed,
        )
        .await
        .is_err()
    {
        return event_log_unavailable_response();
    }
    let budget_event_context =
        event_context
            .as_ref()
            .map(|(event_log, tenant_id)| BudgetReservedEventContext {
                event_log: event_log.clone(),
                tenant_id: tenant_id.clone(),
                record_id: record_id.to_string(),
                correlation: correlation.clone(),
            });
    let dispatched_event_context =
        event_context
            .as_ref()
            .map(|(event_log, tenant_id)| DispatchedEventContext {
                event_log: event_log.clone(),
                tenant_id: tenant_id.clone(),
                record_id: record_id.to_string(),
                correlation: correlation.clone(),
            });
    let completed_event_context =
        event_context
            .as_ref()
            .map(|(event_log, tenant_id)| CompletedEventContext {
                event_log: event_log.clone(),
                tenant_id: tenant_id.clone(),
                record_id: record_id.to_string(),
                correlation: correlation.clone(),
            });
    let budget_settled_event_context =
        event_context
            .as_ref()
            .map(|(event_log, tenant_id)| BudgetSettledEventContext {
                event_log: event_log.clone(),
                tenant_id: tenant_id.clone(),
                record_id: record_id.to_string(),
                correlation: correlation.clone(),
            });
    let prompt = messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let exit = egress::Exit {
        path: "/v1/chat/completions",
        request_id: headers
            .get(HEADER_REQUEST_ID)
            .and_then(|value| value.to_str().ok()),
        resident_only: false,
        settles_paid: value.get("stream").and_then(serde_json::Value::as_bool) != Some(true),
        completion_tokens: completion_reservation,
    };
    if let Some(egress) = egress.as_deref_mut() {
        egress.settle_named(state, &mut parsed, &mut value, &exit);
    }
    let egress = egress.as_deref();
    let Some(object) = value.as_object() else {
        return error_envelope(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body must be a JSON object",
        );
    };
    let model = object.get("model").and_then(|v| v.as_str());

    // Cloud tier (S7): `None` unless one is configured, in which case every hook below returns the local response
    // untouched. It is consulted only after the local path has already failed (see `cloud_tier`).
    let cloud_scope = cloud_tier::FallbackScope::new(cloud_tier::ScopeInputs {
        state,
        headers,
        body: &value,
        parsed: &parsed,
        pinned_local_by_content: inspection.tightened
            || inspection.killed
            || inspection.failed
            || inspection.uninspectable
            || egress.is_some_and(|egress| !egress.allows(cloud_tier::PROVIDER_ID)),
        content_tightened: inspection.tightened && !inspection.killed,
        prompt: &prompt,
        completion_tokens: completion_reservation,
        record_id,
        lifecycle,
        dev_no_key: dev_no_key_request,
        dispatched: dispatched_event_context.as_ref(),
        completed: completed_event_context.as_ref(),
        egress,
    });

    let mut policy_cards =
        dispatch::policy_cards(&state.role_bound_cards(), &state.routing_policy, &parsed);
    if policy_cards.cards.is_empty() {
        let reason = if policy_cards.route.fail_closed {
            "local_only_unavailable"
        } else {
            "no_candidate"
        };
        if let Some((event_log, tenant_id)) = event_context.as_ref()
            && append_decided(
                event_log.clone(),
                tenant_id.clone(),
                record_id.to_string(),
                &correlation,
                &policy_cards.route,
                None,
                Some(reason),
            )
            .await
            .is_err()
        {
            return event_log_unavailable_response();
        }
        let original = if policy_cards.route.fail_closed {
            rejection_response(idoris_policy::Rejection::LocalOnlyUnavailable)
        } else {
            error_envelope(
                StatusCode::SERVICE_UNAVAILABLE,
                "no_candidate",
                "no candidate matches routing policy",
            )
        };
        return cloud_tier::fallback(
            cloud_scope.as_ref(),
            cloud_tier::LocalFailure::NoCandidate,
            original,
        )
        .await;
    }

    if let Some(egress) = egress {
        egress.retain_candidates(&mut policy_cards.cards, &exit);
    }

    // Freeze one exact lifecycle-readiness view for every decision this
    // request performs. A session may prefer an already-Ready target only
    // after policy admission/cost ties; without a session, preserve the
    // pre-affinity selection order exactly.
    let ready_provider_ids = if affinity_key.is_some() {
        state
            .runtimes
            .exact_ready_providers(
                policy_cards
                    .cards
                    .iter()
                    .filter_map(|card| {
                        dispatch::backend_model_id(&parsed, model, card)
                            .ok()
                            .map(|target| (card.provider.id.clone(), target))
                    })
                    .collect(),
            )
            .await
    } else {
        std::collections::BTreeSet::new()
    };

    let mut blocked = state.proxy.blocked_cards(&policy_cards.cards);
    state.proxy.unmask_idempotent_bindings(
        &policy_cards.cards,
        &mut blocked,
        parsed.tenant_id.as_deref(),
        exit.request_id,
        exit.path,
    );
    let selection = dispatch::select_with_gate_fallback_and_completion(
        &policy_cards.cards,
        &parsed,
        &prompt,
        affinity_key,
        &ready_provider_ids,
        &blocked,
        completion_reservation,
        inspection.tightened && !inspection.killed,
        egress.and_then(egress::Egress::external_route),
    );
    let rejection_reason = match &selection {
        Ok(_) => None,
        Err(DispatchError::Rejection(rejection)) => Some(rejection.error_type()),
        Err(DispatchError::Internal(_)) => Some("internal_error"),
    };
    if let Some((event_log, tenant_id)) = event_context.as_ref()
        && append_decided(
            event_log.clone(),
            tenant_id.clone(),
            record_id.to_string(),
            &correlation,
            &policy_cards.route,
            selection.as_ref().ok(),
            rejection_reason,
        )
        .await
        .is_err()
    {
        return event_log_unavailable_response();
    }

    // R2-G: a Resident-mode http_service candidate (a generic
    // OpenAI-compatible backend, including a conformance fixture pointing
    // at a fake upstream) is forwarded directly -- never through the
    // Supervisor, which only makes sense for a real oMLX-shaped backend
    // with an explicit load/unload lifecycle. See dispatch::select's doc
    // for the accepted double-decide() tradeoff this branch makes.
    if let Ok(selected) = &selection {
        if dev_no_key_request
            && (selected.served_locality != idoris_contracts::provider::Locality::Loopback
                || selected.card.provider.cost.input_per_m != 0.0
                || selected.card.provider.cost.output_per_m != 0.0)
        {
            return dev_no_key_scope_response();
        }
        // A present model field must be a non-empty string before any
        // selected backend can execute. Keep selection first so the
        // established error still carries the selected locality/reasons.
        if object.contains_key("model") && model.is_none_or(str::is_empty) {
            let requested_model = model.unwrap_or("");
            let mut response = error_envelope_with_reason(
                StatusCode::BAD_REQUEST,
                "unsupported_field",
                "unsupported_model",
                format!(
                    "model '{requested_model}' must be a non-empty string or a supported idoris/<role> alias"
                ),
            );
            if let Ok(value) = HeaderValue::from_str(locality_str(selected.served_locality)) {
                response.headers_mut().insert(HEADER_SERVED_LOCALITY, value);
            }
            let reason = reason_header_value(&selected.decision.reason_codes);
            if !reason.is_empty()
                && let Ok(value) = HeaderValue::from_str(&reason)
            {
                response.headers_mut().insert(HEADER_REASON, value);
            }
            if selected.decision.is_degraded() {
                response
                    .headers_mut()
                    .insert(HEADER_DEGRADED, HeaderValue::from_static("true"));
            }
            return response;
        }
        // 这个请求是为哪一代引擎准入的：在状态门之前读（Codex 终审 H3），之后绑定到首次发送、流式首发与每一次重试（`chat_via_proxy` 一整条）。
        let admitted = models::admission_generation(&selected.card);
        // 选中了一个没有就绪的托管引擎（门控降级放行）：不碰引擎，503 带原因；和别的本地失败一样，云端兜底（如果配置了）
        // 照常有机会接手。
        if let Some(original) = managed_unavailable_response(state, selected) {
            let unavailable = BackendError::supervisor_unavailable();
            return cloud_tier::fallback(
                cloud_scope.as_ref(),
                cloud_tier::LocalFailure::Backend(&unavailable),
                original,
            )
            .await;
        }
        if selected.card.provider.id == idoris_policy::SUBSCRIPTION_PROVIDER_ID {
            let privacy = parsed
                .task
                .privacy
                .unwrap_or(idoris_contracts::common::PrivacyClass::LocalOnly);
            return match state
                .proxy
                .drive_external(
                    idoris_policy::SUBSCRIPTION_PROVIDER_ID,
                    idoris_policy::breaker::CredentialClass::OAuth,
                    || async {
                        let before = egress.map(|egress| egress.sending(&selected.card));
                        let result = subscription::dispatch::dispatch_selected(
                            selected,
                            privacy,
                            lifecycle.peer(),
                            &state.subscriptions,
                            messages.clone(),
                            lifecycle.cancellation_token(),
                        )
                        .await;
                        // Only a relay error comes from a CLI that was started.
                        if let (Some(egress), Some(before)) = (egress, before)
                            && !matches!(
                                result,
                                Ok(_)
                                    | Err(
                                        subscription::dispatch::SubscriptionDispatchError::Relay(_)
                                    )
                            )
                        {
                            egress.not_sent(before);
                        }
                        result
                    },
                    |result| {
                        use dispatch::ProviderOutcome;
                        use idoris_upstream::subscription::error::SubscriptionErrorCode::*;
                        use subscription::dispatch::SubscriptionDispatchError::*;
                        match result {
                            Ok(_) => ProviderOutcome::Success,
                            Err(Relay(error)) => match error.code() {
                                CliFailed | EmptyOutput | SpawnFailed | Timeout | CleanupFailed => {
                                    ProviderOutcome::Fault
                                }
                                Cancelled | OutputLimit => ProviderOutcome::Ignored,
                            },
                            Err(Source(_) | PrivacyForbidden | Runtime(_) | NotSubscription) => {
                                ProviderOutcome::Ignored
                            }
                        }
                    },
                )
                .await
            {
                Ok(chat) => subscription::response::success(
                    &chat,
                    &prompt,
                    record_id,
                    object
                        .get("stream")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                ),
                Err(subscription::dispatch::SubscriptionDispatchError::Source(error)) => {
                    subscription::response::source_rejection(error, record_id)
                }
                Err(subscription::dispatch::SubscriptionDispatchError::Relay(error)) => {
                    subscription::response::relay_failure(&error, record_id)
                }
                Err(subscription::dispatch::SubscriptionDispatchError::PrivacyForbidden) => {
                    rejection_response(idoris_policy::Rejection::LocalOnlyUnavailable)
                }
                Err(subscription::dispatch::SubscriptionDispatchError::Runtime(error)) => {
                    error_envelope_with_reason(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "subscription_runtime_unavailable",
                        "SUBSCRIPTION_RUNTIME_UNAVAILABLE",
                        error.to_string(),
                    )
                }
                Err(subscription::dispatch::SubscriptionDispatchError::NotSubscription) => {
                    error_envelope(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        "subscription dispatch boundary mismatch",
                    )
                }
            };
        }
        if dispatch::is_resident_http_service(&selected.card) {
            let upstream_body = match bound_http_body(&parsed, &value, &selected.card) {
                Ok(body) => body,
                Err(error) => return model_resolution_error(error),
            };
            return idoris_backend::generation::scoped(
                admitted,
                chat_via_proxy(
                    state,
                    selected,
                    headers,
                    &parsed,
                    &upstream_body,
                    record_id,
                    ProxyEventContexts {
                        budget_reserved: budget_event_context.as_ref(),
                        dispatched: dispatched_event_context.as_ref(),
                        completed: completed_event_context.as_ref(),
                        egress,
                    },
                    budget_key_id.as_deref(),
                ),
            )
            .await;
        }
        if let Err(message) = supervisor_stream::validate(object) {
            let mut response = error_envelope_with_reason(
                StatusCode::BAD_REQUEST,
                "unsupported_field",
                "unsupported_stream",
                message,
            );
            response.headers_mut().insert(
                HEADER_SERVED_LOCALITY,
                HeaderValue::from_static(locality_str(selected.served_locality)),
            );
            return response;
        }
        if let Err(message) = supervisor_parameters::validate(object) {
            let mut response = error_envelope_with_reason(
                StatusCode::BAD_REQUEST,
                "unsupported_field",
                "unsupported_parameter",
                message,
            );
            response.headers_mut().insert(
                HEADER_SERVED_LOCALITY,
                HeaderValue::from_static(locality_str(selected.served_locality)),
            );
            return response;
        }
    }

    // The request token is a fresh child of this TCP connection's lifetime.
    // Completing the request body does not cancel it; EOF/reset/shutdown of
    // the actual connection does.
    let selected_for_dispatch = match selection {
        Ok(selected) => Some(selected),
        Err(DispatchError::Rejection(rejection)) => {
            let original = rejection_response(rejection.clone());
            return cloud_tier::fallback(
                cloud_scope.as_ref(),
                cloud_tier::LocalFailure::Rejection(&rejection),
                original,
            )
            .await;
        }
        Err(DispatchError::Internal(message)) => {
            return error_envelope(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message);
        }
    };
    let selected_estimated_cost = selected_for_dispatch
        .as_ref()
        .map(|selected| selected.estimated_cost_minor);
    let supervisor = selected_for_dispatch
        .as_ref()
        .and_then(|selected| state.runtimes.get(&selected.card.provider.id));
    let budget_ledger = state.budget_ledger.as_deref();
    let native = supervisor_parameters::payload(object);
    let stream_requested = object
        .get("stream")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let dispatch_result = if let Some(selected) = selected_for_dispatch.as_ref() {
        // wire 1.4.0: on_demand/Supervisor stream=true opens an upstream SSE
        // stream instead of the buffered chat call.
        if stream_requested {
            return chat_via_supervisor_stream(
                state,
                selected,
                headers,
                &parsed,
                &native,
                &prompt,
                model,
                affinity_key,
                messages,
                budget_key_id.as_deref(),
                cloud_scope.as_ref(),
                budget_event_context.as_ref(),
                dispatched_event_context.as_ref(),
                completed_event_context.as_ref(),
                budget_settled_event_context.as_ref(),
                lifecycle,
                egress,
            )
            .await;
        }
        match dispatch_local_preselected_observed(
            selected,
            LocalExecutionContext::new(
                supervisor,
                budget_ledger,
                budget_event_context.as_ref(),
                dispatched_event_context.as_ref(),
                completed_event_context.as_ref(),
                budget_settled_event_context.as_ref(),
            )
            .with_native(&native)
            .with_headroom_breach_confirmed(headroom_breach_confirmed(headers))
            .with_budget_key_id(budget_key_id.as_deref())
            .with_provider_admission(state.proxy.as_ref())
            .with_egress(egress),
            &parsed,
            dispatch::DispatchInput::with_model(model, &prompt).with_affinity(affinity_key),
            messages,
            lifecycle.cancellation_token(),
        )
        .await
        {
            Ok(outcome) => Ok(outcome),
            Err(ObservedDispatchError::Dispatch(error)) => Err(error),
            Err(ObservedDispatchError::EventLogUnavailable) => {
                return event_log_unavailable_response();
            }
        }
    } else {
        return error_envelope(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "missing selected candidate",
        );
    };
    match dispatch_result {
        Err(DispatchError::Rejection(rejection)) => rejection_response(rejection),
        Err(DispatchError::Internal(message)) => {
            error_envelope(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message)
        }
        Ok(outcome) => match &outcome.result {
            Err(failure) => {
                let original = dispatch_failure_response(failure, &outcome);
                match failure {
                    DispatchFailure::Backend(error) => {
                        cloud_tier::fallback(
                            cloud_scope.as_ref(),
                            cloud_tier::LocalFailure::Backend(error),
                            original,
                        )
                        .await
                    }
                    // A local budget decision (402) is a commercial constraint, never a reason to go to the cloud.
                    DispatchFailure::Budget(_) => original,
                }
            }
            Ok(chat_response) => {
                let (body, prompt_tokens, completion_tokens) =
                    if let Some(body) = &chat_response.native {
                        (
                            body.clone(),
                            body.pointer("/usage/prompt_tokens")
                                .and_then(serde_json::Value::as_u64),
                            body.pointer("/usage/completion_tokens")
                                .and_then(serde_json::Value::as_u64),
                        )
                    } else {
                        let (body, input, output) = openai_chat_completion(
                            &chat_response.content,
                            &chat_response.model,
                            &prompt,
                        );
                        (body, Some(input), Some(output))
                    };
                let mut response = (StatusCode::OK, Json(body)).into_response();
                apply_decision_headers(&mut response, &outcome);
                let usage_cost_minor = match selected_estimated_cost {
                    Some(0) => Some(0),
                    Some(_) => outcome.actual_cost_minor,
                    None => None,
                };
                response.extensions_mut().insert(usage::UsageFact {
                    cost_minor: usage_cost_minor,
                    tokens_in: prompt_tokens,
                    tokens_out: completion_tokens,
                    inference: true,
                });
                // X-iDoris-Cost-Minor: only set for a genuinely paid,
                // settled candidate -- omitted for free/local calls.
                if let Some(cost_minor) = outcome.actual_cost_minor
                    && let Ok(v) = HeaderValue::from_str(&cost_minor.to_string())
                {
                    response.headers_mut().insert(HEADER_COST_MINOR, v);
                }
                response
            }
        },
    }
}

/// The R2-G direct-forward path: `selected.card` is a `LoadMode::Resident`
/// `http_service` candidate (see `dispatch::select`/`is_resident_http_service`),
/// so the request goes straight to `proxy::ChatProxy` instead of the
/// Supervisor. The upstream response is forwarded byte-for-byte (status +
/// body + its own `content-type`) — **never** re-wrapped into
/// [`openai_chat_completion`]'s shape, matching `proxy.ts`'s own behavior:
/// a transparent proxy, not a backend `RuntimeAdapter` call.
#[derive(Clone, Copy)]
struct ProxyEventContexts<'a> {
    budget_reserved: Option<&'a BudgetReservedEventContext>,
    dispatched: Option<&'a DispatchedEventContext>,
    completed: Option<&'a CompletedEventContext>,
    egress: Option<&'a egress::Egress>,
}

#[allow(clippy::too_many_arguments)]
async fn chat_via_proxy(
    state: &AppState,
    selected: &Selected,
    headers: &HeaderMap,
    parsed: &ParsedProfile,
    body_value: &serde_json::Value,
    record_id: &str,
    events: ProxyEventContexts<'_>,
    budget_key_id: Option<&str>,
) -> Response {
    // Record the reservation under the real virtual key and the model forwarded upstream (S1).
    let budget_identity =
        budget::BudgetIdentity::for_request(budget_key_id, body_value, &selected.card.provider.id);
    let proxy_budget = match proxy_budget::ProxyBudget::new(
        state.budget_ledger.as_deref(),
        parsed.tenant_id.as_deref(),
        budget_identity,
        &selected.card.provider.id,
        selected.estimated_cost_minor,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            return budget_error_response(
                &err,
                &dispatch::ChatOutcome {
                    decision: selected.decision.clone(),
                    served_locality: selected.served_locality,
                    result: Err(DispatchFailure::Budget(err.clone())),
                    actual_cost_minor: None,
                },
            );
        }
    };
    let is_paid = budget::is_paid(Some(selected.estimated_cost_minor));
    let stream_requested = body_value
        .get("stream")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    // Paid streaming still has no trustworthy terminal usage evidence.
    if is_paid && stream_requested {
        return error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "paid_proxy_unavailable",
            "付费流式直连尚不支持可信 usage 结算，请使用非流式请求或支持结算的后端",
        );
    }
    if stream_requested {
        return chat_via_proxy_stream(state, selected, body_value, events).await;
    }
    chat_via_proxy_buffered(
        state,
        selected,
        headers,
        parsed,
        body_value,
        record_id,
        events,
        &proxy_budget,
    )
    .await
}

/// The streaming half of [`chat_via_proxy`]. Never touches the idempotency
/// cache or `X-iDoris-Cached`/`X-iDoris-Origin-Record-Id` — matches
/// `proxy.ts`: a streamed response is never a cache candidate.
async fn chat_via_proxy_stream(
    state: &AppState,
    selected: &Selected,
    body_value: &serde_json::Value,
    events: ProxyEventContexts<'_>,
) -> Response {
    let dispatched = AtomicBool::new(false);
    let outcome = state
        .proxy
        .forward_stream_observed(
            &selected.card.endpoint,
            body_value,
            proxy::ProviderRef::of_card(&selected.card),
            || async {
                if let Some(context) = events.dispatched {
                    append_dispatched(context, selected).await?;
                    dispatched.store(true, Ordering::Release);
                }
                if let Some(egress) = events.egress {
                    egress.sending(&selected.card);
                }
                Ok::<(), ()>(())
            },
        )
        .await;
    let Ok(outcome) = outcome else {
        return event_log_unavailable_response();
    };
    match outcome {
        proxy::StreamOutcome::Buffered {
            status,
            body,
            content_type,
            execution,
        } => {
            if let Some(egress) = events.egress {
                egress.settled(&selected.card, execution);
            }
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            if dispatched.load(Ordering::Acquire)
                && execution != proxy::ExecutionDisposition::Replay
                && let Some(context) = events.completed
                && append_completed(context, selected, "failure")
                    .await
                    .is_err()
            {
                return event_log_unavailable_response();
            }
            let mut response = (status, body).into_response();
            let content_type = content_type.as_deref().unwrap_or("application/json");
            if let Ok(v) = HeaderValue::from_str(content_type) {
                response
                    .headers_mut()
                    .insert(axum::http::header::CONTENT_TYPE, v);
            }
            if let Ok(v) = HeaderValue::from_str(locality_str(selected.served_locality)) {
                response.headers_mut().insert(HEADER_SERVED_LOCALITY, v);
            }
            response
        }
        proxy::StreamOutcome::Stream {
            status,
            content_type,
            response: upstream,
        } => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            // Validate application termination around the permit-owning body.
            // Producer timeouts remain errors; only clean EOF without [DONE]
            // becomes an explicit truncation error.
            let body = terminated_proxy_body_observed(
                upstream,
                events.completed.cloned(),
                selected.card.provider.id.clone(),
                selected.served_locality,
            );
            let mut response = Response::builder()
                .status(status)
                .body(body)
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            let content_type = content_type.as_deref().unwrap_or("text/event-stream");
            if let Ok(v) = HeaderValue::from_str(content_type) {
                response
                    .headers_mut()
                    .insert(axum::http::header::CONTENT_TYPE, v);
            }
            response.extensions_mut().insert(egress::Streamed);
            if let Ok(v) = HeaderValue::from_str(locality_str(selected.served_locality)) {
                response.headers_mut().insert(HEADER_SERVED_LOCALITY, v);
            }
            if status.is_success() {
                response
                    .extensions_mut()
                    .insert(usage::UsageFact::inference(Some(0)));
            }
            response
        }
    }
}

/// Preserve proxy deadlines and ownership while rejecting incomplete SSE.
fn terminated_proxy_body_observed(
    upstream: Body,
    completed_event: Option<CompletedEventContext>,
    provider_id: String,
    served_locality: idoris_contracts::provider::Locality,
) -> Body {
    completion_observed_body(
        sse::ensure_terminated(upstream.into_data_stream()),
        completed_event,
        provider_id,
        served_locality,
    )
}

fn completion_observed_body(
    guarded: impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
    completed_event: Option<CompletedEventContext>,
    provider_id: String,
    served_locality: idoris_contracts::provider::Locality,
) -> Body {
    use futures_util::StreamExt;

    let observed = futures_util::stream::unfold(
        (
            Box::pin(guarded),
            completed_event,
            provider_id,
            served_locality,
            false,
        ),
        |(mut inner, mut event, provider_id, served_locality, finished)| async move {
            if finished {
                return None;
            }
            match inner.next().await {
                Some(Ok(bytes)) => Some((
                    Ok(bytes),
                    (inner, event, provider_id, served_locality, false),
                )),
                Some(Err(err)) => {
                    let append_failed = if let Some(context) = event.take() {
                        append_completed_fields(
                            &context,
                            &provider_id,
                            served_locality,
                            "failure",
                            None,
                        )
                        .await
                        .is_err()
                    } else {
                        false
                    };
                    let err = if append_failed {
                        std::io::Error::other("event log unavailable")
                    } else {
                        err
                    };
                    Some((Err(err), (inner, event, provider_id, served_locality, true)))
                }
                None => {
                    if let Some(context) = event.take()
                        && append_completed_fields(
                            &context,
                            &provider_id,
                            served_locality,
                            "success",
                            None,
                        )
                        .await
                        .is_err()
                    {
                        return Some((
                            Err(std::io::Error::other("event log unavailable")),
                            (inner, event, provider_id, served_locality, true),
                        ));
                    }
                    None
                }
            }
        },
    );
    Body::from_stream(observed)
}

#[cfg(test)]
fn terminated_proxy_body(upstream: Body) -> Body {
    Body::from_stream(sse::ensure_terminated(upstream.into_data_stream()))
}

/// The on_demand/Supervisor streaming half of `POST /v1/chat/completions`
/// (wire contract 1.4.0, `stream=true`): same selection, admission, budget
/// reservation, load and events as the buffered path (see
/// [`dispatch_local_stream_observed`]), then the upstream SSE body is
/// forwarded byte-for-byte. Paid candidates are refused up front with 503
/// `paid_proxy_unavailable` (no trustworthy terminal usage evidence on a
/// stream — same stance as the resident path), before any reservation.
#[allow(clippy::too_many_arguments)]
async fn chat_via_supervisor_stream(
    state: &AppState,
    selected: &Selected,
    headers: &HeaderMap,
    parsed: &ParsedProfile,
    native: &idoris_backend::NativeCompletionRequest,
    prompt: &str,
    model: Option<&str>,
    affinity_key: Option<&str>,
    messages: Vec<ChatMessage>,
    budget_key_id: Option<&str>,
    cloud_scope: Option<&cloud_tier::FallbackScope<'_>>,
    budget_event_context: Option<&BudgetReservedEventContext>,
    dispatched_event_context: Option<&DispatchedEventContext>,
    completed_event_context: Option<&CompletedEventContext>,
    budget_settled_event_context: Option<&BudgetSettledEventContext>,
    lifecycle: &connection::RequestLifecycle,
    egress: Option<&egress::Egress>,
) -> Response {
    if budget::is_paid(Some(selected.estimated_cost_minor)) {
        let mut response = error_envelope(
            StatusCode::SERVICE_UNAVAILABLE,
            "paid_proxy_unavailable",
            "付费流式（on_demand/Supervisor）尚不支持可信 usage 结算，请使用非流式请求或支持结算的后端",
        );
        if let Ok(v) = HeaderValue::from_str(locality_str(selected.served_locality)) {
            response.headers_mut().insert(HEADER_SERVED_LOCALITY, v);
        }
        return response;
    }
    let supervisor = state.runtimes.get(&selected.card.provider.id);
    let mut execution = LocalExecutionContext::new(
        supervisor,
        state.budget_ledger.as_deref(),
        budget_event_context,
        dispatched_event_context,
        completed_event_context,
        budget_settled_event_context,
    )
    .with_native(native)
    .with_headroom_breach_confirmed(headroom_breach_confirmed(headers))
    .with_budget_key_id(budget_key_id)
    .with_provider_admission(state.proxy.as_ref())
    .with_egress(egress);
    if let Some(ledger) = state.budget_ledger.as_ref() {
        execution = execution.with_budget_ledger_arc(ledger);
    }
    match dispatch_local_stream_observed(
        selected,
        execution,
        parsed,
        dispatch::DispatchInput::with_model(model, prompt).with_affinity(affinity_key),
        messages,
        lifecycle.cancellation_token(),
    )
    .await
    {
        Err(ObservedDispatchError::Dispatch(DispatchError::Rejection(rejection))) => {
            rejection_response(rejection)
        }
        Err(ObservedDispatchError::Dispatch(DispatchError::Internal(message))) => {
            error_envelope(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message)
        }
        Err(ObservedDispatchError::EventLogUnavailable) => event_log_unavailable_response(),
        Ok(dispatch::StreamDispatch::Failed(outcome)) => match &outcome.result {
            Err(failure) => {
                let original = dispatch_failure_response(failure, &outcome);
                match failure {
                    DispatchFailure::Backend(error) => {
                        cloud_tier::fallback(
                            cloud_scope,
                            cloud_tier::LocalFailure::Backend(error),
                            original,
                        )
                        .await
                    }
                    // A local budget decision (402) is a commercial constraint, never a reason to go to the cloud.
                    DispatchFailure::Budget(_) => original,
                }
            }
            Ok(_) => error_envelope(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "stream dispatch returned a buffered outcome",
            ),
        },
        Ok(dispatch::StreamDispatch::Stream(stream)) => {
            let done_seen = Arc::new(AtomicBool::new(false));
            // Bytes pass through unchanged; an upstream that ends (Err or
            // EOF) without a complete `data: [DONE]` gets exactly one fixed
            // abort frame appended (wire contract 1.4.0).
            let guarded = sse::terminate_with_abort_frame(stream.stream.body, done_seen.clone());
            let lifecycle_state = SupervisedStreamLifecycle {
                child_cancel: stream.child_cancel,
                reservation: Some(stream.reservation),
                completed: stream.completed_event,
                provider_id: stream.provider_id,
                served_locality: stream.served_locality,
                done_seen,
                armed: true,
            };
            let body = supervised_stream_body(guarded, lifecycle_state);
            let mut response = Response::builder()
                .status(StatusCode::OK)
                .body(body)
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            let content_type = stream
                .stream
                .content_type
                .as_deref()
                .unwrap_or("text/event-stream");
            if let Ok(v) = HeaderValue::from_str(content_type) {
                response
                    .headers_mut()
                    .insert(axum::http::header::CONTENT_TYPE, v);
            }
            apply_selected_headers(&mut response, stream.served_locality, &stream.decision);
            // Free local inference: known-zero cost, no token counts (usage is
            // not parsed from the stream). X-iDoris-Cost-Minor stays unset.
            response
                .extensions_mut()
                .insert(usage::UsageFact::inference(Some(0)));
            response
        }
    }
}

/// Per-stream lifecycle state carried inside a supervised SSE response body.
/// On normal end the reservation settles at 0 and the `completed` event is
/// written (success only when a complete `data: [DONE]` was seen); on a
/// client drop mid-stream the child token cancels the upstream, the
/// reservation is released, and the `completed` event (failure) is spawned.
struct SupervisedStreamLifecycle {
    child_cancel: tokio_util::sync::CancellationToken,
    reservation: Option<dispatch::OwnedReservation>,
    completed: Option<CompletedEventContext>,
    provider_id: String,
    served_locality: idoris_contracts::provider::Locality,
    done_seen: Arc<AtomicBool>,
    armed: bool,
}

impl SupervisedStreamLifecycle {
    fn status(&self) -> &'static str {
        if self.done_seen.load(Ordering::Acquire) {
            "success"
        } else {
            "failure"
        }
    }

    /// Normal end of the body stream (upstream EOF or the appended abort
    /// frame): settle the reservation at 0, write the `completed` event, and
    /// disarm Drop.
    async fn finish(&mut self) {
        self.armed = false;
        if let Some(reservation) = self.reservation.take() {
            reservation.settle_zero();
        }
        if let Some(context) = self.completed.take() {
            let _ = append_completed_fields(
                &context,
                &self.provider_id,
                self.served_locality,
                self.status(),
                None,
            )
            .await;
        }
    }
}

impl Drop for SupervisedStreamLifecycle {
    fn drop(&mut self) {
        // No-op after a normal end; aborts the upstream on a client drop.
        self.child_cancel.cancel();
        if !self.armed {
            return;
        }
        // Dropping the reservation releases it (same semantics as the
        // dispatch-lifetime guard). The event write is async, so spawn it.
        let _ = self.reservation.take();
        if let Some(context) = self.completed.take() {
            let provider_id = self.provider_id.clone();
            let served_locality = self.served_locality;
            let status = self.status();
            tokio::spawn(async move {
                let _ =
                    append_completed_fields(&context, &provider_id, served_locality, status, None)
                        .await;
            });
        }
    }
}

/// Wrap the guarded upstream SSE stream with the lifecycle state: bytes flow
/// through; when the stream ends, the lifecycle is finished; if the client
/// drops the body first, the lifecycle's Drop runs instead.
fn supervised_stream_body(
    guarded: impl futures_util::Stream<Item = Bytes> + Send + 'static,
    lifecycle: SupervisedStreamLifecycle,
) -> Body {
    use futures_util::StreamExt;

    let observed = futures_util::stream::unfold(
        (Box::pin(guarded), Some(lifecycle)),
        |(mut inner, mut lifecycle)| async move {
            match inner.next().await {
                Some(bytes) => Some((Ok::<Bytes, std::io::Error>(bytes), (inner, lifecycle))),
                None => {
                    if let Some(mut state) = lifecycle.take() {
                        state.finish().await;
                    }
                    None
                }
            }
        },
    );
    Body::from_stream(observed)
}

/// The non-streaming half of [`chat_via_proxy`] (this PR's predecessor —
/// idempotency cache read/write, `X-iDoris-Cached`/`X-iDoris-Origin-Record-Id`).
#[allow(clippy::too_many_arguments)]
async fn chat_via_proxy_buffered(
    state: &AppState,
    selected: &Selected,
    headers: &HeaderMap,
    parsed: &ParsedProfile,
    body_value: &serde_json::Value,
    record_id: &str,
    events: ProxyEventContexts<'_>,
    proxy_budget: &proxy_budget::ProxyBudget<'_>,
) -> Response {
    let is_paid = budget::is_paid(Some(selected.estimated_cost_minor));
    let request_id = headers.get(HEADER_REQUEST_ID).and_then(|v| v.to_str().ok());
    let privacy = parsed.task.privacy.unwrap_or(PrivacyClass::LocalOnly);
    let opts = proxy::ForwardOpts {
        request_id,
        tenant_id: parsed.tenant_id.as_deref(),
        record_id,
        provider_id: selected.card.provider.id.as_str(),
        served_locality: selected.served_locality,
        privacy,
        require_openai_usage: is_paid,
        attach_omlx_key: models::is_loopback_omlx(&selected.card),
    };
    let completed_context = events.completed;
    let dispatched = AtomicBool::new(false);
    let dispatched_ref = &dispatched;
    let outcome = if is_paid {
        state
            .proxy
            .forward_buffered_with_success_gate_observed(
                &selected.card.endpoint,
                body_value,
                &opts,
                |outcome| proxy_budget.settle_response(outcome, &selected.card.provider.cost),
                || async {
                    proxy_budget.prepare_for_post()?;
                    if let Some(context) = events.budget_reserved {
                        append_budget_reserved(context, selected).await?;
                    }
                    if let Some(context) = events.dispatched {
                        append_dispatched(context, selected).await?;
                        dispatched.store(true, Ordering::Release);
                    }
                    proxy_budget.arm()?;
                    if let Some(egress) = events.egress {
                        egress.sending(&selected.card);
                    }
                    Ok::<(), ProxyObserverError>(())
                },
            )
            .await
    } else {
        state
            .proxy
            .forward_buffered_path_finalized(
                &selected.card.endpoint,
                proxy::BufferedUpstreamPath::CHAT_COMPLETIONS,
                body_value,
                &opts,
                |_| Ok(()),
                (
                    || async {
                        if let Some(context) = events.dispatched {
                            append_dispatched(context, selected).await?;
                            dispatched_ref.store(true, Ordering::Release);
                        }
                        if let Some(egress) = events.egress {
                            egress.sending(&selected.card);
                        }
                        Ok::<(), ProxyObserverError>(())
                    },
                    |outcome| async move {
                        if dispatched_ref.load(Ordering::Acquire)
                            && !outcome.cached
                            && outcome.execution != proxy::ExecutionDisposition::Replay
                            && let Some(context) = completed_context
                        {
                            let event_status = if (200..300).contains(&outcome.status) {
                                "success"
                            } else {
                                "failure"
                            };
                            append_completed(context, selected, event_status).await?;
                        }
                        Ok::<(), ProxyObserverError>(())
                    },
                ),
            )
            .await
    };
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            if is_paid && proxy_budget.release_unsent().is_err() {
                return error_envelope(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "付费上游预算预留释放失败",
                );
            }
            return match error {
                ProxyObserverError::EventLog => event_log_unavailable_response(),
                ProxyObserverError::Budget(error) => proxy_budget_error_response(error, selected),
            };
        }
    };
    if let Some(egress) = events.egress {
        egress.settled(&selected.card, outcome.execution);
    }
    if is_paid && let Err(error) = proxy_budget.finish(&outcome) {
        return proxy_budget_error_response(error, selected);
    }
    let paid_settlement = match proxy_budget.settlement() {
        Ok(settlement) => settlement,
        Err(error) => return proxy_budget_error_response(error, selected),
    };

    let status = StatusCode::from_u16(outcome.status).unwrap_or(StatusCode::BAD_GATEWAY);
    if is_paid
        && dispatched.load(Ordering::Acquire)
        && !outcome.cached
        && outcome.execution != proxy::ExecutionDisposition::Replay
        && let Some(context) = events.completed
    {
        let event_status = if status.is_success() {
            "success"
        } else {
            "failure"
        };
        if append_completed(context, selected, event_status)
            .await
            .is_err()
        {
            if is_paid && paid_settlement.is_some() {
                eprintln!(
                    "idoris: completed event write failed after committed paid proxy settlement"
                );
            } else {
                return event_log_unavailable_response();
            }
        }
    }
    let mut response = (status, outcome.body).into_response();
    let content_type = outcome
        .content_type
        .as_deref()
        .unwrap_or("application/json");
    if let Ok(v) = HeaderValue::from_str(content_type) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_TYPE, v);
    }
    // C1: on a cache hit, the *replayed* Served-Locality (recorded when the
    // entry was written) wins, never this request's freshly-computed one
    // (proxy.rs's cache-key doc) — `selected.served_locality` is only the
    // fallback for a genuine (non-cached) call.
    let served_locality = outcome
        .replayed_served_locality
        .unwrap_or(selected.served_locality);
    if let Ok(v) = HeaderValue::from_str(locality_str(served_locality)) {
        response.headers_mut().insert(HEADER_SERVED_LOCALITY, v);
    }
    if outcome.cached {
        response.extensions_mut().insert(usage::UsageFact::cached());
        response
            .headers_mut()
            .insert(HEADER_CACHED, HeaderValue::from_static("true"));
        if let Some(origin) = outcome.origin_record_id
            && let Ok(v) = HeaderValue::from_str(&origin)
        {
            response.headers_mut().insert(HEADER_ORIGIN_RECORD_ID, v);
        }
    } else if status.is_success() {
        if let Some((cost_minor, usage)) = paid_settlement {
            response
                .extensions_mut()
                .insert(usage::UsageFact::inference_with_tokens(
                    Some(cost_minor),
                    usage.input_tokens,
                    usage.output_tokens,
                ));
            if let Ok(value) = HeaderValue::from_str(&cost_minor.to_string()) {
                response.headers_mut().insert(HEADER_COST_MINOR, value);
            }
        } else {
            response
                .extensions_mut()
                .insert(usage::UsageFact::inference(Some(0)));
        }
    }
    response
}

/// Request-scoped wrapper so a handler can read *this request's own*
/// server-generated record id via `Extension<RequestRecordId>` — R2-G's
/// `chat_via_proxy` needs it before the response exists (to stash it in a
/// freshly-written idempotency-cache entry, and to know what to compare a
/// cache hit's `X-iDoris-Origin-Record-Id` against). Generated once, here,
/// *before* the handler runs — not re-derived from the response afterward.
#[derive(Clone)]
struct RequestRecordId(String);

struct BufferedAuditMeta {
    tenant_id: Option<String>,
    request_id: Option<String>,
    privacy: Option<String>,
    intent: Option<String>,
    record_id: String,
    status: StatusCode,
    origin_record_id: Option<String>,
    reason: String,
    latency_ms: u64,
}

struct UsageMeta {
    tenant_id: Option<String>,
    request_id: Option<String>,
    record_id: String,
    fact: usage::UsageFact,
}

/// Server-generated on every response, success or error, streaming or not
/// (interface spec §3.12) — never taken from a caller-supplied header.
async fn record_id_middleware(
    State(state): State<Arc<AppState>>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let audit_started = Instant::now();
    let record_id = Uuid::new_v4().to_string();
    let audit_inference = req.method() == Method::POST
        && matches!(
            req.uri().path(),
            "/v1/chat/completions"
                | "/v1/embeddings"
                | "/v1/rerank"
                | "/v1/messages"
                | warmup::WARMUP_PATH
        );
    let requested_audit_tenant = audit_tenant_id(&state, req.headers());
    let audit_request_id = audit_header(req.headers(), HEADER_REQUEST_ID, None);
    let audit_privacy = audit_header(req.headers(), "x-idoris-privacy", Some("local_only"));
    // 预热的审计事件（规范 §2.11.2「写一条 `warmup` 审计事件」）：`intent` 固定是 `warmup`，不取请求头——
    // 预热不是对话，调用方声明的意图不该把它记成别的。它不带 `UsageFact`，所以不进用量记录。
    let audit_intent = if req.method() == Method::POST && req.uri().path() == warmup::WARMUP_PATH {
        Some(warmup::AUDIT_INTENT.to_string())
    } else {
        audit_header(req.headers(), "x-idoris-intent", None)
    };
    req.extensions_mut()
        .insert(RequestRecordId(record_id.clone()));
    let mut response = next.run(req).await;
    let audit_tenant = audit_tenant_for(
        state.deploy_mode,
        requested_audit_tenant,
        response
            .extensions()
            .get::<idoris_tenancy::virtual_key::store::AuthenticatedVirtualKey>(),
    );
    if let Ok(value) = HeaderValue::from_str(&record_id) {
        response.headers_mut().insert(HEADER_RECORD_ID, value);
    }
    if audit_inference {
        let usage_meta = response
            .extensions()
            .get::<usage::UsageFact>()
            .copied()
            .map(|fact| UsageMeta {
                tenant_id: audit_tenant.clone(),
                request_id: audit_request_id.clone(),
                record_id: record_id.clone(),
                fact,
            });
        let origin_record_id = response
            .headers()
            .get(HEADER_ORIGIN_RECORD_ID)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let reason = audit_reason(
            response.status(),
            response.headers().contains_key(HEADER_SERVED_LOCALITY),
            response
                .headers()
                .get(HEADER_DEGRADED)
                .is_some_and(|value| value == "true"),
        );
        let mut meta = BufferedAuditMeta {
            tenant_id: audit_tenant,
            request_id: audit_request_id,
            privacy: audit_privacy,
            intent: audit_intent,
            record_id,
            status: response.status(),
            origin_record_id,
            reason,
            latency_ms: 0,
        };
        if is_event_stream(&response) {
            let (parts, body) = response.into_parts();
            let stream_state = state.clone();
            let stream_started = audit_started;
            let stream = audit_body::finalize_stream(body.into_data_stream(), move |end| {
                let mut meta = meta;
                meta.latency_ms = elapsed_ms(stream_started);
                meta.reason = match end {
                    audit_body::StreamEnd::Completed => meta.reason,
                    audit_body::StreamEnd::Error => "degraded: stream_error".into(),
                    audit_body::StreamEnd::Dropped => "degraded: stream_cancelled".into(),
                };
                tokio::spawn(async move {
                    finish_buffered_audit(stream_state.clone(), meta).await;
                    if end == audit_body::StreamEnd::Completed {
                        finish_usage(stream_state, usage_meta).await;
                    }
                });
            });
            response = Response::from_parts(parts, Body::from_stream(stream));
        } else {
            meta.latency_ms = elapsed_ms(audit_started);
            finish_buffered_audit(state.clone(), meta).await;
            finish_usage(state, usage_meta).await;
        }
    }
    response
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn audit_header(headers: &HeaderMap, name: &str, default: Option<&str>) -> Option<String> {
    match header_text(headers, name) {
        Some(value)
            if value.encode_utf16().count() <= audit::MAX_FIELD_UTF16_UNITS
                && !value.chars().any(char::is_control) =>
        {
            Some(value.to_string())
        }
        Some(_) => None,
        None => default.map(str::to_string),
    }
}

fn event_request_id(request_id: Option<&str>, record_id: &str) -> String {
    request_id
        .filter(|value| value.encode_utf16().count() <= 128)
        .filter(|value| !value.chars().any(char::is_control))
        .unwrap_or(record_id)
        .to_string()
}

/// The tenant an inference request's audit event is filed under: the personal tenant (personal deployments), or — in
/// tenant mode — the authenticated key's tenant when it is the one the request asked for (`X-iDoris-Tenant`).
/// `requested` is [`audit_tenant_id`]. Shared by the audit middleware (after the response) and the warmup's
/// cancellation audit (before any response exists), so both file an event under the same tenant.
fn audit_tenant_for(
    deploy_mode: idoris_contracts::DeployMode,
    requested: Option<String>,
    identity: Option<&idoris_tenancy::virtual_key::store::AuthenticatedVirtualKey>,
) -> Option<String> {
    match deploy_mode {
        idoris_contracts::DeployMode::Personal => requested,
        idoris_contracts::DeployMode::Tenant => identity
            .and_then(|identity| identity.scope.tenant_id.as_ref())
            .filter(|tenant| Some(tenant.as_str()) == requested.as_deref())
            .cloned(),
    }
}

fn audit_tenant_id(state: &AppState, headers: &HeaderMap) -> Option<String> {
    match state.deploy_mode {
        idoris_contracts::DeployMode::Personal => Some(budget::PERSONAL_TENANT_ID.to_string()),
        idoris_contracts::DeployMode::Tenant => header_text(headers, "x-idoris-tenant")
            .filter(|tenant_id| event_identifier::valid(tenant_id))
            .map(str::to_string),
    }
}

fn is_event_stream(response: &Response) -> bool {
    response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

async fn finish_buffered_audit(state: Arc<AppState>, meta: BufferedAuditMeta) {
    let Some(tenant_id) = meta.tenant_id else {
        return;
    };
    let store = state.record_store.clone();
    if store.is_none() && state.event_log.is_none() {
        return;
    }
    let finalized_at = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis().min(i64::MAX as u128) as i64,
        Err(_) => {
            state.audit_failures.fetch_add(1, Ordering::Relaxed);
            eprintln!("idoris: audit finalization clock is before unix epoch");
            return;
        }
    };
    let request_id = event_request_id(meta.request_id.as_deref(), &meta.record_id);
    let mut payload = serde_json::Map::new();
    payload.insert("request_id".into(), json!(request_id.clone()));
    payload.insert("component".into(), json!("router"));
    if let Some(privacy) = meta.privacy.as_ref() {
        payload.insert("privacy".into(), json!(privacy));
    }
    if let Some(intent) = meta.intent.as_ref() {
        payload.insert("intent".into(), json!(intent));
    }
    payload.insert("status".into(), json!(meta.status.as_u16()));
    payload.insert("reason".into(), json!(meta.reason.clone()));
    payload.insert("latency_ms".into(), json!(meta.latency_ms));
    payload.insert("ts_utc".into(), json!(finalized_at));

    let failures = state.audit_failures.clone();
    let event_log = state.event_log.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut event_failed = false;
        if let Some(event_log) = event_log {
            let mut metadata = std::collections::BTreeMap::new();
            metadata.insert("component".into(), json!("router"));
            metadata.insert("http_status".into(), json!(meta.status.as_u16()));
            metadata.insert("reason".into(), json!(meta.reason.clone()));
            metadata.insert("latency_ms".into(), json!(meta.latency_ms));
            if let Some(privacy) = meta.privacy.as_ref() {
                metadata.insert("privacy".into(), json!(privacy));
            }
            if let Some(intent) = meta.intent.as_ref() {
                metadata.insert("intent".into(), json!(intent));
            }
            let event = idoris_tenancy::event_log::NewEvent {
                event_id: Uuid::new_v4().to_string(),
                tenant_id: tenant_id.clone(),
                record_id: meta.record_id.clone(),
                event_type: idoris_tenancy::event_log::EventType::AuditFinalized,
                ts_utc_ms: finalized_at,
                request_id: Some(request_id),
                session_id: None,
                trace_id: None,
                parent_id: None,
                origin_record_id: meta.origin_record_id.clone(),
                metadata,
            };
            event_failed = event_log.append(Some(&tenant_id), &event).is_err();
        }
        let legacy_failed = if let Some(store) = store {
            let guard = store
                .lock()
                .map_err(|_| "audit record store lock poisoned".to_string())?;
            let writer = audit::AuditWriter::new(&guard);
            let write = audit::AuditOnce::default().finish(
                &writer,
                &tenant_id,
                &meta.record_id,
                meta.origin_record_id.as_deref(),
                &payload,
            );
            if let Err(error) = write {
                if !matches!(error, audit::AuditError::Store(_)) {
                    let mut minimal = serde_json::Map::new();
                    minimal.insert("request_id".into(), json!(meta.record_id.clone()));
                    minimal.insert("component".into(), json!("router"));
                    minimal.insert("status".into(), json!(meta.status.as_u16()));
                    minimal.insert("reason".into(), json!(meta.reason));
                    minimal.insert("ts_utc".into(), json!(finalized_at));
                    writer
                        .write_scoped(
                            &tenant_id,
                            Some(&meta.record_id),
                            meta.origin_record_id.as_deref(),
                            &minimal,
                        )
                        .is_err()
                } else {
                    true
                }
            } else {
                false
            }
        } else {
            false
        };
        if event_failed || legacy_failed {
            Err("audit finalization write failed".to_string())
        } else {
            Ok(())
        }
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(message)) => {
            failures.fetch_add(1, Ordering::Relaxed);
            eprintln!("idoris: audit write failed: {message}");
        }
        Err(_) => {
            failures.fetch_add(1, Ordering::Relaxed);
            eprintln!("idoris: audit write worker failed");
        }
    }
}

async fn finish_usage(state: Arc<AppState>, meta: Option<UsageMeta>) {
    let (Some(store), Some(meta)) = (state.record_store.clone(), meta) else {
        return;
    };
    if !meta.fact.inference {
        return;
    }
    let Some(cost_minor) = meta.fact.cost_minor else {
        eprintln!("idoris: usage cost is unknown; refusing to persist a zero-cost guess");
        return;
    };
    let Some(tenant_id) = meta.tenant_id else {
        return;
    };
    let Some(ts_utc) = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
    else {
        eprintln!("idoris: usage timestamp is outside the supported UTC epoch range");
        return;
    };
    let result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let guard = store
            .lock()
            .map_err(|_| "usage record store lock poisoned".to_string())?;
        let entry = idoris_tenancy::usage::UsageEntry {
            ts_utc,
            cost_minor: Some(cost_minor),
            tokens_in: meta.fact.tokens_in,
            tokens_out: meta.fact.tokens_out,
            request_id: meta.request_id,
        };
        idoris_tenancy::usage::write_usage_record(&guard, Some(&tenant_id), &meta.record_id, &entry)
            .map(|_| ())
            .map_err(|err| err.to_string())
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(message)) => eprintln!("idoris: usage write failed: {message}"),
        Err(_) => eprintln!("idoris: usage write worker failed"),
    }
}

fn audit_reason(status: StatusCode, served_locality: bool, degraded: bool) -> String {
    if status == StatusCode::PAYMENT_REQUIRED {
        return "budget: budget_exceeded".into();
    }
    if degraded {
        return "degraded: routing_fallback".into();
    }
    if status.is_success() {
        return "intent_match: routed".into();
    }
    if status == StatusCode::SERVICE_UNAVAILABLE && !served_locality {
        return "privacy_enforced: no_eligible_candidate".into();
    }
    format!("degraded: http_{}", status.as_u16())
}

#[cfg(test)]
mod inspect_wiring_tests;

#[cfg(test)]
mod inspected_wiring_tests;

#[cfg(test)]
mod protocol_inspected_wiring_tests;

#[cfg(test)]
mod kill_switch_wiring_tests;

#[cfg(test)]
mod budget_concurrency_wiring_tests;

#[cfg(test)]
mod budget_identity_wiring_tests;

#[cfg(test)]
mod breaker_wiring_tests;

#[cfg(test)]
mod local_privacy_tests;

#[cfg(test)]
mod virtual_key_wiring_tests;

#[cfg(test)]
mod subscription_breaker_flow_tests;

#[cfg(test)]
mod correlation_wiring_tests;

#[cfg(test)]
mod request_received_wiring_tests;

#[cfg(test)]
mod profiled_wiring_tests;

#[cfg(test)]
mod decided_wiring_tests;

#[cfg(test)]
mod budget_reserved_wiring_tests;

#[cfg(test)]
mod dispatched_wiring_tests;
#[cfg(test)]
mod final_review_tests;

#[cfg(test)]
mod completed_wiring_tests;

#[cfg(test)]
mod budget_settled_wiring_tests;

#[cfg(test)]
mod proxy_completed_wiring_tests;

#[cfg(test)]
mod protocol_events_wiring_tests;

#[cfg(test)]
mod protocol_selected_tightening_wiring_tests;

#[cfg(test)]
mod stream_completed_wiring_tests;

#[cfg(test)]
mod stream_buffered_completed_wiring_tests;

#[cfg(test)]
mod feedback_wiring_tests;

#[cfg(test)]
mod request_event_query_tests;

#[cfg(test)]
mod embeddings_wiring_tests;

#[cfg(test)]
mod rerank_wiring_tests;

#[cfg(test)]
mod messages_wiring_tests;

#[cfg(test)]
mod protocol_stream_path_tests;

#[cfg(test)]
mod protocol_error_matrix_tests;

#[cfg(test)]
mod policy_wiring_tests;

#[cfg(test)]
mod tenant_test_support;

#[cfg(test)]
use tenant_test_support::{tenant_test_app, tenant_test_request};

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use idoris_contracts::ComponentCard;
    use idoris_contracts::common::{FallbackPolicy, PrivacyClass};
    use idoris_contracts::component_card::{Egress, Form};
    use idoris_contracts::provider::{Cost, Family, Locality, ProviderDescriptor};
    use idoris_tenancy::budget::{BudgetLedger, BudgetScope, Price, SpendGate};
    use idoris_tenancy::event_log::{EventLogStore, EventType, NewEvent};
    use idoris_tenancy::store::{RecordKind, TenantRecord, TenantStore};
    use rusqlite::Connection;
    use serde_json::{Map, json};
    use tower::ServiceExt;

    use super::*;

    pub(super) fn sample_component_card(id: &str) -> ComponentCard {
        ComponentCard {
            provider: ProviderDescriptor {
                id: id.to_string(),
                family: Family::Local,
                tier: idoris_contracts::common::Tier::Local,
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
            fallback_policy: FallbackPolicy::FailClosed,
            fail_closed: true,
            load_policy: None,
            extensions: Some(
                serde_json::from_value(json!({
                    "_degradation": "Removing these bindings disables aliases.",
                    "idoris_role_models": {"daily": id}
                }))
                .unwrap(),
            ),
        }
    }

    pub(super) fn paid_component_card(id: &str) -> ComponentCard {
        let mut card = sample_component_card(id);
        card.provider.cost = Cost {
            input_per_m: 1_000_000.0,
            output_per_m: 2_000_000.0,
        };
        card
    }

    #[test]
    fn parse_port_defaults_when_unset_or_blank() {
        assert_eq!(parse_port(None).unwrap(), DEFAULT_PORT);
        assert_eq!(parse_port(Some("")).unwrap(), DEFAULT_PORT);
        assert_eq!(parse_port(Some("   ")).unwrap(), DEFAULT_PORT);
    }

    #[test]
    fn default_app_state_keeps_event_log_unconfigured() {
        assert!(AppState::default().event_log.is_none());
    }

    #[test]
    fn parse_port_accepts_legal_integers() {
        assert_eq!(parse_port(Some("9001")).unwrap(), 9001);
        assert_eq!(parse_port(Some("1")).unwrap(), 1);
        assert_eq!(parse_port(Some("65535")).unwrap(), 65535);
    }

    /// 接口规范 §2.7.2：`IDORIS_PORT=0` 被放行（请求值，实际端口以绑定后的 `local_addr()` 为准）。
    #[test]
    fn parse_port_accepts_zero_as_the_dynamic_port_request() {
        for raw in ["0", " 0 ", "00", "000"] {
            assert_eq!(parse_port(Some(raw)).unwrap(), 0, "{raw:?}");
        }
        // 0 的放行不能让别的非法值溜进来。
        for bad in ["-0", "+0", "0x0", "0.0", "0 0", "65536", "-1"] {
            assert!(parse_port(Some(bad)).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn parse_port_rejects_non_integers() {
        assert!(parse_port(Some("abc")).is_err());
        assert!(parse_port(Some("8080x")).is_err());
        assert!(parse_port(Some("8080.5")).is_err());
    }

    #[test]
    fn parse_port_rejects_out_of_range() {
        // `"0"` 不再在这里：规范 §2.7.2（修订 1.6）放行了端口 0，见 `parse_port_accepts_zero_as_the_dynamic_port_request`。
        for bad in ["-1", "70000"] {
            assert!(parse_port(Some(bad)).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn session_affinity_header_is_trimmed_and_empty_is_disabled() {
        let mut headers = HeaderMap::new();
        assert_eq!(session_affinity_key(&headers), None);
        headers.insert(HEADER_SESSION, HeaderValue::from_static("  run-42  "));
        assert_eq!(session_affinity_key(&headers), Some("run-42"));
        headers.insert(HEADER_SESSION, HeaderValue::from_static("   "));
        assert_eq!(session_affinity_key(&headers), None);
    }

    #[tokio::test]
    async fn health_has_the_pr46_shape_and_a_record_id_header() {
        let app = build_app(AppState::default());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key(HEADER_RECORD_ID));
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["status"], "ok");
        assert_eq!(json["service"], "idoris");
        assert_eq!(json["contract_version"], idoris_contracts::CONTRACT_VERSION);
        assert!(json["version"].is_string());
        assert!(json["instance_id"].is_string());
        assert_eq!(json["components"], 0);
    }

    async fn health_json(state: AppState) -> serde_json::Value {
        let response = build_app(state)
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// 接口规范 §2.11.1：七个既有字段不变，新增 `phase`、`ready`、`started_at_ms`、`registered`、`upstreams`；
    /// `status` 恒为 `"ok"`，和 `phase` 无关。新字段从 S1 起出现；v0.6.0 起 `contract_version` 是 1.3.0，
    /// 这里在新字段全部出现的同时，也断言版本号等于发布值。
    #[tokio::test]
    async fn health_has_the_s1_fields_and_status_stays_ok_in_every_phase() {
        use readiness::{UpstreamReason, UpstreamState, UpstreamStatus};
        let upstream = |id: &str, state, reason| UpstreamStatus {
            id: id.to_string(),
            engine_kind: "omlx".to_string(),
            state,
            reason,
            managed: false,
            owned: false,
        };
        let cases = [
            (vec![], "degraded", false),
            (
                vec![upstream("a", UpstreamState::Starting, None)],
                "starting",
                false,
            ),
            (
                vec![
                    upstream("a", UpstreamState::Ready, None),
                    upstream(
                        "b",
                        UpstreamState::Unavailable,
                        Some(UpstreamReason::AuthRequired),
                    ),
                ],
                "ready",
                true,
            ),
            (
                vec![upstream(
                    "a",
                    UpstreamState::Unavailable,
                    Some(UpstreamReason::StartupLatched),
                )],
                "degraded",
                false,
            ),
        ];
        for (upstreams, phase, ready) in cases {
            let expected_upstreams = serde_json::to_value(&upstreams).unwrap();
            let json = health_json(AppState {
                health_state: readiness::HealthState::with_upstreams(1_763_625_330_123, upstreams),
                ..AppState::default()
            })
            .await;
            // 既有字段不变。
            assert_eq!(json["status"], "ok", "{phase}");
            assert_eq!(json["service"], "idoris");
            assert_eq!(json["contract_version"], idoris_contracts::CONTRACT_VERSION);
            // 故意写死字面量（同 TS 的 health-identity 测试）：当前版本号是 1.7.0；
            // 谁改了常量，这里会失败。
            assert_eq!(json["contract_version"], "1.7.0");
            assert!(json["version"].is_string());
            assert!(json["instance_id"].is_string());
            assert_eq!(json["components"], 0);
            assert_eq!(json["dev_no_key_enabled"], false);
            // 新增字段。
            assert_eq!(json["phase"], phase);
            assert_eq!(json["ready"], ready);
            assert_eq!(json["started_at_ms"], 1_763_625_330_123_u64);
            assert_eq!(json["registered"], false);
            assert_eq!(json["upstreams"], expected_upstreams);
            // 恰好这十二个键：没有多出任何字段（尤其没有任何形式的 nonce）。
            let mut keys = json
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>();
            keys.sort_unstable();
            assert_eq!(
                keys,
                [
                    "components",
                    "contract_version",
                    "dev_no_key_enabled",
                    "instance_id",
                    "phase",
                    "ready",
                    "registered",
                    "service",
                    "started_at_ms",
                    "status",
                    "upstreams",
                    "version",
                ]
            );
        }
    }

    #[tokio::test]
    async fn health_registered_follows_the_snapshot_and_a_default_state_is_degraded_with_no_upstreams()
     {
        let state = AppState::default();
        let json = health_json(state.clone()).await;
        assert_eq!(json["phase"], "degraded");
        assert_eq!(json["ready"], false);
        assert_eq!(json["registered"], false);
        assert_eq!(json["upstreams"], json!([]));
        assert!(json["started_at_ms"].as_u64().unwrap() > 1_735_689_600_000);
        state.health_state.set_registered(true);
        assert_eq!(health_json(state).await["registered"], true);
    }

    /// `/health` 只读后台探测器写好的快照、不做上游 I/O（这由 `health()` 处理函数的结构保证）：Supervisor 的 actor
    /// 正卡在启动采样里、一个字都不答时，它也照常返回（Agent24 对它有 2 秒超时，连续 3 次超时就判卡死并 SIGTERM）。
    /// 本测试只能抓住「无界地等上游」这一类退化（阈值 3 秒，给很忙的机器留足余量），不是 200 毫秒预算的断言。
    #[tokio::test]
    async fn health_answers_immediately_even_when_a_supervisor_never_answers() {
        use idoris_backend::{
            BackendError, BackendStatus, ChatRequest, ChatResponse, ModelInfo, RuntimeAdapter,
            Supervisor, SupervisorConfig,
        };
        struct StuckAdapter;
        #[async_trait::async_trait]
        impl RuntimeAdapter for StuckAdapter {
            fn load_fence_path(&self) -> Result<std::path::PathBuf, BackendError> {
                Ok(idoris_backend::mock::temporary_load_fence_path())
            }
            async fn list(&self) -> Result<Vec<ModelInfo>, BackendError> {
                Ok(Vec::new())
            }
            async fn load(
                &self,
                _id: &str,
                _policy: Option<&idoris_contracts::LoadPolicy>,
            ) -> Result<(), BackendError> {
                Ok(())
            }
            async fn unload(&self, _id: &str) -> Result<(), BackendError> {
                Ok(())
            }
            async fn status(&self) -> Result<BackendStatus, BackendError> {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                Err(BackendError::internal("never"))
            }
            async fn probe_ready(&self, _id: &str) -> Result<bool, BackendError> {
                Ok(false)
            }
            async fn chat(
                &self,
                _req: ChatRequest,
                _cancel: tokio_util::sync::CancellationToken,
            ) -> Result<ChatResponse, BackendError> {
                Err(BackendError::internal("chat"))
            }
        }
        let card = sample_component_card("stuck");
        let handle = Supervisor::spawn(
            std::sync::Arc::new(StuckAdapter),
            SupervisorConfig::default(),
        )
        .unwrap();
        let runtimes =
            runtime::RuntimeRegistry::from(dispatch::BoundSupervisor::new(&card, handle));
        // Supervisor 的启动采样要睡 30 秒；处理函数若无界地等它，就会超出这里的 3 秒。阈值留足调度余量，
        // 因为这个测试要在很忙的机器上稳定通过；它锁的是「不会无界地等上游」，不是 200 毫秒的预算
        // （一个带 200 毫秒超时去问 Supervisor 的实现，这条测试也会通过）。
        let json = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            health_json(AppState {
                cards: vec![card],
                runtimes,
                ..AppState::default()
            }),
        )
        .await
        .expect("/health must not wait for an upstream or a supervisor");
        assert_eq!(json["status"], "ok");
    }

    #[tokio::test]
    async fn remote_bind_requires_bearer_on_every_registered_route_except_health() {
        let app = build_app(AppState {
            remote_bind_requires_auth: true,
            ..AppState::default()
        });
        let routes = [
            ("GET", "/v1/models"),
            ("GET", "/v1/models/local"),
            ("GET", "/v1/recommendation?role=chat"),
            ("GET", "/capabilities"),
            ("GET", "/idoris/tenants/acme/usage"),
            ("GET", "/idoris/tenants/acme/audit"),
            ("GET", "/idoris/tenants/acme/requests/record-1"),
            ("GET", "/idoris/tenants/acme/budget"),
            ("POST", "/v1/chat/completions"),
            ("POST", "/v1/embeddings"),
            ("POST", "/v1/rerank"),
            ("POST", "/v1/messages"),
        ];
        for (method, uri) in routes {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {uri}"
            );
        }
        let health = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);
    }

    /// Codex 预审 M1：`/health` 在每一个 phase 里都是 200（Agent24 靠 `phase` 字段而不是状态码判断）。
    #[tokio::test]
    async fn health_is_200_in_every_phase() {
        use crate::readiness::{HealthState, UpstreamState, UpstreamStatus};
        for (state, phase) in [
            (UpstreamState::Starting, "starting"),
            (UpstreamState::Restarting, "starting"),
            (UpstreamState::Ready, "ready"),
            (UpstreamState::Failed, "degraded"),
        ] {
            let health = HealthState::with_upstreams(
                0,
                vec![UpstreamStatus {
                    id: "omlx".into(),
                    engine_kind: "omlx".into(),
                    state,
                    reason: None,
                    managed: true,
                    owned: false,
                }],
            );
            let app = build_app(AppState {
                health_state: health,
                ..AppState::default()
            });
            let response = app
                .oneshot(
                    Request::builder()
                        .uri("/health")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{state:?}");
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(json["phase"], phase, "{state:?}");
        }
    }

    #[tokio::test]
    async fn health_components_count_reflects_loaded_cards() {
        let state = AppState {
            cards: vec![sample_component_card("a"), sample_component_card("b")],
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["components"], 2);
    }

    #[tokio::test]
    async fn unknown_routes_return_404_not_found() {
        // Matches `packages/router/src/server.ts`'s own catch-all exactly
        // (`conformance/tests/response-headers.test.ts` locks 404 for an
        // unknown path); `/v1/models` has its own real-route tests
        // elsewhere and is no longer a stand-in for "genuinely unimplemented".
        let app = build_app(AppState::default());
        let response = app
            .oneshot(Request::builder().uri("/nope").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().contains_key(HEADER_RECORD_ID));
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "not_found");
    }

    pub(super) fn post_chat(body: &str, headers: &[(&str, &str)]) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("content-type", "application/json");
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        builder.body(Body::from(body.to_owned())).unwrap()
    }

    fn memory_record_store() -> Arc<std::sync::Mutex<TenantStore>> {
        Arc::new(std::sync::Mutex::new(
            TenantStore::new(Connection::open_in_memory().unwrap()).unwrap(),
        ))
    }

    #[tokio::test]
    async fn audit_finalized_dual_write_covers_early_errors_with_exact_terminal_facts() {
        let store = memory_record_store();
        let event_log =
            Arc::new(EventLogStore::new(Connection::open_in_memory().unwrap()).unwrap());
        let response = build_app(AppState {
            record_store: Some(store.clone()),
            event_log: Some(event_log.clone()),
            ..AppState::default()
        })
        .oneshot(post_chat("{", &[]))
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        let legacy = audit_rows(&store);
        assert_eq!(legacy.len(), 1);
        let events = event_log
            .events_for_record(Some(budget::PERSONAL_TENANT_ID), &record_id)
            .unwrap();
        assert_eq!(
            events.len(),
            1,
            "early parse failure has only terminal audit fact"
        );
        let event = &events[0].event;
        assert_eq!(event.event_type, EventType::AuditFinalized);
        assert_eq!(event.request_id.as_deref(), Some(record_id.as_str()));
        assert_eq!(event.metadata["http_status"], json!(400));
        assert_eq!(event.metadata["reason"], legacy[0].payload["reason"]);
        assert_eq!(
            event.metadata["latency_ms"],
            legacy[0].payload["latency_ms"]
        );
        assert_eq!(
            event.ts_utc_ms,
            legacy[0].payload["ts_utc"].as_i64().unwrap()
        );
        assert_eq!(event.metadata["component"], json!("router"));
        assert_eq!(event.metadata["privacy"], legacy[0].payload["privacy"]);
        assert!(!event.metadata.contains_key("intent"));
    }

    #[tokio::test]
    async fn audit_finalized_is_written_without_legacy_record_store() {
        let event_log =
            Arc::new(EventLogStore::new(Connection::open_in_memory().unwrap()).unwrap());
        let response = build_app(AppState {
            event_log: Some(event_log.clone()),
            ..AppState::default()
        })
        .oneshot(post_chat("{", &[]))
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap();
        let audit = queries::audit::query_event_audit(
            &event_log,
            budget::PERSONAL_TENANT_ID,
            Some(budget::PERSONAL_TENANT_ID),
            &queries::audit::AuditQuery {
                from: None,
                to: None,
                limit: None,
                record_id: Some(record_id.to_string()),
            },
        )
        .unwrap();
        assert_eq!(audit.records.len(), 1);
        assert_eq!(audit.records[0].payload["status"], json!(400));
    }

    #[tokio::test]
    async fn control_in_optional_audit_headers_does_not_drop_terminal_event() {
        for header in ["x-idoris-intent", "x-idoris-privacy"] {
            let store = memory_record_store();
            let event_log =
                Arc::new(EventLogStore::new(Connection::open_in_memory().unwrap()).unwrap());
            let response = build_app(AppState {
                record_store: Some(store.clone()),
                event_log: Some(event_log.clone()),
                ..AppState::default()
            })
            .oneshot(post_chat("{", &[(header, "left\tright")]))
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let record_id = response
                .headers()
                .get(HEADER_RECORD_ID)
                .unwrap()
                .to_str()
                .unwrap();
            let rows = audit_rows(&store);
            assert_eq!(rows.len(), 1);
            let events = event_log
                .events_for_record(Some(budget::PERSONAL_TENANT_ID), record_id)
                .unwrap();
            assert_eq!(events.len(), 1, "{header}");
            assert_eq!(events[0].event.event_type, EventType::AuditFinalized);
            let field = if header == "x-idoris-intent" {
                "intent"
            } else {
                "privacy"
            };
            assert!(!events[0].event.metadata.contains_key(field));
            assert!(!rows[0].payload.contains_key(field));
        }
    }

    #[tokio::test]
    async fn audit_finalized_uses_the_same_request_id_boundary_as_request_received() {
        let cases = [
            ("r".repeat(128), true),
            ("r".repeat(129), false),
            ("r".repeat(audit::MAX_FIELD_UTF16_UNITS), false),
            ("r".repeat(audit::MAX_FIELD_UTF16_UNITS + 1), false),
            ("left\tright".to_string(), false),
        ];
        for (request_id, preserves_caller_id) in cases {
            let store = memory_record_store();
            let event_log =
                Arc::new(EventLogStore::new(Connection::open_in_memory().unwrap()).unwrap());
            let response = build_app(AppState {
                record_store: Some(store.clone()),
                event_log: Some(event_log.clone()),
                ..AppState::default()
            })
            .oneshot(post_chat("{", &[(HEADER_REQUEST_ID, request_id.as_str())]))
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let record_id = response
                .headers()
                .get(HEADER_RECORD_ID)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            let expected_request_id = if preserves_caller_id {
                request_id.as_str()
            } else {
                record_id.as_str()
            };

            let legacy = audit_rows(&store);
            assert_eq!(legacy.len(), 1);
            assert_eq!(legacy[0].payload["request_id"], json!(expected_request_id));

            let event_records = queries::audit::query_event_audit(
                &event_log,
                budget::PERSONAL_TENANT_ID,
                Some(budget::PERSONAL_TENANT_ID),
                &queries::audit::AuditQuery {
                    from: None,
                    to: None,
                    limit: None,
                    record_id: Some(record_id.clone()),
                },
            )
            .unwrap();
            assert_eq!(event_records.records.len(), 1);
            assert_eq!(event_records.records[0].request_id, expected_request_id);
            assert_eq!(
                event_records.records[0].payload["request_id"],
                json!(expected_request_id)
            );

            let events = event_log
                .events_for_record(Some(budget::PERSONAL_TENANT_ID), &record_id)
                .unwrap();
            let terminal = events.last().unwrap();
            assert_eq!(terminal.event.event_type, EventType::AuditFinalized);
            assert_eq!(
                terminal.event.request_id.as_deref(),
                Some(expected_request_id)
            );
        }
    }

    #[test]
    fn audit_tenant_scope_matches_event_log_identifier_boundary() {
        let state = AppState {
            deploy_mode: idoris_contracts::DeployMode::Tenant,
            ..AppState::default()
        };
        let accepted = "t".repeat(128);
        let mut headers = HeaderMap::new();
        headers.insert("x-idoris-tenant", HeaderValue::from_str(&accepted).unwrap());
        assert_eq!(
            audit_tenant_id(&state, &headers).as_deref(),
            Some(accepted.as_str())
        );

        for rejected in ["t".repeat(129), "left\tright".to_string()] {
            let mut headers = HeaderMap::new();
            headers.insert("x-idoris-tenant", HeaderValue::from_str(&rejected).unwrap());
            assert_eq!(audit_tenant_id(&state, &headers), None);
        }
    }

    fn audit_rows(
        store: &Arc<std::sync::Mutex<TenantStore>>,
    ) -> Vec<idoris_tenancy::store::TenantRecord> {
        store
            .lock()
            .unwrap()
            .list(Some(budget::PERSONAL_TENANT_ID), Some(RecordKind::Audit))
            .unwrap()
    }

    fn usage_rows(
        store: &Arc<std::sync::Mutex<TenantStore>>,
    ) -> Vec<idoris_tenancy::store::TenantRecord> {
        store
            .lock()
            .unwrap()
            .list(Some(budget::PERSONAL_TENANT_ID), Some(RecordKind::Usage))
            .unwrap()
    }

    async fn wait_audit_rows(
        store: &Arc<std::sync::Mutex<TenantStore>>,
        expected: usize,
    ) -> Vec<idoris_tenancy::store::TenantRecord> {
        for _ in 0..100 {
            let rows = audit_rows(store);
            if rows.len() == expected {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let rows = audit_rows(store);
        assert_eq!(rows.len(), expected, "audit finalizer did not settle");
        rows
    }

    async fn wait_usage_rows(
        store: &Arc<std::sync::Mutex<TenantStore>>,
        expected: usize,
    ) -> Vec<idoris_tenancy::store::TenantRecord> {
        for _ in 0..100 {
            let rows = usage_rows(store);
            if rows.len() == expected {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let rows = usage_rows(store);
        assert_eq!(rows.len(), expected, "usage finalizer did not settle");
        rows
    }

    fn usage_query_state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("usage.sqlite3");
        let store = TenantStore::open(&db).unwrap();
        let ledger = BudgetLedger::open(&db).unwrap();
        ledger
            .configure_tenant("acme", 10_000, "Asia/Bangkok", SpendGate::PaidOnly)
            .unwrap();
        let mut payload = Map::new();
        payload.insert("ts_utc".into(), json!(1_789_430_400_000_i64));
        payload.insert("cost_minor".into(), json!(100));
        payload.insert("tokens_in".into(), json!(1000));
        payload.insert("tokens_out".into(), json!(500));
        store
            .put(
                Some("acme"),
                &TenantRecord {
                    tenant_id: "acme".into(),
                    kind: RecordKind::Usage,
                    record_id: "usage-1".into(),
                    request_id: "request-1".into(),
                    origin_record_id: None,
                    payload,
                },
            )
            .unwrap();
        let state = AppState {
            record_store: Some(Arc::new(std::sync::Mutex::new(store))),
            budget_ledger: Some(Arc::new(ledger)),
            ..AppState::default()
        };
        (dir, state)
    }

    fn get_usage(uri: &str, tenant: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder().method("GET").uri(uri);
        if let Some(tenant) = tenant {
            builder = builder.header("x-idoris-tenant", tenant);
        }
        builder.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn usage_query_returns_trusted_timezone_range_and_totals() {
        let (_dir, state) = usage_query_state();
        let response = build_app(state)
            .oneshot(get_usage(
                "/idoris/tenants/acme/usage?period=2026-09",
                Some("acme"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["tenant_id"], "acme");
        assert_eq!(json["billing_timezone"], "Asia/Bangkok");
        assert_eq!(json["range_utc"]["from"], "2026-08-31T17:00:00Z");
        assert_eq!(json["range_utc"]["to"], "2026-09-30T17:00:00Z");
        assert_eq!(json["totals"]["cost_minor"], json!(100.0));
        assert_eq!(json["totals"]["tokens_in"], json!(1000.0));
        assert_eq!(json["totals"]["tokens_out"], json!(500.0));
        assert_eq!(json["totals"]["calls"], 1);
    }

    #[tokio::test]
    async fn usage_query_rejects_missing_mismatched_duplicate_scope_and_timezone_override() {
        let (_dir, state) = usage_query_state();
        let app = build_app(state);
        for request in [
            get_usage("/idoris/tenants/acme/usage?period=2026-09", None),
            get_usage("/idoris/tenants/acme/usage?period=2026-09", Some("other")),
            get_usage(
                "/idoris/tenants/acme/usage?period=2026-09&timezone=UTC",
                Some("acme"),
            ),
        ] {
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }

        let duplicate = Request::builder()
            .method("GET")
            .uri("/idoris/tenants/acme/usage?period=2026-09")
            .header("x-idoris-tenant", "acme")
            .header("x-idoris-tenant", "other")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(duplicate).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn usage_query_unknown_tenant_fails_closed() {
        let (_dir, state) = usage_query_state();
        let response = build_app(state)
            .oneshot(get_usage(
                "/idoris/tenants/missing/usage?period=2026-09",
                Some("missing"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn budget_query_reports_remaining_available_and_is_read_only() {
        let (_dir, state) = usage_query_state();
        let ledger = state.budget_ledger.as_ref().unwrap().clone();
        let scope = BudgetScope::new("acme", "key-1", "omlx", "model-1");
        let reservation = ledger.reserve(&scope, Price::Known(600)).unwrap();
        let before = ledger.tenant_readview("acme").unwrap();
        assert_eq!(before.remaining_minor, 10_000);
        assert_eq!(before.reserved_minor, 600);
        assert_eq!(before.available_minor, 9_400);

        let response = build_app(state)
            .oneshot(get_usage("/idoris/tenants/acme/budget", Some("acme")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["tenant_id"], "acme");
        assert_eq!(json["billing_timezone"], "Asia/Bangkok");
        assert_eq!(json["limit_minor"], 10_000);
        assert_eq!(json["spent_minor"], 0);
        assert_eq!(json["reserved_minor"], 600);
        assert_eq!(json["remaining_minor"], 10_000);
        assert_eq!(json["available_minor"], 9_400);
        assert_eq!(json["scope"], "paid_only");

        let after = ledger.tenant_readview("acme").unwrap();
        assert_eq!(after, before);
        ledger.release("acme", &reservation).unwrap();
    }

    #[tokio::test]
    async fn budget_query_rejects_bad_scope_and_unknown_tenant() {
        let (_dir, state) = usage_query_state();
        let app = build_app(state);
        for request in [
            get_usage("/idoris/tenants/acme/budget", None),
            get_usage("/idoris/tenants/acme/budget", Some("other")),
        ] {
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }

        let duplicate = Request::builder()
            .method("GET")
            .uri("/idoris/tenants/acme/budget")
            .header("x-idoris-tenant", "acme")
            .header("x-idoris-tenant", "other")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(duplicate).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = app
            .oneshot(get_usage("/idoris/tenants/missing/budget", Some("missing")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn audit_query_http_scopes_filters_and_rejects_unknown_params() {
        let event_log =
            Arc::new(EventLogStore::new(Connection::open_in_memory().unwrap()).unwrap());
        for (tenant, id, ts) in [
            (budget::PERSONAL_TENANT_ID, "own", 2_000_i64),
            ("other", "private", 1_500_i64),
        ] {
            let event = NewEvent {
                event_id: Uuid::new_v4().to_string(),
                tenant_id: tenant.into(),
                record_id: id.into(),
                event_type: EventType::AuditFinalized,
                ts_utc_ms: ts,
                request_id: Some(format!("request-{id}")),
                session_id: None,
                trace_id: None,
                parent_id: None,
                origin_record_id: None,
                metadata: std::collections::BTreeMap::from([
                    ("component".into(), json!("router")),
                    ("http_status".into(), json!(200)),
                    ("reason".into(), json!("intent_match: routed")),
                    ("latency_ms".into(), json!(1)),
                ]),
            };
            event_log.append(Some(tenant), &event).unwrap();
        }
        let app = build_app(AppState {
            event_log: Some(event_log),
            ..AppState::default()
        });
        let tenant = budget::PERSONAL_TENANT_ID;

        let own = app
            .clone()
            .oneshot(get_usage(
                &format!("/idoris/tenants/{tenant}/audit?record_id=own"),
                Some(tenant),
            ))
            .await
            .unwrap();
        assert_eq!(own.status(), StatusCode::OK);
        let body = own.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["records"].as_array().unwrap().len(), 1);
        assert_eq!(json["records"][0]["record_id"], "own");

        let cross_tenant_id = app
            .clone()
            .oneshot(get_usage(
                &format!("/idoris/tenants/{tenant}/audit?record_id=private"),
                Some(tenant),
            ))
            .await
            .unwrap();
        assert_eq!(cross_tenant_id.status(), StatusCode::OK);
        let body = cross_tenant_id
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(json["records"].as_array().unwrap().is_empty());

        let mismatch = app
            .clone()
            .oneshot(get_usage(
                &format!("/idoris/tenants/{tenant}/audit"),
                Some("other"),
            ))
            .await
            .unwrap();
        assert_eq!(mismatch.status(), StatusCode::BAD_REQUEST);

        let unknown = app
            .oneshot(get_usage(
                &format!("/idoris/tenants/{tenant}/audit?timezone=UTC"),
                Some(tenant),
            ))
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    }

    fn legacy_only_audit_row(store: &Arc<std::sync::Mutex<TenantStore>>, record_id: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let mut payload = Map::new();
        payload.insert("request_id".into(), json!(format!("request-{record_id}")));
        payload.insert("component".into(), json!("router"));
        payload.insert("status".into(), json!(200));
        payload.insert("reason".into(), json!("intent_match: routed"));
        payload.insert("latency_ms".into(), json!(1));
        payload.insert("ts_utc".into(), json!(now));
        store
            .lock()
            .unwrap()
            .put(
                Some(budget::PERSONAL_TENANT_ID),
                &TenantRecord {
                    tenant_id: budget::PERSONAL_TENANT_ID.into(),
                    kind: RecordKind::Audit,
                    record_id: record_id.into(),
                    request_id: format!("request-{record_id}"),
                    origin_record_id: None,
                    payload,
                },
            )
            .unwrap();
    }

    #[tokio::test]
    async fn audit_query_http_is_unavailable_with_only_the_legacy_record_store() {
        // A real request lands a legacy audit row, but `/audit` never falls
        // back to that store: without an Event Log it is unavailable.
        let store = memory_record_store();
        let app = build_app(AppState {
            record_store: Some(store.clone()),
            ..AppState::default()
        });
        let request = app
            .clone()
            .oneshot(post_chat("{not valid json", &[]))
            .await
            .unwrap();
        assert_eq!(request.status(), StatusCode::BAD_REQUEST);
        let record_id = request
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(audit_rows(&store)[0].record_id, record_id);

        let tenant = budget::PERSONAL_TENANT_ID;
        for uri in [
            format!("/idoris/tenants/{tenant}/audit"),
            format!("/idoris/tenants/{tenant}/audit?record_id={record_id}"),
        ] {
            let response = app
                .clone()
                .oneshot(get_usage(&uri, Some(tenant)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["error"]["type"], "audit_unavailable");
            assert!(
                !String::from_utf8(body.to_vec())
                    .unwrap()
                    .contains(&record_id)
            );
        }
    }

    #[tokio::test]
    async fn audit_query_http_never_returns_rows_present_only_in_the_legacy_record_store() {
        // With both stores configured, a real request dual-writes its audit
        // fact; a row planted only in the legacy store must stay invisible.
        let store = memory_record_store();
        let event_log =
            Arc::new(EventLogStore::new(Connection::open_in_memory().unwrap()).unwrap());
        legacy_only_audit_row(&store, "legacy-only");
        let app = build_app(AppState {
            record_store: Some(store.clone()),
            event_log: Some(event_log),
            ..AppState::default()
        });
        let request = app
            .clone()
            .oneshot(post_chat("{not valid json", &[]))
            .await
            .unwrap();
        assert_eq!(request.status(), StatusCode::BAD_REQUEST);
        let dual_written = request
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let mut legacy_ids = audit_rows(&store)
            .into_iter()
            .map(|row| row.record_id)
            .collect::<Vec<_>>();
        legacy_ids.sort();
        let mut expected_legacy_ids = vec!["legacy-only".to_string(), dual_written.clone()];
        expected_legacy_ids.sort();
        assert_eq!(legacy_ids, expected_legacy_ids);

        let tenant = budget::PERSONAL_TENANT_ID;
        let all = app
            .clone()
            .oneshot(get_usage(
                &format!("/idoris/tenants/{tenant}/audit"),
                Some(tenant),
            ))
            .await
            .unwrap();
        assert_eq!(all.status(), StatusCode::OK);
        let body = all.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let ids = json["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["record_id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ids, [dual_written.as_str()]);
        assert!(
            !String::from_utf8(body.to_vec())
                .unwrap()
                .contains("legacy-only")
        );

        let filtered = app
            .oneshot(get_usage(
                &format!("/idoris/tenants/{tenant}/audit?record_id=legacy-only"),
                Some(tenant),
            ))
            .await
            .unwrap();
        assert_eq!(filtered.status(), StatusCode::OK);
        let body = filtered.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(json["records"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn chat_completions_rejects_invalid_json() {
        let store = memory_record_store();
        let app = build_app(AppState {
            record_store: Some(store.clone()),
            ..AppState::default()
        });
        let response = app
            .oneshot(post_chat("{not valid json", &[]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response_record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "invalid_json");
        let rows = audit_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].record_id, response_record_id);
        assert_eq!(rows[0].payload["status"], json!(400));
    }

    #[tokio::test]
    async fn oversized_intent_still_records_invalid_json_once() {
        let store = memory_record_store();
        let app = build_app(AppState {
            record_store: Some(store.clone()),
            ..AppState::default()
        });
        let long_intent = "x".repeat(audit::MAX_FIELD_UTF16_UNITS + 1);
        let response = app
            .oneshot(post_chat(
                "{not valid json",
                &[("x-idoris-intent", long_intent.as_str())],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response_record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let rows = audit_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].record_id, response_record_id);
        assert_eq!(rows[0].payload["request_id"], json!(response_record_id));
        assert!(rows[0].payload.get("intent").is_none());
    }

    #[tokio::test]
    async fn chat_completions_rejects_a_non_object_body() {
        let app = build_app(AppState::default());
        for body in ["null", "[]", "1"] {
            let response = app.clone().oneshot(post_chat(body, &[])).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(json["error"]["type"], "invalid_body");
        }
    }

    /// Ordering lock: an invalid body shape must be reported before header
    /// validation runs, even when a header is also invalid.
    #[tokio::test]
    async fn chat_completions_invalid_body_outranks_invalid_headers() {
        let app = build_app(AppState::default());
        let response = app
            .oneshot(post_chat("[]", &[("x-idoris-privacy", "bogus")]))
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "invalid_body");
    }

    #[tokio::test]
    async fn chat_completions_rejects_invalid_privacy_header() {
        let app = build_app(AppState::default());
        let response = app
            .oneshot(post_chat("{}", &[("x-idoris-privacy", "bogus")]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "invalid_privacy");
    }

    #[tokio::test]
    async fn chat_completions_rejects_unknown_role() {
        let app = build_app(AppState::default());
        let response = app
            .oneshot(post_chat(r#"{"model":"idoris/nope"}"#, &[]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "unknown_role");
    }

    #[tokio::test]
    async fn chat_completions_tenant_mode_requires_tenant_header() {
        let state = AppState {
            deploy_mode: idoris_contracts::DeployMode::Tenant,
            ..AppState::default()
        };
        let (app, key) = tenant_test_app(state, "acme");
        let response = app
            .oneshot(tenant_test_request(post_chat("{}", &[]), &key))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "tenant_missing");
    }

    #[tokio::test]
    async fn chat_completions_no_components_is_local_only_unavailable() {
        // No cards at all: decide() rejects before any candidate is
        // chosen, so there's no X-iDoris-Served-Locality to set, and per
        // R2-D task 3, zero remote egress is trivially true (no remote
        // path exists yet).
        let store = memory_record_store();
        let app = build_app(AppState {
            record_store: Some(store.clone()),
            ..AppState::default()
        });
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!response.headers().contains_key(HEADER_SERVED_LOCALITY));
        let response_record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "local_only_unavailable");
        let rows = audit_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].record_id, response_record_id);
        assert_eq!(
            rows[0].payload["reason"],
            json!("privacy_enforced: no_eligible_candidate")
        );
    }

    /// A candidate was chosen (decide() succeeded) but no Supervisor is
    /// wired: still 503 local_only_unavailable, but now WITH
    /// X-iDoris-Served-Locality set, since a candidate genuinely was
    /// selected before the failure.
    #[tokio::test]
    async fn chat_completions_candidate_chosen_but_no_supervisor_still_sets_served_locality() {
        let state = AppState {
            cards: vec![sample_component_card("local-1")],
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers().get(HEADER_SERVED_LOCALITY).unwrap(),
            "loopback"
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "local_only_unavailable");
        // reason_code carries the specific backend error, distinct from
        // the spec-level `type` -- here it's supervisor_unavailable, not
        // some other reason a real backend call could fail for.
        assert_eq!(json["error"]["reason_code"], "supervisor_unavailable");
    }

    #[tokio::test]
    async fn chat_completions_succeeds_against_a_mock_supervisor() {
        let card = sample_component_card("local-1");
        let store = memory_record_store();
        let adapter = std::sync::Arc::new(idoris_backend::MockAdapter::new(vec![
            idoris_backend::ModelInfo {
                id: "local-1".to_string(),
                memory_gb: 1.0,
            },
        ]));
        let supervisor =
            idoris_backend::Supervisor::spawn(adapter, idoris_backend::SupervisorConfig::default())
                .unwrap();
        let state = AppState {
            cards: vec![card.clone()],
            runtimes: Some(dispatch::BoundSupervisor::new(&card, supervisor)).into(),
            record_store: Some(store.clone()),
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hello there"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(HEADER_SERVED_LOCALITY).unwrap(),
            "loopback"
        );
        assert!(response.headers().contains_key(HEADER_RECORD_ID));
        assert!(!response.headers().contains_key(HEADER_COST_MINOR)); // free: no charge
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["object"], "chat.completion");
        assert_eq!(json["model"], "local-1");
        assert!(
            json["choices"][0]["message"]["content"]
                .as_str()
                .unwrap()
                .contains("hello there")
        );
        let usage = usage_rows(&store);
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].payload["cost_minor"], json!(0));
        assert_eq!(
            usage[0].payload["tokens_in"],
            json["usage"]["prompt_tokens"]
        );
        assert_eq!(
            usage[0].payload["tokens_out"],
            json["usage"]["completion_tokens"]
        );
    }

    #[tokio::test]
    async fn chat_request_freezes_one_readiness_snapshot_for_all_decide_passes() {
        let card = sample_component_card("local-1");
        let adapter = std::sync::Arc::new(idoris_backend::MockAdapter::new(vec![
            idoris_backend::ModelInfo {
                id: "local-1".to_string(),
                memory_gb: 1.0,
            },
        ]));
        let supervisor =
            idoris_backend::Supervisor::spawn(adapter, idoris_backend::SupervisorConfig::default())
                .unwrap();
        supervisor
            .load(
                "local-1",
                1.0,
                idoris_contracts::load_policy::LoadPolicy {
                    mode: idoris_contracts::load_policy::LoadMode::OnDemand,
                    keepalive: idoris_contracts::load_policy::Keepalive::IdleTtl { idle_ttl_s: 60 },
                    admission: idoris_contracts::load_policy::Admission::Coexist,
                },
            )
            .await
            .unwrap();
        let runtimes: runtime::RuntimeRegistry =
            dispatch::BoundSupervisor::new(&card, supervisor).into();
        let state = AppState {
            cards: vec![card],
            runtimes: runtimes.clone(),
            ..AppState::default()
        };

        let response = build_app(state)
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hi"}]}"#,
                &[("X-iDoris-Session", "run-42")],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(runtimes.ready_snapshot_calls(), 1);
    }

    #[tokio::test]
    async fn chat_request_serves_the_exact_ready_session_target_from_one_snapshot() {
        // Two equal-cost eligible targets, only one exact-ready. Running both
        // orientations under one session key means rendezvous hashing alone
        // cannot explain the pick; the single frozen readiness view must.
        for ready in ["local-a", "local-b"] {
            let cards = vec![
                sample_component_card("local-a"),
                sample_component_card("local-b"),
            ];
            let mut adapters = Vec::new();
            let mut bound = Vec::new();
            for card in &cards {
                let id = card.provider.id.clone();
                let adapter = std::sync::Arc::new(idoris_backend::MockAdapter::new(vec![
                    idoris_backend::ModelInfo {
                        id: id.clone(),
                        memory_gb: 1.0,
                    },
                ]));
                let supervisor = idoris_backend::Supervisor::spawn(
                    adapter.clone(),
                    idoris_backend::SupervisorConfig::default(),
                )
                .unwrap();
                // Warm with dispatch's default policy so serving the ready
                // target is an idempotent no-op rather than a policy re-apply.
                if id == ready {
                    supervisor
                        .load(
                            id.as_str(),
                            1.0,
                            idoris_contracts::load_policy::LoadPolicy {
                                mode: idoris_contracts::load_policy::LoadMode::OnDemand,
                                keepalive: idoris_contracts::load_policy::Keepalive::IdleTtl {
                                    idle_ttl_s: 300,
                                },
                                admission: idoris_contracts::load_policy::Admission::Coexist,
                            },
                        )
                        .await
                        .unwrap();
                }
                bound.push(dispatch::BoundSupervisor::new(card, supervisor));
                adapters.push((id, adapter));
            }
            let runtimes = runtime::RuntimeRegistry::from_supervisors(bound);
            let event_log =
                Arc::new(EventLogStore::new(Connection::open_in_memory().unwrap()).unwrap());
            let state = AppState {
                cards,
                runtimes: runtimes.clone(),
                event_log: Some(event_log.clone()),
                ..AppState::default()
            };

            let response = build_app(state)
                .oneshot(post_chat(
                    r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hi"}]}"#,
                    &[("X-iDoris-Session", "run-42")],
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{ready}");
            assert_eq!(runtimes.ready_snapshot_calls(), 1, "{ready}");
            assert_eq!(
                response.headers().get(HEADER_SERVED_LOCALITY).unwrap(),
                "loopback"
            );
            let record_id = response
                .headers()
                .get(HEADER_RECORD_ID)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(json["model"], ready);

            // Only the ready upstream executed: the other was never loaded,
            // and MockAdapter refuses chat for a model it has not loaded.
            for (id, adapter) in &adapters {
                let expected_loads = u32::from(id == ready);
                assert_eq!(adapter.load_call_count(id), expected_loads, "{ready}: {id}");
            }
            // No provider header exists; the Event Log names the provider.
            let chain = event_log
                .events_for_record(Some(budget::PERSONAL_TENANT_ID), &record_id)
                .unwrap();
            for event_type in [EventType::Decided, EventType::Dispatched] {
                let event = chain
                    .iter()
                    .find(|event| event.event.event_type == event_type)
                    .unwrap();
                assert_eq!(event.event.metadata["provider_id"], json!(ready));
            }
        }
    }

    #[tokio::test]
    async fn chat_completions_paid_candidate_without_a_ledger_is_a_server_error() {
        let state = AppState {
            cards: vec![paid_component_card("paid-1")],
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        // Not 402: no ledger at all is a setup gap, not a spend decision.
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            response.headers().get(HEADER_SERVED_LOCALITY).unwrap(),
            "loopback"
        );
    }

    // TempDir must outlive the BudgetLedger using its path.
    pub(super) fn configured_budget_ledger(
        limit_minor: i64,
    ) -> (tempfile::TempDir, idoris_tenancy::budget::BudgetLedger) {
        let dir = tempfile::TempDir::new().unwrap();
        let ledger =
            idoris_tenancy::budget::BudgetLedger::open(dir.path().join("b.sqlite3")).unwrap();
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
    async fn chat_completions_paid_candidate_over_budget_is_402_with_a_structured_body() {
        let (_dir, ledger) = configured_budget_ledger(1);
        let state = AppState {
            cards: vec![paid_component_card("paid-1")],
            budget_ledger: Some(std::sync::Arc::new(ledger)),
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
        assert_eq!(
            response.headers().get(HEADER_SERVED_LOCALITY).unwrap(),
            "loopback"
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "budget_exceeded");
        assert_eq!(json["error"]["reason_code"], "budget_exceeded");
        assert_eq!(json["error"]["tenant_id"], budget::PERSONAL_TENANT_ID);
        assert!(json["error"]["topup_hint"].is_string());
    }

    #[tokio::test]
    async fn chat_completions_paid_candidate_settles_and_sets_the_cost_header() {
        let (_dir, ledger) = configured_budget_ledger(1_000_000);
        let store = memory_record_store();
        let adapter = std::sync::Arc::new(idoris_backend::MockAdapter::new(vec![
            idoris_backend::ModelInfo {
                id: "paid-1".to_string(),
                memory_gb: 1.0,
            },
        ]));
        let supervisor =
            idoris_backend::Supervisor::spawn(adapter, idoris_backend::SupervisorConfig::default())
                .unwrap();
        let state = AppState {
            cards: vec![paid_component_card("paid-1")],
            runtimes: Some(dispatch::BoundSupervisor::new(
                &paid_component_card("paid-1"),
                supervisor,
            ))
            .into(),
            budget_ledger: Some(std::sync::Arc::new(ledger)),
            record_store: Some(store.clone()),
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cost_minor = response
            .headers()
            .get(HEADER_COST_MINOR)
            .unwrap()
            .to_str()
            .unwrap()
            .parse::<i64>()
            .unwrap();
        assert!(cost_minor > 0);
        let usage = usage_rows(&store);
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].payload["cost_minor"], json!(cost_minor));
        assert!(usage[0].payload["tokens_in"].is_number());
        assert!(usage[0].payload["tokens_out"].is_number());
    }

    #[tokio::test]
    async fn every_response_gets_a_distinct_record_id() {
        let app = build_app(AppState::default());
        let first = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let second = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let id_of = |r: &Response| {
            r.headers()
                .get(HEADER_RECORD_ID)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        };
        assert_ne!(id_of(&first), id_of(&second));
    }

    /// Regression: axum's default behavior for a matched path with the
    /// wrong method is a bare 405 with no body and no envelope at all —
    /// `build_app` wires `.fallback(not_found)` onto this specific route to
    /// override that default, matching `server.ts`'s own behavior exactly
    /// (its sequential `if` checks never match `GET /v1/chat/completions`
    /// either, so it falls through to the same 404 catch-all a genuinely
    /// unknown path gets — TS has no separate "405 wrong method" case).
    #[tokio::test]
    async fn wrong_method_on_chat_completions_still_uses_the_unified_envelope() {
        let app = build_app(AppState::default());
        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/chat/completions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().contains_key(HEADER_RECORD_ID));
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["type"], "not_found");
    }

    /// A `LoadMode::Resident` `http_service` card (R2-G) — forwarded via
    /// `chat_via_proxy`, never through the (unconfigured, in these tests)
    /// Supervisor.
    pub(super) fn resident_component_card(id: &str, endpoint: &str) -> ComponentCard {
        ComponentCard {
            load_policy: Some(idoris_contracts::load_policy::LoadPolicy {
                mode: idoris_contracts::load_policy::LoadMode::Resident,
                keepalive: idoris_contracts::load_policy::Keepalive::Pinned { pinned: true },
                admission: idoris_contracts::load_policy::Admission::Coexist,
            }),
            endpoint: endpoint.to_string(),
            ..sample_component_card(id)
        }
    }

    #[tokio::test]
    async fn paid_buffered_proxy_settles_explicit_usage_and_cache_replay_does_not_charge_twice() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "id": "chatcmpl-paid",
                "choices": [{"message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 7, "completion_tokens": 11, "total_tokens": 18}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_dir, ledger) = configured_budget_ledger(1_000_000);
        let ledger = std::sync::Arc::new(ledger);
        let mut card = resident_component_card("paid", &server.uri());
        card.provider.cost = paid_component_card("paid").provider.cost;
        let app = build_app(AppState {
            cards: vec![card],
            budget_ledger: Some(ledger.clone()),
            ..AppState::default()
        });
        let body = r#"{"messages":[]}"#;
        let first = app
            .clone()
            .oneshot(post_chat(body, &[("X-iDoris-Request-Id", "paid-once")]))
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        let charged = first
            .headers()
            .get(HEADER_COST_MINOR)
            .unwrap()
            .to_str()
            .unwrap()
            .parse::<i64>()
            .unwrap();
        assert!(charged > 0);
        let settled = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!((settled.spent_minor, settled.reserved_minor), (charged, 0));

        let replay = app
            .oneshot(post_chat(body, &[("X-iDoris-Request-Id", "paid-once")]))
            .await
            .unwrap();
        assert_eq!(replay.status(), StatusCode::OK);
        assert_eq!(
            replay.headers().get(HEADER_CACHED).unwrap(),
            HeaderValue::from_static("true")
        );
        assert!(!replay.headers().contains_key(HEADER_COST_MINOR));
        let after_replay = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(
            (after_replay.spent_minor, after_replay.reserved_minor),
            (charged, 0)
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn paid_buffered_proxy_unsettleable_usage_never_publishes_success_for_replay() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "id": "chatcmpl-overflow",
                "choices": [{"message": {"role": "assistant", "content": "paid secret"}}],
                "usage": {"prompt_tokens": u64::MAX, "completion_tokens": 1}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_dir, ledger) = configured_budget_ledger(1_000_000);
        let ledger = std::sync::Arc::new(ledger);
        let mut card = resident_component_card("paid", &server.uri());
        card.provider.cost = paid_component_card("paid").provider.cost;
        let app = build_app(AppState {
            cards: vec![card],
            budget_ledger: Some(ledger.clone()),
            ..AppState::default()
        });
        let request = || {
            post_chat(
                r#"{"messages":[]}"#,
                &[("X-iDoris-Request-Id", "paid-overflow")],
            )
        };

        let first = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(first.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!first.headers().contains_key(HEADER_CACHED));
        let first_view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(first_view.spent_minor, 0);
        assert!(first_view.reserved_minor > 0);

        let replay = app.oneshot(request()).await.unwrap();
        assert_eq!(replay.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!replay.headers().contains_key(HEADER_CACHED));
        let replay_view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(
            (replay_view.spent_minor, replay_view.reserved_minor),
            (0, first_view.reserved_minor)
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn paid_buffered_proxy_settlement_busy_never_publishes_success_for_replay() {
        use axum::{Router, extract::State, routing::post};
        use idoris_tenancy::budget::{DEFAULT_RESERVATION_TTL_MS, SystemClock};
        use rusqlite::TransactionBehavior;
        use tokio::sync::Notify;

        type UpstreamState = (
            std::sync::Arc<Notify>,
            std::sync::Arc<Notify>,
            std::sync::Arc<std::sync::atomic::AtomicUsize>,
        );
        async fn paid_response(
            State((received, release, calls)): State<UpstreamState>,
        ) -> Json<serde_json::Value> {
            if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                received.notify_one();
                release.notified().await;
            }
            Json(json!({
                "id": "chatcmpl-busy",
                "choices": [{"message": {"role": "assistant", "content": "paid secret"}}],
                "usage": {"prompt_tokens": 7, "completion_tokens": 11}
            }))
        }

        let received = std::sync::Arc::new(Notify::new());
        let release = std::sync::Arc::new(Notify::new());
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let upstream = Router::new()
            .route("/v1/chat/completions", post(paid_response))
            .with_state((received.clone(), release.clone(), calls.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, upstream).await.unwrap();
        });

        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("busy.sqlite3");
        let ledger = BudgetLedger::open_with_busy_timeout(
            &db_path,
            std::sync::Arc::new(SystemClock),
            DEFAULT_RESERVATION_TTL_MS,
            std::time::Duration::from_millis(10),
        )
        .unwrap();
        ledger
            .configure_tenant(
                budget::PERSONAL_TENANT_ID,
                1_000_000,
                "UTC",
                SpendGate::PaidOnly,
            )
            .unwrap();
        let ledger = std::sync::Arc::new(ledger);
        let mut card = resident_component_card("paid", &endpoint);
        card.provider.cost = paid_component_card("paid").provider.cost;
        let app = build_app(AppState {
            cards: vec![card],
            budget_ledger: Some(ledger.clone()),
            ..AppState::default()
        });
        let request = || {
            post_chat(
                r#"{"messages":[]}"#,
                &[("X-iDoris-Request-Id", "paid-busy")],
            )
        };
        let first_app = app.clone();
        let first = tokio::spawn(async move { first_app.oneshot(request()).await.unwrap() });
        tokio::time::timeout(std::time::Duration::from_secs(2), received.notified())
            .await
            .expect("upstream must receive the paid POST");

        let mut blocker = Connection::open(&db_path).unwrap();
        let writer = blocker
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        release.notify_one();
        let first = first.await.unwrap();
        assert_eq!(first.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!first.headers().contains_key(HEADER_CACHED));
        drop(writer);

        let first_view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(first_view.spent_minor, 0);
        assert!(first_view.reserved_minor > 0);
        let replay = app.oneshot(request()).await.unwrap();
        assert_eq!(replay.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!replay.headers().contains_key(HEADER_CACHED));
        let replay_view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(replay_view.reserved_minor, first_view.reserved_minor);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn paid_buffered_proxy_missing_usage_fails_closed_and_keeps_reservation_held() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"id": "chatcmpl-no-usage", "choices": []})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let (_dir, ledger) = configured_budget_ledger(1_000_000);
        let ledger = std::sync::Arc::new(ledger);
        let mut card = resident_component_card("paid", &server.uri());
        card.provider.cost = paid_component_card("paid").provider.cost;
        let app = build_app(AppState {
            cards: vec![card],
            budget_ledger: Some(ledger.clone()),
            ..AppState::default()
        });
        let first = app
            .clone()
            .oneshot(post_chat(
                r#"{"messages":[]}"#,
                &[("X-iDoris-Request-Id", "missing-usage")],
            ))
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::BAD_GATEWAY);
        let first_view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(first_view.spent_minor, 0);
        assert!(first_view.reserved_minor > 0);

        let replay = app
            .oneshot(post_chat(
                r#"{"messages":[]}"#,
                &[("X-iDoris-Request-Id", "missing-usage")],
            ))
            .await
            .unwrap();
        assert_eq!(replay.status(), StatusCode::BAD_GATEWAY);
        let replay_view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(replay_view.spent_minor, 0);
        assert_eq!(replay_view.reserved_minor, first_view.reserved_minor);
        server.verify().await;
    }

    #[tokio::test]
    async fn paid_buffered_proxy_connect_failure_releases_the_reservation() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);

        let (_dir, ledger) = configured_budget_ledger(1_000_000);
        let ledger = std::sync::Arc::new(ledger);
        let mut card = resident_component_card("paid", &endpoint);
        card.provider.cost = paid_component_card("paid").provider.cost;
        let app = build_app(AppState {
            cards: vec![card],
            budget_ledger: Some(ledger.clone()),
            ..AppState::default()
        });

        let response = app
            .oneshot(post_chat(r#"{"messages":[]}"#, &[]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!((view.spent_minor, view.reserved_minor), (0, 0));
    }

    #[tokio::test]
    async fn paid_buffered_proxy_uncertain_500_keeps_only_the_original_reservation() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(500)
                    .set_body_json(json!({"error": "maybe-executed"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let (_dir, ledger) = configured_budget_ledger(1_000_000);
        let ledger = std::sync::Arc::new(ledger);
        let mut card = resident_component_card("paid", &server.uri());
        card.provider.cost = paid_component_card("paid").provider.cost;
        let app = build_app(AppState {
            cards: vec![card],
            budget_ledger: Some(ledger.clone()),
            ..AppState::default()
        });
        let request = || {
            post_chat(
                r#"{"messages":[]}"#,
                &[("X-iDoris-Request-Id", "uncertain-500")],
            )
        };

        let first = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(first.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let first_view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(first_view.spent_minor, 0);
        assert!(first_view.reserved_minor > 0);

        let replay = app.oneshot(request()).await.unwrap();
        assert_eq!(replay.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let replay_view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(replay_view.spent_minor, 0);
        assert_eq!(replay_view.reserved_minor, first_view.reserved_minor);
        server.verify().await;
    }

    #[tokio::test]
    async fn dropping_paid_buffered_proxy_future_keeps_the_inflight_reservation() {
        use axum::{Router, extract::State, routing::post};
        use tokio::sync::Notify;

        async fn hold(State(received): State<std::sync::Arc<Notify>>, body: Bytes) -> &'static str {
            assert!(!body.is_empty());
            received.notify_one();
            std::future::pending::<()>().await;
            unreachable!()
        }

        let received = std::sync::Arc::new(Notify::new());
        let upstream = Router::new()
            .route("/v1/chat/completions", post(hold))
            .with_state(received.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, upstream).await.unwrap();
        });

        let (_dir, ledger) = configured_budget_ledger(1_000_000);
        let ledger = std::sync::Arc::new(ledger);
        let mut card = resident_component_card("paid", &endpoint);
        card.provider.cost = paid_component_card("paid").provider.cost;
        let app = build_app(AppState {
            cards: vec![card],
            budget_ledger: Some(ledger.clone()),
            ..AppState::default()
        });
        let request = post_chat(
            r#"{"messages":[{"role":"user","content":"paid in flight"}]}"#,
            &[("X-iDoris-Request-Id", "drop-paid")],
        );
        let task = tokio::spawn(async move { app.oneshot(request).await.unwrap() });
        tokio::time::timeout(std::time::Duration::from_secs(2), received.notified())
            .await
            .expect("upstream must receive the complete paid POST");
        task.abort();
        let _ = task.await;

        let view = ledger.tenant_readview(budget::PERSONAL_TENANT_ID).unwrap();
        assert_eq!(view.spent_minor, 0);
        assert!(view.reserved_minor > 0);
        server.abort();
    }

    #[tokio::test]
    async fn paid_streaming_proxy_remains_fail_closed_before_forwarding() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let (_dir, ledger) = configured_budget_ledger(1_000_000);
        let mut card = resident_component_card("paid", &server.uri());
        card.provider.cost = paid_component_card("paid").provider.cost;
        let app = build_app(AppState {
            cards: vec![card],
            budget_ledger: Some(std::sync::Arc::new(ledger)),
            ..AppState::default()
        });
        let response = app
            .oneshot(post_chat(r#"{"messages":[],"stream":true}"#, &[]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        server.verify().await;
    }

    #[tokio::test]
    async fn unknown_price_resident_proxy_is_rejected_at_pricing_before_egress() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let mut card = resident_component_card("unknown-price", &endpoint);
        card.provider.cost.input_per_m = f64::NAN;
        card.provider.cost.output_per_m = 0.0;
        let app = build_app(AppState {
            cards: vec![card],
            ..AppState::default()
        });

        let response = app
            .oneshot(post_chat(r#"{"messages":[]}"#, &[]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["error"]["type"], "no_eligible_candidate");
        assert!(
            error["error"]["remediation"]
                .as_str()
                .is_some_and(|text| text.contains("Pricing"))
        );
    }

    #[tokio::test]
    async fn free_proxy_obeys_spend_gate_for_buffered_streaming_and_cached_calls() {
        use idoris_tenancy::budget::SpendGate;
        for stream in [false, true] {
            let server = wiremock::MockServer::start().await;
            let upstream_response = if stream {
                wiremock::ResponseTemplate::new(200).set_body_raw(
                    "data: {\"id\":\"chatcmpl-test\",\"choices\":[]}\n\ndata: [DONE]\n\n",
                    "text/event-stream",
                )
            } else {
                wiremock::ResponseTemplate::new(200).set_body_json(json!({"ok": true}))
            };
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(upstream_response)
                .expect(1)
                .mount(&server)
                .await;
            let (_dir, ledger) = configured_budget_ledger(0);
            let ledger = std::sync::Arc::new(ledger);
            let app = build_app(AppState {
                cards: vec![resident_component_card("omlx", &server.uri())],
                budget_ledger: Some(ledger.clone()),
                ..AppState::default()
            });
            let body =
                json!({"model": "idoris/daily", "messages": [], "stream": stream}).to_string();
            // Positive control also primes the buffered idempotency cache.
            let response = app
                .clone()
                .oneshot(post_chat(&body, &[("X-iDoris-Request-Id", "same")]))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!response.headers().contains_key(HEADER_COST_MINOR));
            response.into_body().collect().await.unwrap();
            ledger
                .configure_tenant(budget::PERSONAL_TENANT_ID, 0, "UTC", SpendGate::All)
                .unwrap();
            let response = app
                .oneshot(post_chat(&body, &[("X-iDoris-Request-Id", "same")]))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let error: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(error["error"]["reason_code"], "budget_exceeded");
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn resident_http_service_candidate_forwards_via_proxy_byte_for_byte() {
        let server = wiremock::MockServer::start().await;
        let store = memory_record_store();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"marker": "proxied"})),
            )
            .mount(&server)
            .await;
        let state = AppState {
            cards: vec![resident_component_card("omlx", &server.uri())],
            record_store: Some(store.clone()),
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response_record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(
            response.headers().get(HEADER_SERVED_LOCALITY).unwrap(),
            "loopback"
        );
        assert!(response.headers().get(HEADER_CACHED).is_none());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        // Raw pass-through, never re-wrapped into openai_chat_completion's
        // {object: "chat.completion", choices: [...]} shape.
        assert_eq!(json["marker"], "proxied");
        assert!(json.get("object").is_none());
        let rows = audit_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].record_id, response_record_id);
        assert_eq!(rows[0].payload["reason"], json!("intent_match: routed"));
        let usage = usage_rows(&store);
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].payload["cost_minor"], json!(0));
        assert!(
            !usage[0].payload.contains_key("tokens_in")
                && !usage[0].payload.contains_key("tokens_out"),
            "proxy usage without structured token facts must omit token fields"
        );
    }

    #[tokio::test]
    async fn oversized_request_id_still_records_success_once() {
        let server = wiremock::MockServer::start().await;
        let store = memory_record_store();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .expect(1)
            .mount(&server)
            .await;
        let app = build_app(AppState {
            cards: vec![resident_component_card("omlx", &server.uri())],
            record_store: Some(store.clone()),
            ..AppState::default()
        });
        let long_request_id = "r".repeat(audit::MAX_FIELD_UTF16_UNITS + 1);
        let body =
            "{\"model\":\"idoris/daily\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}";
        let response = app
            .oneshot(post_chat(
                body,
                &[(HEADER_REQUEST_ID, long_request_id.as_str())],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response_record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let rows = audit_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].record_id, response_record_id);
        assert_eq!(rows[0].payload["request_id"], json!(response_record_id));
        server.verify().await;
    }

    #[tokio::test]
    async fn resident_http_service_proxy_does_not_follow_upstream_redirects() {
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let refused_address = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "model": "omlx",
                "stream": false,
                "messages": [{"role": "user", "content": "redirect guard payload"}]
            })))
            .respond_with(
                wiremock::ResponseTemplate::new(303)
                    .insert_header("Location", format!("http://{refused_address}/redirected")),
            )
            .expect(1)
            .mount(&server)
            .await;

        let state = AppState {
            cards: vec![resident_component_card("omlx", &server.uri())],
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","messages":[{"role":"user","content":"redirect guard payload"}]}"#,
                &[],
            ))
            .await
            .unwrap();

        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        server.verify().await;
    }

    #[tokio::test]
    async fn resident_http_service_second_call_with_same_request_id_is_cached() {
        let server = wiremock::MockServer::start().await;
        let store = memory_record_store();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({"n": 1})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let state = AppState {
            cards: vec![resident_component_card("omlx", &server.uri())],
            record_store: Some(store.clone()),
            ..AppState::default()
        };
        let app = build_app(state);
        let body = r#"{"model":"idoris/daily","messages":[{"role":"user","content":"hi"}]}"#;
        let headers: &[(&str, &str)] = &[("x-idoris-request-id", "lib-cache-1")];
        let first = app.clone().oneshot(post_chat(body, headers)).await.unwrap();
        let first_record_id = first
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let second = app.oneshot(post_chat(body, headers)).await.unwrap();
        let second_record_id = second
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(second.headers().get(HEADER_CACHED).unwrap(), "true");
        assert_eq!(
            second
                .headers()
                .get(HEADER_ORIGIN_RECORD_ID)
                .unwrap()
                .to_str()
                .unwrap(),
            first_record_id
        );
        assert_ne!(second_record_id, first_record_id);
        let rows = audit_rows(&store);
        assert_eq!(rows.len(), 2);
        let first_row = rows
            .iter()
            .find(|row| row.record_id == first_record_id)
            .unwrap();
        let second_row = rows
            .iter()
            .find(|row| row.record_id == second_record_id)
            .unwrap();
        assert_eq!(first_row.origin_record_id, None);
        assert_eq!(
            second_row.origin_record_id.as_deref(),
            Some(first_record_id.as_str())
        );
        let usage = usage_rows(&store);
        assert_eq!(
            usage.len(),
            1,
            "cache replay must not duplicate inference usage"
        );
        assert_eq!(usage[0].record_id, first_record_id);
        server.verify().await;
    }

    /// Conformance parity (`streaming.test.ts`'s negative control): a
    /// `stream: true` request whose upstream call returns a 5xx must not
    /// retry and must come back as a plain JSON error, not an SSE stream.
    #[tokio::test]
    async fn resident_http_service_streaming_5xx_is_buffered_json_not_sse() {
        let server = wiremock::MockServer::start().await;
        let store = memory_record_store();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(502)
                    .set_body_json(serde_json::json!({"error": "upstream-down"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let state = AppState {
            cards: vec![resident_component_card("omlx", &server.uri())],
            record_store: Some(store.clone()),
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let response_record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .unwrap(),
            "application/json"
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"], "upstream-down");
        let rows = audit_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].record_id, response_record_id);
        assert_eq!(rows[0].payload["status"], json!(502));
        server.verify().await;
    }

    #[tokio::test]
    async fn resident_http_service_stream_rejects_unterminated_eof() {
        for body in [
            "data: partial\n\n",
            "",
            "data: [DONE]",
            ": data: [DONE]\n\n",
            "data: [DONE]\ndata: extra\n\n",
            "data: {\"content\":\"[DONE]\"}\n\n",
        ] {
            let server = wiremock::MockServer::start().await;
            let store = memory_record_store();
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(
                    wiremock::ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"),
                )
                .mount(&server)
                .await;
            let app = build_app(AppState {
                cards: vec![resident_component_card("omlx", &server.uri())],
                record_store: Some(store.clone()),
                ..AppState::default()
            });
            let response = app.oneshot(post_chat(
                r#"{"model":"idoris/daily","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            )).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(audit_rows(&store).is_empty());
            let err = response
                .into_body()
                .collect()
                .await
                .expect_err("bare EOF must fail");
            assert!(err.to_string().contains("unterminated upstream SSE"));
            let rows = wait_audit_rows(&store, 1).await;
            assert_eq!(rows[0].payload["reason"], json!("degraded: stream_error"));
            assert!(usage_rows(&store).is_empty());
        }
    }

    #[tokio::test]
    async fn resident_http_service_streaming_2xx_passes_sse_bytes_through() {
        let server = wiremock::MockServer::start().await;
        let store = memory_record_store();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_raw(
                        "data: SENTINEL-STREAM-CONTENT\n\ndata: [DONE]\n\n",
                        "text/event-stream",
                    ),
            )
            .mount(&server)
            .await;
        let state = AppState {
            cards: vec![resident_component_card("omlx", &server.uri())],
            record_store: Some(store.clone()),
            ..AppState::default()
        };
        let app = build_app(state);
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(
            audit_rows(&store).is_empty(),
            "headers must not finalize SSE audit"
        );
        assert!(
            response
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("text/event-stream")
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("SENTINEL-STREAM-CONTENT"));
        assert!(text.contains("[DONE]"));
        let rows = wait_audit_rows(&store, 1).await;
        assert_eq!(rows[0].record_id, record_id);
        assert_eq!(rows[0].payload["reason"], json!("intent_match: routed"));
        assert!(rows[0].payload["latency_ms"].is_u64());
        assert!(
            !rows[0].payload.values().any(|value| {
                value
                    .as_str()
                    .is_some_and(|text| text.contains("SENTINEL-STREAM-CONTENT"))
            }),
            "stream content must never enter audit metadata"
        );
        let usage = wait_usage_rows(&store, 1).await;
        assert_eq!(usage[0].record_id, record_id);
        assert_eq!(usage[0].payload["cost_minor"], json!(0));
        assert!(!usage[0].payload.contains_key("tokens_in"));
        assert!(!usage[0].payload.contains_key("tokens_out"));
    }

    #[tokio::test]
    async fn dropping_stream_body_finalizes_cancelled_audit_once() {
        let server = wiremock::MockServer::start().await;
        let store = memory_record_store();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_raw("data: later\n\ndata: [DONE]\n\n", "text/event-stream"),
            )
            .mount(&server)
            .await;
        let app = build_app(AppState {
            cards: vec![resident_component_card("omlx", &server.uri())],
            record_store: Some(store.clone()),
            ..AppState::default()
        });
        let response = app
            .oneshot(post_chat(
                r#"{"model":"idoris/daily","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ))
            .await
            .unwrap();
        let record_id = response
            .headers()
            .get(HEADER_RECORD_ID)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(audit_rows(&store).is_empty());
        drop(response);
        let rows = wait_audit_rows(&store, 1).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].record_id, record_id);
        assert_eq!(
            rows[0].payload["reason"],
            json!("degraded: stream_cancelled")
        );
        assert!(usage_rows(&store).is_empty());
    }
}

#[cfg(test)]
mod budget_completion_reservation_tests;
mod proxy_budget;

#[cfg(test)]
mod paid_replay_admission_tests;

enum ProxyObserverError {
    EventLog,
    Budget(proxy_budget::ProxyBudgetError),
}
impl From<()> for ProxyObserverError {
    fn from(_: ()) -> Self {
        Self::EventLog
    }
}
impl From<proxy_budget::ProxyBudgetError> for ProxyObserverError {
    fn from(error: proxy_budget::ProxyBudgetError) -> Self {
        Self::Budget(error)
    }
}
fn proxy_budget_error_response(
    error: proxy_budget::ProxyBudgetError,
    selected: &Selected,
) -> Response {
    match error {
        proxy_budget::ProxyBudgetError::Ledger(error) => budget_error_response(
            &error,
            &dispatch::ChatOutcome {
                decision: selected.decision.clone(),
                served_locality: selected.served_locality,
                result: Err(DispatchFailure::Budget(error.clone())),
                actual_cost_minor: None,
            },
        ),
        proxy_budget::ProxyBudgetError::StateUnavailable => error_envelope(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "付费上游预算状态不可用",
        ),
    }
}
