//! [`RuntimeAdapter`] — the engine-agnostic boundary a single concrete
//! inference runtime implements. Formerly `ModelBackend` (see the R1
//! skeleton and `packages/adapters/src/backend.ts`); renamed and narrowed
//! for R2-A per `docs/research/Rust基础选型-2026-09-27.md` §4
//! ("原来的 `ModelBackend` trait 下沉为『运行时适配器』，上面加一层 Runtime
//! Supervisor"). `admission` is deliberately **not** part of this trait any
//! more — that decision now lives one layer up, in the pure
//! [`crate::eviction::plan_eviction`] function, so every load path
//! (manual, auto, API, CLI) funnels through the same decision point instead
//! of letting each adapter reimplement its own admission heuristic (LM
//! Studio #2051).
//!
//! The oMLX implementation lives in `idoris-upstream`; this crate supplies
//! [`crate::mock::MockAdapter`] for tests. oMLX 0.6.4 details (see PR #44/#45,
//! `packages/adapters/omlx/omlx-backend.ts`, `spike/u0/U0-LOG.md`):
//! - `GET /api/status`'s loaded-model list field is `loaded_models`, not
//!   `loaded` (0.4.3's assumed name) — a real `status()` impl must read the
//!   new field and only fall back to `loaded` for older engines.
//! - Pinning (`resident` keepalive) needs `PUT
//!   /admin/api/models/{id}/settings`, and as of 0.6.4 that endpoint demands
//!   a *separate admin session* — the plain inference API key gets a bare
//!   401. `idoris-upstream` logs in with the main API key, caches the admin
//!   cookie and reauthenticates once on 401, then verifies the pin via
//!   `/v1/models/status`. Sub keys cannot establish an admin session.
//! - Pressure prefers `/admin/api/activity`'s `active_models.memory_pressure`;
//!   disabled enforcement means `Ok`, unknown tiers mean `Unknown`. If admin
//!   access fails, the legacy `/api/status` pressure behavior is preserved.
//! - `mlx_lm.server` (and therefore oMLX) exposes **no `/health` endpoint**.
//!   [`RuntimeAdapter::probe_ready`] exists specifically so the Supervisor
//!   never has to know that — a real adapter's `probe_ready` must poll an
//!   endpoint that reports **per-model loaded state** (`GET
//!   /v1/models/status`, readable with just the inference key — see
//!   `spike/u0/U0-LOG.md`), not the bare `GET /v1/models` catalog: that
//!   endpoint lists every *routable* model whether or not it is loaded (see
//!   [`RuntimeAdapter::list`]'s doc comment), so treating "id present in
//!   `/v1/models`" as readiness would report every known model `Ready`
//!   immediately, before the engine has actually finished loading it.

use async_trait::async_trait;
use idoris_contracts::LoadPolicy;
use tokio_util::sync::CancellationToken;

use crate::error::BackendError;
use crate::types::{BackendStatus, ChatRequest, ChatResponse, ChatStream, ModelInfo};

/// How far past its declared [`RuntimeAdapter::load_timeout`] a load may run, at most: the confirmation of
/// an accepted load (for oMLX the pin and the state verification) is given at least this long, or
/// the adapter's own per-call timeout when that is shorter, even if the engine accepted the load only at
/// the very end of the budget (local review of #634, L-5). Without a floor, a load accepted with 100 ms of
/// budget left could not be confirmed in time and would be reported as unknown — fence retained — although
/// the model is in fact loaded. The Supervisor's outer backstop adds this on top of the declared budget, so
/// the adapter's own answer still comes first.
pub const LOAD_CONFIRMATION_FLOOR: std::time::Duration = std::time::Duration::from_secs(5);

#[async_trait]
pub trait RuntimeAdapter: Send + Sync {
    /// Stable, engine-bound location for the durable load fence. Implementors
    /// must return the same path across process restarts for the same engine.
    fn load_fence_path(&self) -> Result<std::path::PathBuf, BackendError>;

    /// The engine **generation** the credentials this adapter would use *right now* belong to (IDORIS-CORE
    /// S6; see [`crate::generation`]). `None` — the default — means this adapter has no notion of
    /// generations (its credentials do not follow an engine that can be replaced), and nothing is bound.
    ///
    /// The Supervisor reads this once per admitted operation, in its single-writer loop, and runs the
    /// whole operation inside [`crate::generation::pinned_generation`]'s scope. An implementation that
    /// returns `Some` promises to refuse — **before sending anything** — any request made while
    /// `pinned_generation()` is `Some(g)` and `g` is no longer the generation it would return now: work
    /// admitted for an engine process that has since been replaced must never carry the new process's
    /// credentials (nor its request body).
    fn engine_generation(&self) -> Option<u64> {
        None
    }

