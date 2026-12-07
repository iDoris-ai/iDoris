//! Validation for the on_demand/Supervisor chat path's `stream` handling
//! (wire contract 1.4.0).
//!
//! `stream=true` is honored by opening an upstream SSE stream that is
//! forwarded byte-for-byte (see `dispatch::dispatch_local_stream_observed`),
//! so this module no longer rejects it. What it still rejects, before any
//! budget reservation or Supervisor operation (so the error is an explicit
//! client error with no model side effects):
//!
//! - a `stream` value that is not a boolean (`null` or another JSON type is
//!   rejected instead of silently interpreted as `false`);
//! - `stream=true` combined with any of `tools` / `tool_choice` /
//!   `parallel_tool_calls` — streaming tool calls are not supported yet.
//!
//! `stream_options` is validated by `supervisor_parameters::validate`.

use serde_json::{Map, Value};

/// Validate the `stream`-related fields of an on_demand/Supervisor request.
///
/// `false` and an omitted key preserve the ordinary buffered response;
/// `true` opens the streamed path. Returns the `remediation` text for the
/// 400 envelope on rejection.
pub(crate) fn validate(object: &Map<String, Value>) -> Result<(), &'static str> {
    match object.get("stream") {
        None | Some(Value::Bool(false)) | Some(Value::Bool(true)) => {}
        Some(_) => {
            return Err(
                "stream must be a boolean; on_demand/Supervisor models support only stream=true or stream=false",
            );
        }
    }
    if object.get("stream").and_then(Value::as_bool) == Some(true) {
        for field in ["tools", "tool_choice", "parallel_tool_calls"] {
            if object.contains_key(field) {
                return Err(
                    "stream=true does not support tools yet (tools/tool_choice/parallel_tool_calls); retry with stream=false",
                );
            }
        }
    }
    Ok(())
}
