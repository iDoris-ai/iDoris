//! A test-only [`RuntimeAdapter`] implementation with an in-memory catalog,
//! load/unload bookkeeping, and **injectable latency/OOM/failure
//! scripting**, so the [`crate::supervisor`] event loop can be tested
//! against realistic adapter misbehavior without a real inference engine.
//! Configure with the `set_*` methods before sharing the adapter
//! (typically via `Arc`) — the scripts and counters are interior-mutable
//! so they keep working once shared.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use idoris_contracts::LoadPolicy;
use tokio_util::sync::CancellationToken;

use crate::RuntimeAdapter;
use crate::error::BackendError;
use crate::types::{BackendStatus, ChatRequest, ChatResponse, ChatStream, ModelInfo, Pressure};

/// One step of a scripted [`RuntimeAdapter::open_chat_stream`] body.
#[derive(Debug, Clone)]
pub enum MockStreamStep {
    /// Pause before the next step. The stream stays open, so the model stays in flight.
    Wait(Duration),
    /// One upstream chunk, forwarded unchanged.
    Chunk(Vec<u8>),
}

/// One scripted result for a `load()` call. Consumed in order from the
/// per-model queue set by [`MockAdapter::set_load_script`]; once the queue
/// is empty every further call defaults to `Ok`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadOutcome {
    Ok,
    /// Simulates the engine reporting an out-of-memory condition —
    /// [`BackendError::oom`], which the Supervisor's load flow is allowed
    /// to retry exactly once.
    Oom,
    /// A generic, non-retryable failure.
    Fail,
}

/// One scripted result for an `unload()` call, consumed the same way as
/// [`LoadOutcome`] (in order, defaulting to `Ok` once the queue is empty).
/// A separate type from `LoadOutcome` rather than reusing it: `unload` has
/// no OOM-retry concept, so an `Oom` variant here would be meaningless and
/// invite a caller to write a test that can't actually happen in practice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnloadOutcome {
    Ok,
    /// A generic, non-retryable failure — e.g. simulating the engine
    /// itself erroring out while tearing a model down, which
    /// `run_load_flow`'s eviction step must surface as
    /// `BackendError::eviction_failed`, not silently swallow.
    Fail,
}

#[derive(Default)]
struct ModelScript {
    load_delay: Duration,
    load_outcomes: VecDeque<LoadOutcome>,
    unload_delay: Duration,
    unload_outcomes: VecDeque<UnloadOutcome>,
    chat_delay: Duration,
    stream_header_delay: Duration,
    stream_steps: Option<Vec<MockStreamStep>>,
}

struct MockState {
    catalog: Vec<ModelInfo>,
    loaded: Vec<String>,
    /// The `LoadPolicy` most recently applied to each *currently loaded*
    /// model — tracked (and always overwritten on `load`, cleared on
    /// `unload`) so this test double actually honors the policy-scoped
    /// idempotency contract `adapter.rs`'s `load()` documents, instead of
    /// silently treating every repeat `load` as a no-op regardless of
    /// whether the requested policy changed.
    policies: HashMap<String, LoadPolicy>,
    scripts: HashMap<String, ModelScript>,
    load_calls: HashMap<String, u32>,
    unload_calls: HashMap<String, u32>,
    /// Ordered `"{op}:{id}:{phase}"` records (e.g. `"load:a:start"`,
    /// `"load:a:end"`) — lets concurrency tests assert two operations'
    /// effects never interleave, without depending on wall-clock timing.
    event_log: Vec<String>,
    pressure: Pressure,
    model_memory_max_gb: f64,
}

/// Configurable in-memory [`RuntimeAdapter`]. `catalog` fixes what
/// [`RuntimeAdapter::list`]/`load` will recognize;
/// [`MockAdapter::set_pressure`] lets a test drive [`RuntimeAdapter::status`]'s
/// `pressure` field without needing a real memory-pressure signal.
pub struct MockAdapter {
    state: Mutex<MockState>,
    load_fence_path: PathBuf,
}

static TEMP_PATH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Allocates a unique temporary path for a test adapter's durable load fence.
pub fn temporary_load_fence_path() -> PathBuf {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir();
    loop {
        let sequence = TEMP_PATH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!(
            "idoris-load-fence-{}-{time}-{sequence}",
            std::process::id()
        ));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir.join("load-fence"),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return dir.join("load-fence"),
        }
    }
}

impl MockAdapter {
    pub fn new(catalog: Vec<ModelInfo>) -> Self {
        Self {
            state: Mutex::new(MockState {
                catalog,
                loaded: Vec::new(),
                policies: HashMap::new(),
                scripts: HashMap::new(),
                load_calls: HashMap::new(),
                unload_calls: HashMap::new(),
                event_log: Vec::new(),
                pressure: Pressure::Ok,
                model_memory_max_gb: 24.0,
            }),
            load_fence_path: temporary_load_fence_path(),
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, MockState>, BackendError> {
        self.state
            .lock()
            .map_err(|_| BackendError::lock_poisoned("MockAdapter's lock was poisoned by a panic"))
    }

    fn script_mut<'a>(state: &'a mut MockState, id: &str) -> &'a mut ModelScript {
        state.scripts.entry(id.to_string()).or_default()
    }

