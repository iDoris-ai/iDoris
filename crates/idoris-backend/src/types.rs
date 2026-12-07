//! Wire/value types 1:1 with `packages/adapters/src/backend.ts`.

use serde::{Deserialize, Serialize};

use crate::error::BackendError;

/// A model entry a backend can serve (capacity is part of the interface,
/// 06 §10.8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub memory_gb: f64,
}

/// Pressure tier, shaped like oMLX's `ok/soft/hard/ceiling`
/// (06 §10.3) plus `unknown` (added post-FU-16/FU-18 retest against oMLX
/// 0.6.4 — see PR #44).
///
/// `Unknown` means the backend didn't report a pressure state (field
/// missing, or the backend doesn't support it) — **not** the same as `Ok`.
/// A backend that doesn't know its own pressure can't be treated as
/// "pressure is fine". Any consumer (admission/eviction decisions) must
/// treat `Unknown` conservatively, i.e. as at least `Soft`. [`Pressure::at_least_soft`]
/// makes that rule enforceable in code instead of only living in a doc
/// comment (which is as far as the TS side has gotten as of PR #44/FU-18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pressure {
    Ok,
    Soft,
    Hard,
    Ceiling,
    Unknown,
}

impl Pressure {
    /// `true` for every tier a conservative consumer must treat as "at least
    /// some pressure", i.e. everything except `Ok`. Named for the FU-18 rule
    /// ("`unknown` must be treated as at least `soft`") but also covers the
    /// already-unambiguous `Soft`/`Hard`/`Ceiling` tiers.
    pub fn at_least_soft(self) -> bool {
        !matches!(self, Pressure::Ok)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackendStatus {
    pub pressure: Pressure,
    pub used_gb: f64,
    pub model_memory_max_gb: f64,
    pub loaded: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

/// No `signal`/`AbortSignal` field here, unlike the TS `ChatRequest` —
/// cancellation is a first-class parameter on [`crate::RuntimeAdapter::chat`]
/// via `tokio_util::sync::CancellationToken` instead of living on the
/// request value. A `CancellationToken` isn't `Serialize`/meaningful as
/// wire data, and Rust's ownership makes "the caller dropped its handle" a
/// viable cancellation signal too — spawn-type backends can additionally key
/// off the token being cancelled to kill a whole process group, mirroring
/// the TS comment on `signal`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeCompletionRequest>,
    pub model: String,
    pub messages: Vec<ChatMessage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatResponse {
    /// Full validated completion, including tool calls and backend usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<serde_json::Value>,
    pub model: String,
    pub content: String,
}

/// Lossless payload for native lifecycle adapters. The router validates supported
/// parameters before admission; adapters must forward these values unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeCompletionRequest {
    pub messages: Vec<serde_json::Value>,
    pub parameters: serde_json::Map<String, serde_json::Value>,
}

/// One chunk of a streamed completion: the upstream SSE bytes, forwarded unchanged.
pub type ChatStreamChunk = Result<bytes::Bytes, BackendError>;

/// A streamed completion whose upstream answered 2xx (wire contract 1.4.0, on_demand `stream=true`).
///
/// The headers have arrived; `body` yields the upstream SSE bytes **unchanged**, in order. It ends
/// with `None` after the upstream EOF, or after one `Err` (read failure, idle timeout, cancellation).
/// Dropping the stream cancels the upstream request. While a `ChatStream` returned by
/// [`crate::SupervisorHandle::open_chat_stream`] is alive the model counts as in flight (excluded
/// from eviction and deferred unload); the in-flight count is released only after the stream ends
/// or is dropped.
pub struct ChatStream {
    /// The upstream `Content-Type`, when it sent one.
    pub content_type: Option<String>,
    pub body: std::pin::Pin<Box<dyn futures_core::Stream<Item = ChatStreamChunk> + Send>>,
}

impl std::fmt::Debug for ChatStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatStream")
            .field("content_type", &self.content_type)
            .finish_non_exhaustive()
    }
}

impl ChatStream {
    /// The receiving half of a chunk channel, as a [`ChatStream`] body.
    pub(crate) fn from_receiver(
        content_type: Option<String>,
        rx: tokio::sync::mpsc::Receiver<ChatStreamChunk>,
    ) -> Self {
        Self {
            content_type,
            body: Box::pin(ChunkReceiver { rx }),
        }
    }
}

/// [`ChatStream`] body backed by a tokio channel. Dropping it closes the channel.
struct ChunkReceiver {
    rx: tokio::sync::mpsc::Receiver<ChatStreamChunk>,
}

impl futures_core::Stream for ChunkReceiver {
    type Item = ChatStreamChunk;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.get_mut().rx.poll_recv(cx)
    }
}