    /// How long one [`Self::load`] call may legitimately take, when that is longer than an ordinary
    /// management call (IDORIS-CORE S8, interface spec §2.11.2: a cold load of a large model takes far
    /// longer than a `status` or `unload`). `None` — the default — means "no separate budget": the
    /// Supervisor bounds `load` by [`crate::SupervisorConfig::adapter_call_timeout`], exactly as it
    /// bounds every other management call.
    ///
    /// An implementation that returns `Some` promises that its **whole** `load` call — including any
    /// verification it does after the engine accepted the load (PR-Daemon's #634 review, W-3) — returns
    /// within this deadline plus at most [`LOAD_CONFIRMATION_FLOOR`] (the time the confirmation is
    /// given even when the engine accepted the load at the very end of the budget), so its own
    /// timeout error (an unknown outcome, [`BackendError::LoadUnconfirmed`]), not the Supervisor's, is the
    /// one reported. The Supervisor adds the floor and a fixed margin on top, never going below its generic
    /// `adapter_call_timeout`, as a backstop against an implementation that hangs anyway; that backstop can
    /// only be a backstop if the promise holds.
    /// The value applies to the `load` call alone: `unload`, `status`, `probe_ready` and `list` keep
    /// their own, shorter deadlines. A load that exceeds it is still an unknown outcome (the engine may
    /// keep loading), handled exactly as before: the slot stays charged and the durable fence stays.
    fn load_timeout(&self) -> Option<std::time::Duration> {
        None
    }

    /// Every model this engine instance *could* route to, whether or not it
    /// is currently loaded (mirrors `/v1/models`'s "list routable models"
    /// semantics per `docs/research/Rust基础选型-2026-09-27.md` §4).
    async fn list(&self) -> Result<Vec<ModelInfo>, BackendError>;

    /// Start loading `id`. Must return once the *load request* has been
    /// accepted/rejected by the engine — it does **not** have to wait for
    /// the model to become servable; that is what [`Self::probe_ready`] is
    /// for. A `policy` of `None` means "use the engine's default"; the
    /// Supervisor always passes `Some` in practice.
    ///
    /// **Error contract.** A plain `Err` means "nothing was allocated" (or
    /// it was already released), except for the two post-load variants
    /// described below. For an ordinary rejection, the Supervisor settles
    /// the slot on `Stopped` and frees its budget. A timeout of this future does not
    /// prove the engine-side operation stopped; the Supervisor retains the
    /// slot as `Error` because no completion evidence exists. An
    /// implementation whose load can fail *after* the engine may already
    /// hold the model must distinguish whether the engine-side load is
    /// complete. Return [`BackendError::LoadPostconditionFailed`] when the
    /// engine confirmed completion but a deterministic follow-up such as
    /// pinning failed; the Supervisor attempts release and can clear the
    /// durable load fence. Return [`BackendError::LoadUnconfirmed`] when
    /// completion is unknown (for example, the response was lost), because
    /// the Supervisor must retain its budget and fence against delayed
    /// allocation.
    ///
    /// **Concurrency contract** (owned by the Supervisor, not this trait):
    /// the Supervisor never issues two `load`/`unload` calls for the *same*
    /// `id` concurrently, and never overlaps a `load`/`unload` for `id`
    /// with another `load`/`unload` for `id` — the global load/evict mutex
    /// serializes all of that (see the crate-level Supervisor docs). An
    /// implementation may therefore assume calls for a given `id` arrive
    /// strictly one at a time and never needs to defend against concurrent
    /// duplicate calls for the same `id`.
    ///
    /// **Idempotency is policy-scoped, not blanket, and "equivalent" means
    /// exactly equal.** Two concurrent requests to load the *same
    /// not-yet-loaded* `id` are singleflight-merged into one `load` call —
    /// and both callers get that call's outcome — **only if their
    /// [`LoadPolicy`]s are `==`**. Merging on some coarser notion of
    /// "close enough" (e.g. "same pinned-ness, ignore `idle_ttl_s`/
    /// `admission`") is explicitly wrong: this engine-agnostic layer has no
    /// way to know which policy fields a given engine actually treats as
    /// consequential, so any two policies that differ *at all* must be
    /// treated as genuinely different. Concurrent requests for the same
    /// `id` whose policies are not `==` are **not** merged — but there is
    /// no wait queue yet (a deliberately deferred simplification, see the
    /// crate-level Supervisor docs), so the second caller does not get
    /// serialized behind the first: it fails fast with
    /// [`BackendError::Busy`], the same as a request for a wholly
    /// *different* id would while the mutex is held. The caller is
    /// responsible for retrying with their own exact policy once the
    /// first `load` completes; a policy is never silently dropped or
    /// merged into someone else's, but it is also never queued for the
    /// Supervisor to apply automatically.
    ///
    /// The same exact-equality rule defines the no-op case: a repeat
    /// `load(id, policy)` call for an `id` that is already loaded is a
    /// no-op **only when `policy` is `==`** to what is already in effect.
    /// It is **not** a no-op when the policy differs at all — e.g. an `id`
    /// currently loaded `on_demand`/unpinned, re-requested as
    /// `resident`/pinned, must
    /// actually update the engine's pin state (mirroring
    /// `packages/adapters/omlx/omlx-backend.ts`'s own `load()`, which
    /// always hits the load endpoint and then conditionally (un)pins).
    /// Silently treating every repeat call as a no-op would leave a model
    /// the caller explicitly asked to pin still evictable.
    async fn load(&self, id: &str, policy: Option<&LoadPolicy>) -> Result<(), BackendError>;