    pub fn set_pressure(&self, pressure: Pressure) -> Result<(), BackendError> {
        self.lock()?.pressure = pressure;
        Ok(())
    }

    /// These `set_*`/`*_count`/`event_log` helpers are test-only
    /// configuration/inspection points, not part of [`RuntimeAdapter`]. A
    /// poisoned lock here only happens after some other assertion already
    /// panicked mid-test, so they degrade to a no-op/default rather than
    /// unwrapping — never introducing a *second*, confusing panic.
    pub fn set_load_delay(&self, id: &str, delay: Duration) {
        if let Ok(mut state) = self.state.lock() {
            Self::script_mut(&mut state, id).load_delay = delay;
        }
    }

    pub fn set_load_script(&self, id: &str, outcomes: Vec<LoadOutcome>) {
        if let Ok(mut state) = self.state.lock() {
            Self::script_mut(&mut state, id).load_outcomes = outcomes.into();
        }
    }

    pub fn set_unload_delay(&self, id: &str, delay: Duration) {
        if let Ok(mut state) = self.state.lock() {
            Self::script_mut(&mut state, id).unload_delay = delay;
        }
    }

    pub fn set_unload_script(&self, id: &str, outcomes: Vec<UnloadOutcome>) {
        if let Ok(mut state) = self.state.lock() {
            Self::script_mut(&mut state, id).unload_outcomes = outcomes.into();
        }
    }

    pub fn set_chat_delay(&self, id: &str, delay: Duration) {
        if let Ok(mut state) = self.state.lock() {
            Self::script_mut(&mut state, id).chat_delay = delay;
        }
    }

    /// How long [`RuntimeAdapter::open_chat_stream`] waits before returning headers.
    pub fn set_stream_header_delay(&self, id: &str, delay: Duration) {
        if let Ok(mut state) = self.state.lock() {
            Self::script_mut(&mut state, id).stream_header_delay = delay;
        }
    }

    /// Body produced after the headers. `None` (the default) is a single `mock stream` chunk.
    pub fn set_stream_script(&self, id: &str, steps: Vec<MockStreamStep>) {
        if let Ok(mut state) = self.state.lock() {
            Self::script_mut(&mut state, id).stream_steps = Some(steps);
        }
    }

    /// Simulates the engine **process** being replaced by a fresh one (restarted by whoever owns its
    /// lifecycle, IDORIS-CORE S6): nothing is loaded any more and every applied policy is forgotten,
    /// while the scripts and call counters stay. A [`crate::Supervisor`] built before still believes
    /// what it saw until [`crate::SupervisorHandle::engine_replaced`] tells it otherwise.
    pub fn replace_engine(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.loaded.clear();
            state.policies.clear();
            state.event_log.push("engine:replaced".to_string());
        }
    }

    /// Puts `id` into the engine behind the Supervisor's back — a model the (replaced) process came up
    /// with. Unknown ids are ignored.
    pub fn preload(&self, id: &str) {
        if let Ok(mut state) = self.state.lock()
            && state.catalog.iter().any(|model| model.id == id)
            && !state.loaded.iter().any(|loaded| loaded == id)
        {
            state.loaded.push(id.to_string());
            state.event_log.push(format!("preload:{id}"));
        }
    }

    pub fn load_call_count(&self, id: &str) -> u32 {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.load_calls.get(id).copied())
            .unwrap_or(0)
    }

    pub fn unload_call_count(&self, id: &str) -> u32 {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.unload_calls.get(id).copied())
            .unwrap_or(0)
    }

    pub fn event_log(&self) -> Vec<String> {
        self.state
            .lock()
            .map(|state| state.event_log.clone())
            .unwrap_or_default()
    }

    /// The policy most recently applied to `id` via `load`, or `None` if it
    /// isn't currently loaded (or was loaded with `policy: None`). Lets a
    /// test assert that a repeat `load` with a different policy actually
    /// took effect, rather than being silently swallowed as a no-op.
    ///
    /// Returns `Result`, not a bare `Option` collapsing a poisoned lock into
    /// "no policy recorded" — this crate's "不静默" invariant applies to
    /// test-inspection helpers too: a poisoned lock is a real failure a
    /// test should see, not be misled by into thinking a policy was never
    /// applied.
    pub fn effective_policy(&self, id: &str) -> Result<Option<LoadPolicy>, BackendError> {
        Ok(self.lock()?.policies.get(id).copied())
    }
}

