//! 把回复里的占位符换回原值：非流式整体处理，流式按 SSE 事件重组后逐字段处理。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::{Body, Bytes};
use futures_util::{StreamExt, stream};
use idoris_policy::inspect::redact::{RestoreError, RestoreFormat, RestoreTable, StreamRestorer};
use serde_json::{Map, Value, json};

use super::json_text::{self, Kind};
use super::off_worker;

pub(super) const RESTORE_FAILED: &str = "restore_failed";
pub(super) const RESTORE_FAILED_MESSAGE: &str =
    "the reply altered or invented a placeholder, so the original values could not be restored";

/// 单个 SSE 事件的上限；一直不结束的事件不能无限占内存。
const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;

/// 回复用的协议：决定工具参数是 JSON 文本还是对象，以及流式事件的形状。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wire {
    OpenAi,
    Anthropic,
}

/// 非流式回复。只改字符串，数字和其余字节不动。
pub(super) async fn buffered(table: Arc<RestoreTable>, wire: Wire, body: Body) -> Result<Body, ()> {
    let bytes = axum::body::to_bytes(body, usize::MAX)
        .await
        .map_err(|_| ())?;
    let size = bytes.len();
    let source = bytes.clone();
    let restored = off_worker(size, move || {
        let raw = std::str::from_utf8(&bytes).map_err(|_| ())?;
        restore_json(&table, wire, raw).map_err(|_| ())
    })
    .await??;
    Ok(Body::from(owned(restored.into_bytes(), source)))
}

/// 回填后的内容，连同它的来源：代理的并发许可挂在来源上，要等客户端收完才能放。
struct Restored {
    bytes: Vec<u8>,
    _source: Bytes,
}

impl AsRef<[u8]> for Restored {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

fn owned(bytes: Vec<u8>, source: Bytes) -> Bytes {
    Bytes::from_owner(Restored {
        bytes,
        _source: source,
    })
}

fn restore_json(table: &Arc<RestoreTable>, wire: Wire, raw: &str) -> Result<String, RestoreError> {
    if serde_json::from_str::<Value>(raw).is_err() {
        return table.restore(raw, RestoreFormat::Text);
    }
    let rewritten = json_text::rewrite(raw, |token| {
        if token.kind == Kind::Number {
            return Ok(None);
        }
        let format = if wire == Wire::OpenAi && token.under_arguments {
            RestoreFormat::JsonString
        } else {
            RestoreFormat::Text
        };
        let restored = table.restore(token.text, format)?;
        Ok((restored != token.text).then_some(restored))
    })?;
    Ok(rewritten.unwrap_or_else(|| raw.to_string()))
}

/// 流式回复。回填失败时置位 `failed`，发一个错误事件后结束，并丢掉上游。
pub(super) fn streamed(
    table: Arc<RestoreTable>,
    wire: Wire,
    body: Body,
    failed: Arc<AtomicBool>,
) -> Body {
    let state = (
        body.into_data_stream(),
        SseRestorer::new(table, wire),
        failed,
    );
    Body::from_stream(stream::unfold(Some(state), move |state| async move {
        let (mut upstream, mut restorer, failed) = state?;
        loop {
            let (chunk, ended) = match upstream.next().await {
                Some(Ok(chunk)) => (chunk, false),
                Some(Err(error)) => return Some((Err(error), None)),
                None => (Bytes::new(), true),
            };
            let mut out = Vec::new();
            if restorer.push(&chunk, ended, &mut out).is_err() {
                failed.store(true, Ordering::Release);
                out.extend_from_slice(error_frame(wire).as_bytes());
                return Some((Ok::<_, axum::Error>(owned(out, chunk)), None));
            }
            if ended {
                return (!out.is_empty()).then(|| (Ok(owned(out, chunk)), None));
            }
            if !out.is_empty() {
                return Some((Ok(owned(out, chunk)), Some((upstream, restorer, failed))));
            }
        }
    }))
}

fn error_frame(wire: Wire) -> String {
    let error = json!({
        "type": RESTORE_FAILED,
        "reason_code": RESTORE_FAILED,
        "message": RESTORE_FAILED_MESSAGE,
    });
    match wire {
        Wire::OpenAi => frame(None, &json!({ "error": error })),
        Wire::Anthropic => frame(Some("error"), &json!({"type": "error", "error": error})),
    }
}

fn frame(event: Option<&str>, data: &Value) -> String {
    match event {
        Some(event) => format!("event: {event}\ndata: {data}\n\n"),
        None => format!("data: {data}\n\n"),
    }
}

/// 一个增量字段在 `delta` 里的位置。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Key(String),
    Index(u64),
}