    /// See [`Self::load`]'s concurrency contract — the same non-overlap
    /// guarantee applies here.
    async fn unload(&self, id: &str) -> Result<(), BackendError>;

    /// Current engine-observed status: which models are loaded and the
    /// engine's own memory/pressure signal. The Supervisor also polls this
    /// after an eviction's `unload` to confirm memory was actually
    /// released (see the crate-level Supervisor docs) before trusting its
    /// own estimate.
    async fn status(&self) -> Result<BackendStatus, BackendError>;

    /// Health probe used while a model is transitioning
    /// `Loading -> Ready`. Polled on an interval by the Supervisor;
    /// `Ok(false)` means "not ready yet, keep polling", `Ok(true)` means
    /// ready.
    ///
    /// `Err` means **terminal, not retryable** — the Supervisor aborts the
    /// load immediately rather than treating it as one more "not ready
    /// yet". Because of that, an implementation — not the (engine-agnostic)
    /// Supervisor — owns the judgment call of what counts as terminal: a
    /// transient network blip (timeout, connection reset, a 5xx from the
    /// engine's own HTTP surface) must be absorbed internally and reported
    /// as `Ok(false)`, reserving `Err` for conditions polling again cannot
    /// fix (the id doesn't exist, the engine reports the load itself
    /// failed, auth rejected, ...). Getting this wrong in the transient
    /// direction — surfacing a network blip as `Err` — fails a load that
    /// was actually still in progress.
    ///
    /// This call is not guaranteed a bounded amount of time by the
    /// Supervisor's own retry budget alone: `probe_max_attempts` bounds how
    /// many *calls* are made, not how long any single call may take. An
    /// implementation must therefore apply its own timeout to whatever I/O
    /// it does (e.g. a bounded HTTP client timeout) — a call that never
    /// returns stalls the load, and eventually the whole Supervisor
    /// instance, since load/eviction is single-flighted through one active
    /// operation at a time (see the crate-level Supervisor docs).
    ///
    /// A real adapter's implementation is engine-specific — see the module
    /// doc comment for why oMLX in particular cannot use a dedicated
    /// health endpoint.
    async fn probe_ready(&self, id: &str) -> Result<bool, BackendError>;

    /// `cancel` fires when the caller wants to abort — the request has
    /// already ended when this returns `Err(BackendError::Cancelled)`.
    /// A spawn-type adapter implementation should additionally treat
    /// `cancel` firing as a signal to kill its whole process group, not just
    /// stop reading its output (mirrors the TS `signal` doc comment).
    ///
    /// The Supervisor only routes `chat` to a model it believes is `Ready`,
    /// but an implementation must not simply trust that: it should still
    /// report an unknown/not-actually-loaded model as an error rather than
    /// serving the request anyway, exactly as a real engine would reject a
    /// request for a model it hasn't loaded. A test double that served
    /// `chat` unconditionally would mask a Supervisor bug that forwards
    /// requests to a `Loading`/`Stopped` model.
    async fn chat(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ChatResponse, BackendError>;

    /// The streaming form of [`Self::chat`] (wire contract 1.4.0, on_demand `stream=true`). `req`
    /// carries `native` with `stream: true` in its parameters; the adapter forwards it unchanged.
    ///
    /// Returns once the upstream **response headers** have arrived: a non-2xx answer, a transport
    /// failure or `cancel` firing before that is an `Err`, and nothing was streamed. After `Ok`, the
    /// returned body yields the upstream SSE bytes unchanged; it must stop reading and drop the
    /// upstream connection when `cancel` fires or the stream is dropped. The same "refuse a model
    /// that is not actually loaded" rule as [`Self::chat`] applies.
    ///
    /// The default answers [`BackendError::InvalidRequest`]: this backend cannot stream.
    async fn open_chat_stream(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ChatStream, BackendError> {
        let _ = (req, cancel);
        Err(BackendError::invalid_request(
            "streaming is not supported by this backend; retry with stream=false",
        ))
    }
}