#[async_trait]
impl RuntimeAdapter for MockAdapter {
    fn load_fence_path(&self) -> Result<PathBuf, BackendError> {
        Ok(self.load_fence_path.clone())
    }

    async fn list(&self) -> Result<Vec<ModelInfo>, BackendError> {
        Ok(self.lock()?.catalog.clone())
    }

    async fn load(&self, id: &str, policy: Option<&LoadPolicy>) -> Result<(), BackendError> {
        let (delay, outcome) = {
            let mut state = self.lock()?;
            if !state.catalog.iter().any(|m| m.id == id) {
                return Err(BackendError::model_not_found(id));
            }
            *state.load_calls.entry(id.to_string()).or_insert(0) += 1;
            state.event_log.push(format!("load:{id}:start"));
            let script = Self::script_mut(&mut state, id);
            let delay = script.load_delay;
            let outcome = script.load_outcomes.pop_front().unwrap_or(LoadOutcome::Ok);
            (delay, outcome)
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }

        let mut state = self.lock()?;
        match outcome {
            LoadOutcome::Oom => {
                state.event_log.push(format!("load:{id}:oom"));
                return Err(BackendError::oom(id));
            }
            LoadOutcome::Fail => {
                state.event_log.push(format!("load:{id}:fail"));
                return Err(BackendError::Upstream {
                    message: format!("mock adapter scripted failure loading {id}"),
                });
            }
            LoadOutcome::Ok => {}
        }
        if !state.loaded.iter().any(|loaded| loaded == id) {
            state.loaded.push(id.to_string());
        }
        // Always overwrite, never conditionally skip on "already loaded" —
        // per `adapter.rs`'s contract a repeat `load` with a *different*
        // policy (e.g. upgrading to `resident`/pinned) must take effect,
        // not be treated as a blanket no-op.
        match policy {
            Some(policy) => {
                state.policies.insert(id.to_string(), *policy);
            }
            None => {
                state.policies.remove(id);
            }
        }
        state.event_log.push(format!("load:{id}:end"));
        Ok(())
    }

    async fn unload(&self, id: &str) -> Result<(), BackendError> {
        let (delay, outcome) = {
            let mut state = self.lock()?;
            *state.unload_calls.entry(id.to_string()).or_insert(0) += 1;
            state.event_log.push(format!("unload:{id}:start"));
            let script = Self::script_mut(&mut state, id);
            let delay = script.unload_delay;
            let outcome = script
                .unload_outcomes
                .pop_front()
                .unwrap_or(UnloadOutcome::Ok);
            (delay, outcome)
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }

        let mut state = self.lock()?;
        if outcome == UnloadOutcome::Fail {
            // A failed unload leaves the model as-loaded — a real engine
            // that errors out mid-teardown hasn't necessarily actually
            // freed it, so silently clearing `loaded`/`policies` here
            // would make the Supervisor's ledger disagree with reality.
            state.event_log.push(format!("unload:{id}:fail"));
            return Err(BackendError::Upstream {
                message: format!("mock adapter scripted failure unloading {id}"),
            });
        }
        state.loaded.retain(|loaded| loaded != id);
        state.policies.remove(id);
        state.event_log.push(format!("unload:{id}:end"));
        Ok(())
    }

    async fn status(&self) -> Result<BackendStatus, BackendError> {
        let state = self.lock()?;
        // Computed from the loaded set's own `memory_gb`, not hardcoded —
        // the Supervisor's eviction-confirmation polling and any future
        // memory-accounting test needs this to actually track reality, not
        // silently report zero regardless of what's loaded.
        let used_gb = state
            .loaded
            .iter()
            .filter_map(|id| state.catalog.iter().find(|m| &m.id == id))
            .map(|m| m.memory_gb)
            .sum();
        Ok(BackendStatus {
            pressure: state.pressure,
            used_gb,
            model_memory_max_gb: state.model_memory_max_gb,
            loaded: state.loaded.clone(),
        })
    }

    async fn probe_ready(&self, id: &str) -> Result<bool, BackendError> {
        let state = self.lock()?;
        if !state.catalog.iter().any(|m| m.id == id) {
            // An unknown id must fail loudly, not `Ok(false)` — the
            // Supervisor treats `Ok(false)` as "keep polling", which for a
            // model that will never exist would eventually surface as a
            // misleading `ProbeTimedOut` instead of the real problem.
            return Err(BackendError::model_not_found(id));
        }
        Ok(state.loaded.iter().any(|loaded| loaded == id))
    }