/// 一条连续的文本：choice 或 content block 的序号，加上字段位置。
type Slot = (u64, Vec<Step>);

struct SseRestorer {
    table: Arc<RestoreTable>,
    wire: Wire,
    /// 还没有结束的事件。
    buffer: Vec<u8>,
    /// `buffer` 里当前这一行的起点，以及已经找过换行的位置。
    line: usize,
    searched: usize,
    open: BTreeMap<Slot, StreamRestorer>,
    /// 最近一个事件去掉 `choices` 之后的外壳，补发尾巴时用。
    envelope: Map<String, Value>,
}

impl SseRestorer {
    fn new(table: Arc<RestoreTable>, wire: Wire) -> Self {
        Self {
            table,
            wire,
            buffer: Vec::new(),
            line: 0,
            searched: 0,
            open: BTreeMap::new(),
            envelope: Map::new(),
        }
    }

    /// 处理 `chunk` 之后所有已经完整的事件。流结束时还没写完的半个事件丢掉，SSE 客户端本来也不会派发它。
    fn push(&mut self, chunk: &[u8], ended: bool, out: &mut Vec<u8>) -> Result<(), RestoreError> {
        self.buffer.extend_from_slice(chunk);
        while let Some(end) = self.event_end(ended) {
            if end > MAX_EVENT_BYTES {
                return Err(RestoreError::MangledPlaceholder);
            }
            let event: Vec<u8> = self.buffer.drain(..end).collect();
            (self.line, self.searched) = (0, 0);
            self.event(&event, out)?;
        }
        if self.buffer.len() > MAX_EVENT_BYTES {
            return Err(RestoreError::MangledPlaceholder);
        }
        if ended {
            self.flush(|_| true, out)?;
        }
        Ok(())
    }

    /// 空行结束一个事件；行尾可以是 `\n`、`\r\n` 或 `\r`。
    fn event_end(&mut self, ended: bool) -> Option<usize> {
        while let Some(&byte) = self.buffer.get(self.searched) {
            if !matches!(byte, b'\n' | b'\r') {
                self.searched += 1;
                continue;
            }
            let mut next = self.searched + 1;
            if byte == b'\r' {
                match self.buffer.get(next) {
                    Some(b'\n') => next += 1,
                    // 后面可能还有一个 `\n`，等下一块。
                    None if !ended => return None,
                    _ => {}
                }
            }
            let blank = self.searched == self.line;
            (self.line, self.searched) = (next, next);
            if blank {
                return Some(next);
            }
        }
        None
    }

