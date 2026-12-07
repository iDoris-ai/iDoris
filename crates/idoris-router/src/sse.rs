//! Guard the OpenAI-compatible direct SSE path against a clean HTTP EOF
//! without a complete `data: [DONE]` event. Bytes remain unchanged.
//!
//! [`terminate_with_abort_frame`] is the on_demand/Supervisor (wire 1.4.0)
//! variant of the same terminal detection: instead of surfacing an error to
//! the HTTP layer, it appends one fixed `upstream_stream_aborted` SSE frame
//! (never echoing upstream content) and ends the stream normally.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::Bytes;
use futures_util::{Stream, StreamExt, stream};

pub(crate) fn ensure_terminated<E>(
    inner: impl Stream<Item = Result<Bytes, E>> + Send + 'static,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send
where
    E: std::error::Error + Send + Sync + 'static,
{
    ensure_terminal(inner, TerminalField::DataDone)
}

pub(crate) fn ensure_event_terminated<E>(
    inner: impl Stream<Item = Result<Bytes, E>> + Send + 'static,
    event: &'static [u8],
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send
where
    E: std::error::Error + Send + Sync + 'static,
{
    ensure_terminal(inner, TerminalField::Event(event))
}

fn ensure_terminal<E>(
    inner: impl Stream<Item = Result<Bytes, E>> + Send + 'static,
    terminal: TerminalField,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send
where
    E: std::error::Error + Send + Sync + 'static,
{
    stream::unfold(
        (Box::pin(inner), TerminalEvent::new(terminal), false),
        |(mut inner, mut marker, finished)| async move {
            if finished {
                return None;
            }
            let (item, finished) = match inner.next().await {
                Some(Ok(bytes)) => {
                    marker.feed(&bytes);
                    (Ok(bytes), false)
                }
                Some(Err(err)) => (Err(io::Error::other(err)), true),
                None if marker.done => return None,
                None => (
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unterminated upstream SSE",
                    )),
                    true,
                ),
            };
            Some((item, (inner, marker, finished)))
        },
    )
}

/// The fixed frame appended when an upstream SSE stream ends (error or EOF)
/// without a complete `data: [DONE]` event. The message is a constant short
/// reason; upstream error content is never echoed (wire contract 1.4.0).
/// It starts with a blank line so that, if the upstream was cut off in the
/// middle of an event, the partial line is terminated and this frame still
/// parses as its own event.
pub(crate) const UPSTREAM_STREAM_ABORTED_FRAME: &[u8] = b"\n\ndata: {\"error\":{\"type\":\"upstream_stream_aborted\",\"message\":\"upstream stream ended without its terminal event\"}}\n\n";

/// Pass `inner`'s bytes through unchanged while watching for a complete
/// `data: [DONE]` event. If the stream ends — one `Err`, or a clean EOF —
/// without one, append exactly one [`UPSTREAM_STREAM_ABORTED_FRAME`] and end;
/// after a seen `[DONE]`, end normally with nothing appended. `done_seen` is
/// set as soon as a complete `data: [DONE]` event has been observed, so the
/// caller can tell a well-terminated stream from an aborted one (used for the
/// `completed` event's success/failure status).
pub(crate) fn terminate_with_abort_frame<E>(
    inner: impl Stream<Item = Result<Bytes, E>> + Send + 'static,
    done_seen: Arc<AtomicBool>,
) -> impl Stream<Item = Bytes> + Send {
    stream::unfold(
        (
            Box::pin(inner),
            TerminalEvent::data_done(),
            done_seen,
            false,
        ),
        |(mut inner, mut marker, done_seen, finished)| async move {
            if finished {
                return None;
            }
            match inner.next().await {
                Some(Ok(bytes)) => {
                    marker.feed(&bytes);
                    if marker.is_done() {
                        done_seen.store(true, Ordering::Release);
                    }
                    Some((bytes, (inner, marker, done_seen, false)))
                }
                Some(Err(_)) if marker.is_done() => {
                    done_seen.store(true, Ordering::Release);
                    None
                }
                Some(Err(_)) => Some((
                    Bytes::from_static(UPSTREAM_STREAM_ABORTED_FRAME),
                    (inner, marker, done_seen, true),
                )),
                None if marker.is_done() => {
                    done_seen.store(true, Ordering::Release);
                    None
                }
                None => Some((
                    Bytes::from_static(UPSTREAM_STREAM_ABORTED_FRAME),
                    (inner, marker, done_seen, true),
                )),
            }
        },
    )
}

#[derive(Clone, Copy)]
enum TerminalField {
    DataDone,
    Event(&'static [u8]),
}

pub(crate) struct TerminalEvent {
    // Only a short marker can match; cap retained line bytes even when an
    // upstream sends arbitrarily large data lines. No response buffering.
    line: Vec<u8>,
    data_is_done: Option<bool>,
    after_cr: bool,
    done: bool,
    first_line: bool,
    terminal: TerminalField,
}

impl TerminalEvent {
    pub(crate) fn data_done() -> Self {
        Self::new(TerminalField::DataDone)
    }

    /// Whether a complete terminal event (`data: [DONE]` / `event: <target>`)
    /// has been observed so far.
    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    fn new(terminal: TerminalField) -> Self {
        Self {
            line: Vec::new(),
            data_is_done: None,
            after_cr: false,
            done: false,
            first_line: true,
            terminal,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.done {
                break;
            }
            if byte == b'\n' && self.after_cr {
                self.after_cr = false;
                continue;
            }
            self.after_cr = byte == b'\r';
            if matches!(byte, b'\r' | b'\n') {
                if self.first_line {
                    if self.line.starts_with(b"\xef\xbb\xbf") {
                        self.line.drain(..3);
                    }
                    self.first_line = false;
                }
                if self.line.is_empty() {
                    self.done = self.data_is_done.take() == Some(true);
                } else {
                    match self.terminal {
                        TerminalField::DataDone => {
                            if let Some(data) = self.line.strip_prefix(b"data:") {
                                let data = data.strip_prefix(b" ").unwrap_or(data);
                                // SSE joins multiple data fields with a newline, so
                                // even a second empty field makes this a different value.
                                self.data_is_done =
                                    Some(self.data_is_done.is_none() && data == b"[DONE]");
                            } else if self.line == b"data" {
                                self.data_is_done = Some(false);
                            }
                        }
                        TerminalField::Event(target) => {
                            if let Some(event) = self.line.strip_prefix(b"event:") {
                                let event = event.strip_prefix(b" ").unwrap_or(event);
                                self.data_is_done = Some(event == target);
                            } else if self.line == b"event" {
                                self.data_is_done = Some(false);
                            }
                        }
                    }
                }
                self.line.clear();
            } else if self.line.len() < 64 {
                self.line.push(byte);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[tokio::test]
    async fn terminal_event_survives_every_byte_split_and_sse_line_ending() {
        for body in [
            "data: partial\n\ndata: [DONE]\n\n",
            "data:[DONE]\r\r",
            ": heartbeat\r\ndata: [DONE]\r\n\r\n",
        ] {
            for split in 0..=body.len() {
                let inner = stream::iter([
                    Ok::<_, reqwest::Error>(Bytes::copy_from_slice(&body.as_bytes()[..split])),
                    Ok(Bytes::copy_from_slice(&body.as_bytes()[split..])),
                ]);
                let guarded = ensure_terminated(inner);
                let result: Result<Vec<_>, _> =
                    guarded.collect::<Vec<_>>().await.into_iter().collect();
                assert_eq!(result.unwrap().concat(), body.as_bytes());
            }
        }
    }

    #[tokio::test]
    async fn ignores_one_bom_only_at_the_start_for_all_chunk_boundaries() {
        for ending in [b"\n".as_slice(), b"\r\n", b"\r"] {
            let mut terminated = b"\xef\xbb\xbfdata: [DONE]".to_vec();
            terminated.extend_from_slice(ending);
            terminated.extend_from_slice(ending);
            let mut unterminated = b"\xef\xbb\xbfdata:".to_vec();
            unterminated.extend_from_slice(ending);
            unterminated.extend_from_slice(b"data: [DONE]");
            unterminated.extend_from_slice(ending);
            unterminated.extend_from_slice(ending);

            for body in [&terminated, &unterminated] {
                for split in 0..=body.len() {
                    let chunks = [
                        Bytes::copy_from_slice(&body[..split]),
                        Bytes::new(),
                        Bytes::copy_from_slice(&body[split..]),
                    ];
                    let result: Vec<_> = ensure_terminated(stream::iter(
                        chunks.into_iter().map(Ok::<_, reqwest::Error>),
                    ))
                    .collect()
                    .await;
                    assert_guarded_bytes(result, body, body == &terminated);
                }

                let body_bytes = body.to_vec();
                let byte_chunks = body_bytes
                    .into_iter()
                    .map(|byte| Ok::<_, reqwest::Error>(Bytes::copy_from_slice(&[byte])));
                let result: Vec<_> = ensure_terminated(stream::iter(byte_chunks)).collect().await;
                assert_guarded_bytes(result, body, body == &terminated);
            }
        }
    }

    fn assert_guarded_bytes(result: Vec<Result<Bytes, io::Error>>, body: &[u8], terminated: bool) {
        let errors: Vec<_> = result
            .iter()
            .filter_map(|item| item.as_ref().err())
            .collect();
        if terminated {
            assert!(errors.is_empty());
        } else {
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].kind(), io::ErrorKind::UnexpectedEof);
            assert!(result.last().unwrap().is_err());
        }
        let bytes: Vec<_> = result.into_iter().filter_map(Result::ok).collect();
        assert_eq!(bytes.concat(), body);
    }

    #[tokio::test]
    async fn does_not_strip_later_or_second_bom() {
        for body in [
            b"data: [OTHER]\n\n\xef\xbb\xbfdata: [DONE]\n\n".as_slice(),
            b"\n\n\xef\xbb\xbfdata: [DONE]\n\n",
            b"\xef\xbb\xbf\xef\xbb\xbfdata: [DONE]\n\n",
        ] {
            let result: Vec<_> = ensure_terminated(stream::iter([Ok::<_, reqwest::Error>(
                Bytes::copy_from_slice(body),
            )]))
            .collect()
            .await;
            assert!(
                matches!(result.last(), Some(Err(err)) if err.kind() == io::ErrorKind::UnexpectedEof)
            );
        }
    }

    #[tokio::test]
    async fn event_terminal_survives_chunk_splits_and_rejects_clean_truncation() {
        let body = b"event: message_delta\ndata: {}\n\nevent: message_stop\ndata: {}\n\n";
        for split in 0..=body.len() {
            let chunks = [
                Ok::<_, reqwest::Error>(Bytes::copy_from_slice(&body[..split])),
                Ok(Bytes::copy_from_slice(&body[split..])),
            ];
            let result: Result<Vec<_>, _> =
                ensure_event_terminated(stream::iter(chunks), b"message_stop")
                    .collect::<Vec<_>>()
                    .await
                    .into_iter()
                    .collect();
            assert_eq!(result.unwrap().concat(), body);
        }

        let truncated = b"event: message_delta\ndata: {}\n\n";
        let result: Vec<_> = ensure_event_terminated(
            stream::iter([Ok::<_, reqwest::Error>(Bytes::copy_from_slice(truncated))]),
            b"message_stop",
        )
        .collect()
        .await;
        assert!(matches!(
            result.last(),
            Some(Err(err)) if err.kind() == io::ErrorKind::UnexpectedEof
        ));
    }

    #[tokio::test]
    async fn abort_frame_passes_a_terminated_stream_through_unchanged() {
        let body = b"data: {\"delta\":{}}\n\ndata: [DONE]\n\n";
        for split in 0..=body.len() {
            let chunks = [
                Bytes::copy_from_slice(&body[..split]),
                Bytes::copy_from_slice(&body[split..]),
            ];
            let done_seen = Arc::new(AtomicBool::new(false));
            let result: Vec<_> = terminate_with_abort_frame(
                stream::iter(chunks.into_iter().map(Ok::<_, reqwest::Error>)),
                done_seen.clone(),
            )
            .collect()
            .await;
            assert_eq!(result.concat(), body.as_slice());
            assert!(done_seen.load(Ordering::Acquire));
        }
    }

    #[tokio::test]
    async fn abort_frame_is_appended_once_on_clean_eof_without_done() {
        let body = b"data: {\"delta\":{}}\n\n";
        let done_seen = Arc::new(AtomicBool::new(false));
        let result: Vec<_> = terminate_with_abort_frame(
            stream::iter([Ok::<_, reqwest::Error>(Bytes::copy_from_slice(body))]),
            done_seen.clone(),
        )
        .collect()
        .await;
        let mut expected = body.to_vec();
        expected.extend_from_slice(UPSTREAM_STREAM_ABORTED_FRAME);
        assert_eq!(result.concat(), expected.as_slice());
        assert!(!done_seen.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn abort_frame_is_appended_once_on_upstream_error_and_not_echoed() {
        let done_seen = Arc::new(AtomicBool::new(false));
        let result: Vec<_> = terminate_with_abort_frame(
            stream::iter([
                Ok::<_, io::Error>(Bytes::copy_from_slice(b"data: partial\n\n")),
                Err(io::Error::other("upstream boom")),
            ]),
            done_seen.clone(),
        )
        .collect()
        .await;
        let mut expected = b"data: partial\n\n".to_vec();
        expected.extend_from_slice(UPSTREAM_STREAM_ABORTED_FRAME);
        assert_eq!(result.concat(), expected.as_slice());
        assert!(!done_seen.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn abort_frame_is_not_appended_after_a_seen_done() {
        // EOF right after [DONE]: normal end, nothing appended.
        let done_seen = Arc::new(AtomicBool::new(false));
        let result: Vec<_> = terminate_with_abort_frame(
            stream::iter([Ok::<_, reqwest::Error>(Bytes::copy_from_slice(
                b"data: [DONE]\n\n",
            ))]),
            done_seen.clone(),
        )
        .collect()
        .await;
        assert_eq!(result.concat(), b"data: [DONE]\n\n".as_slice());
        assert!(done_seen.load(Ordering::Acquire));

        // An Err after [DONE] is also a normal end: no abort frame.
        let done_seen = Arc::new(AtomicBool::new(false));
        let result: Vec<_> = terminate_with_abort_frame(
            stream::iter([
                Ok::<_, io::Error>(Bytes::copy_from_slice(b"data: [DONE]\n\n")),
                Err(io::Error::other("upstream boom")),
            ]),
            done_seen.clone(),
        )
        .collect()
        .await;
        assert_eq!(result.concat(), b"data: [DONE]\n\n".as_slice());
        assert!(done_seen.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn abort_frame_detects_done_across_arbitrary_chunk_splits() {
        let body = b": ping\n\ndata: {\"a\":1}\n\ndata: [DONE]\n\ndata: trailing\n\n";
        for split in 0..=body.len() {
            let done_seen = Arc::new(AtomicBool::new(false));
            let result: Vec<_> = terminate_with_abort_frame(
                stream::iter([
                    Ok::<_, reqwest::Error>(Bytes::copy_from_slice(&body[..split])),
                    Ok(Bytes::copy_from_slice(&body[split..])),
                ]),
                done_seen.clone(),
            )
            .collect()
            .await;
            // Bytes pass through unchanged even past [DONE]; no abort frame.
            assert_eq!(result.concat(), body.as_slice());
            assert!(done_seen.load(Ordering::Acquire));
        }
    }
}