    async fn chat(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ChatResponse, BackendError> {
        if cancel.is_cancelled() {
            return Err(BackendError::cancelled());
        }
        let delay = {
            let mut state = self.lock()?;
            if !state.catalog.iter().any(|m| m.id == req.model) {
                return Err(BackendError::model_not_found(&req.model));
            }
            // Mirrors what a real engine would do: it only knows about
            // whatever it has actually loaded, independent of the
            // Supervisor's own ledger. A test double that served `chat` for
            // any catalog id regardless of `loaded` would mask a Supervisor
            // bug that forwards requests to a `Loading`/`Stopped` model.
            if !state.loaded.iter().any(|loaded| loaded == &req.model) {
                return Err(BackendError::model_unavailable(&req.model));
            }
            Self::script_mut(&mut state, &req.model).chat_delay
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let last_user_message = req
            .messages
            .last()
            .map(|m| m.content.as_str())
            .unwrap_or("");
        Ok(ChatResponse {
            native: None,
            model: req.model,
            content: format!("mock reply to: {last_user_message}"),
        })
    }

    async fn open_chat_stream(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ChatStream, BackendError> {
        if cancel.is_cancelled() {
            return Err(BackendError::cancelled());
        }
        let (header_delay, steps) = {
            let mut state = self.lock()?;
            if !state.catalog.iter().any(|model| model.id == req.model) {
                return Err(BackendError::model_not_found(&req.model));
            }
            if !state.loaded.iter().any(|loaded| loaded == &req.model) {
                return Err(BackendError::model_unavailable(&req.model));
            }
            let script = Self::script_mut(&mut state, &req.model);
            let header_delay = script.stream_header_delay;
            let steps = script
                .stream_steps
                .clone()
                .unwrap_or_else(|| vec![MockStreamStep::Chunk(b"mock stream".to_vec())]);
            (header_delay, steps)
        };
        if !header_delay.is_zero() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(BackendError::cancelled()),
                _ = tokio::time::sleep(header_delay) => {}
            }
        }
        if cancel.is_cancelled() {
            return Err(BackendError::cancelled());
        }
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let produce_cancel = cancel.clone();
        tokio::spawn(async move {
            for step in steps {
                match step {
                    MockStreamStep::Wait(delay) => {
                        tokio::select! {
                            biased;
                            _ = produce_cancel.cancelled() => break,
                            () = tx.closed() => break,
                            _ = tokio::time::sleep(delay) => {}
                        }
                    }
                    MockStreamStep::Chunk(bytes) => {
                        let delivered = tokio::select! {
                            biased;
                            _ = produce_cancel.cancelled() => false,
                            () = tx.closed() => false,
                            send_result = tx.send(Ok(bytes::Bytes::from(bytes))) => send_result.is_ok(),
                        };
                        if !delivered {
                            break;
                        }
                    }
                }
            }
        });
        Ok(ChatStream::from_receiver(
            Some("text/event-stream".to_string()),
            rx,
        ))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use tokio_util::sync::CancellationToken;

    use super::*;

    fn request(model: &str) -> ChatRequest {
        ChatRequest {
            native: None,
            model: model.to_string(),
            messages: vec![],
        }
    }

    #[tokio::test]
    async fn open_chat_stream_rejects_a_model_the_engine_has_not_loaded() {
        let adapter = MockAdapter::new(vec![ModelInfo {
            id: "a".to_string(),
            memory_gb: 1.0,
        }]);
        let unknown = adapter
            .open_chat_stream(request("missing"), CancellationToken::new())
            .await
            .expect_err("unknown id");
        assert_eq!(unknown.reason_code(), "model_not_found");
        let unloaded = adapter
            .open_chat_stream(request("a"), CancellationToken::new())
            .await
            .expect_err("catalog id that is not loaded");
        assert_eq!(unloaded.reason_code(), "model_unavailable");
    }

    #[tokio::test]
    async fn open_chat_stream_yields_the_scripted_chunks() {
        let adapter = MockAdapter::new(vec![ModelInfo {
            id: "a".to_string(),
            memory_gb: 1.0,
        }]);
        adapter.load("a", None).await.expect("load");
        adapter.set_stream_script(
            "a",
            vec![
                MockStreamStep::Chunk(b"one".to_vec()),
                MockStreamStep::Chunk(b"two".to_vec()),
            ],
        );
        let mut stream = adapter
            .open_chat_stream(request("a"), CancellationToken::new())
            .await
            .expect("stream");
        assert_eq!(stream.content_type.as_deref(), Some("text/event-stream"));
        let first = std::future::poll_fn(|cx| stream.body.as_mut().poll_next(cx))
            .await
            .expect("chunk")
            .expect("ok");
        assert_eq!(first.as_ref(), b"one");
        let second = std::future::poll_fn(|cx| stream.body.as_mut().poll_next(cx))
            .await
            .expect("chunk")
            .expect("ok");
        assert_eq!(second.as_ref(), b"two");
        assert!(
            std::future::poll_fn(|cx| stream.body.as_mut().poll_next(cx))
                .await
                .is_none()
        );
    }
}