    fn event(&mut self, raw: &[u8], out: &mut Vec<u8>) -> Result<(), RestoreError> {
        // 不是 UTF-8 就没法确认占位符完整，按回填失败处理。
        let text = std::str::from_utf8(raw).map_err(|_| RestoreError::MangledPlaceholder)?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut other = Vec::new();
        let mut data: Option<String> = None;
        for line in text.split(['\n', '\r']).filter(|line| !line.is_empty()) {
            let value = match line.strip_prefix("data:") {
                Some(value) => value.strip_prefix(' ').unwrap_or(value),
                None if line == "data" => "",
                None => {
                    other.push(line);
                    continue;
                }
            };
            match &mut data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => data = Some(value.to_string()),
            }
        }
        let Some(data) = data else {
            out.extend_from_slice(raw);
            return Ok(());
        };
        if data == "[DONE]" {
            self.flush(|_| true, out)?;
            out.extend_from_slice(raw);
            return Ok(());
        }
        let restored = match serde_json::from_str::<Value>(&data) {
            Ok(mut value) => {
                let before = value.clone();
                match self.wire {
                    Wire::OpenAi => self.openai(&mut value, out)?,
                    Wire::Anthropic => self.anthropic(&mut value, out)?,
                }
                (value != before).then(|| value.to_string())
            }
            Err(_) => {
                let restored = self.table.restore(&data, RestoreFormat::Text)?;
                (restored != data).then_some(restored)
            }
        };
        let Some(restored) = restored else {
            out.extend_from_slice(raw);
            return Ok(());
        };
        for line in other {
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
        }
        for line in restored.split(['\n', '\r']) {
            out.extend_from_slice(b"data: ");
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
        }
        out.push(b'\n');
        Ok(())
    }

    fn openai(&mut self, event: &mut Value, out: &mut Vec<u8>) -> Result<(), RestoreError> {
        let Some(event) = event.as_object_mut() else {
            return self.whole(event);
        };
        for (key, value) in event.iter_mut() {
            if key != "choices" {
                self.whole(value)?;
            }
        }
        let Some(choices) = event.get_mut("choices").and_then(Value::as_array_mut) else {
            return Ok(());
        };
        let mut finished = Vec::new();
        for (position, choice) in choices.iter_mut().enumerate() {
            let Some(choice) = choice.as_object_mut() else {
                self.whole(choice)?;
                continue;
            };
            let index = index_of(choice, position);
            let last = choice
                .get("finish_reason")
                .is_some_and(|reason| !reason.is_null());
            for (key, value) in choice.iter_mut() {
                if key == "delta" {
                    self.delta(value, index, &mut Vec::new(), last)?;
                } else {
                    self.whole(value)?;
                }
            }
            if last {
                finished.push(index);
            }
        }
        self.envelope = event
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "choices" | "usage" | "error"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        self.flush(|index| finished.contains(&index), out)
    }

    fn anthropic(&mut self, event: &mut Value, out: &mut Vec<u8>) -> Result<(), RestoreError> {
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let index = event.get("index").and_then(Value::as_u64);
        match (kind.as_str(), index) {
            ("content_block_start", Some(index)) => self.block(event, "content_block", index),
            ("content_block_delta", Some(index)) => self.block(event, "delta", index),
            ("content_block_stop", Some(index)) => {
                self.flush(|open| open == index, out)?;
                self.whole(event)
            }
            ("message_delta" | "message_stop", _) => {
                self.flush(|_| true, out)?;
                self.whole(event)
            }
            _ => self.whole(event),
        }
    }

    /// 一个 content block 的开头或增量：正文字段接着流，其余字段整体回填。
    fn block(&mut self, event: &mut Value, part: &str, index: u64) -> Result<(), RestoreError> {
        let Some(part) = event.get_mut(part).and_then(Value::as_object_mut) else {
            return self.whole(event);
        };
        for (key, value) in part.iter_mut() {
            match value {
                Value::String(text) if anthropic_delta_type(key).is_some() => {
                    *text = self.text((index, vec![Step::Key(key.clone())]), text, false)?;
                }
                _ => self.whole(value)?,
            }
        }
        Ok(())
    }

    /// `delta` 里除结构字段外的每个字符串都是一条连续文本的一段。
    fn delta(
        &mut self,
        value: &mut Value,
        choice: u64,
        path: &mut Vec<Step>,
        last: bool,
    ) -> Result<(), RestoreError> {
        match value {
            Value::String(text) => {
                let structural = matches!(
                    path.last(),
                    Some(Step::Key(key)) if matches!(key.as_str(), "role" | "id" | "type")
                );
                *text = if structural {
                    self.table.restore(text, RestoreFormat::Text)?
                } else {
                    self.text((choice, path.clone()), text, last)?
                };
            }
            Value::Array(items) => {
                for (position, item) in items.iter_mut().enumerate() {
                    let index = item
                        .as_object()
                        .map_or(position as u64, |item| index_of(item, position));
                    path.push(Step::Index(index));
                    self.delta(item, choice, path, last)?;
                    path.pop();
                }
            }
            Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    path.push(Step::Key(key.clone()));
                    self.delta(item, choice, path, last)?;
                    path.pop();
                }
            }
            Value::Number(_) | Value::Bool(_) | Value::Null => {}
        }
        Ok(())
    }

    /// 接上 `slot` 这条文本的下一段；`last` 表示这个事件之后它就结束了，尾巴一起放进来。
    fn text(&mut self, slot: Slot, chunk: &str, last: bool) -> Result<String, RestoreError> {
        let mut stream = self
            .open
            .remove(&slot)
            .unwrap_or_else(|| self.table.stream(format_of(&slot)));
        let mut restored = stream.push(chunk)?;
        if last {
            restored.push_str(&stream.finish()?);
        } else {
            self.open.insert(slot, stream);
        }
        Ok(restored)
    }

    /// 结束选中的文本；扣着的尾巴各自补发一个增量事件。
    fn flush(&mut self, ends: impl Fn(u64) -> bool, out: &mut Vec<u8>) -> Result<(), RestoreError> {
        let slots: Vec<Slot> = self
            .open
            .keys()
            .filter(|(index, _)| ends(*index))
            .cloned()
            .collect();
        for slot in slots {
            let Some(stream) = self.open.remove(&slot) else {
                continue;
            };
            let tail = stream.finish()?;
            if !tail.is_empty() {
                out.extend_from_slice(self.tail_event(slot, tail).as_bytes());
            }
        }
        Ok(())
    }

    fn tail_event(&self, (index, path): Slot, tail: String) -> String {
        match self.wire {
            Wire::OpenAi => {
                let delta = path
                    .into_iter()
                    .rev()
                    .fold(Value::String(tail), |inner, step| match (step, inner) {
                        (Step::Key(key), inner) => Value::Object(Map::from_iter([(key, inner)])),
                        (Step::Index(index), Value::Object(mut item)) => {
                            item.insert("index".to_string(), Value::from(index));
                            Value::Array(vec![Value::Object(item)])
                        }
                        (Step::Index(_), inner) => Value::Array(vec![inner]),
                    });
                let mut event = self.envelope.clone();
                event.insert(
                    "choices".to_string(),
                    json!([{"index": index, "delta": delta, "finish_reason": null}]),
                );
                frame(None, &Value::Object(event))
            }
            Wire::Anthropic => {
                let field = match path.into_iter().next() {
                    Some(Step::Key(field)) => field,
                    _ => "text".to_string(),
                };
                let kind = anthropic_delta_type(&field).unwrap_or("text_delta");
                let delta = Map::from_iter([
                    ("type".to_string(), Value::from(kind)),
                    (field, Value::String(tail)),
                ]);
                frame(
                    Some("content_block_delta"),
                    &json!({"type": "content_block_delta", "index": index, "delta": delta}),
                )
            }
        }
    }

    /// 不是增量的部分：每个字符串各自完整，直接回填。
    fn whole(&self, value: &mut Value) -> Result<(), RestoreError> {
        match value {
            Value::String(text) => *text = self.table.restore(text, RestoreFormat::Text)?,
            Value::Array(items) => {
                for item in items {
                    self.whole(item)?;
                }
            }
            Value::Object(map) => {
                for item in map.values_mut() {
                    self.whole(item)?;
                }
            }
            Value::Number(_) | Value::Bool(_) | Value::Null => {}
        }
        Ok(())
    }
}

fn index_of(object: &Map<String, Value>, position: usize) -> u64 {
    object
        .get("index")
        .and_then(Value::as_u64)
        .unwrap_or(position as u64)
}

fn format_of((_, path): &Slot) -> RestoreFormat {
    match path.last() {
        Some(Step::Key(key)) if matches!(key.as_str(), "arguments" | "partial_json") => {
            RestoreFormat::JsonString
        }
        _ => RestoreFormat::Text,
    }
}

/// content block 里逐段到达的字段，以及它的增量类型。
fn anthropic_delta_type(field: &str) -> Option<&'static str> {
    match field {
        "text" => Some("text_delta"),
        "thinking" => Some("thinking_delta"),
        "partial_json" => Some("input_json_delta"),
        _ => None,
    }
}
