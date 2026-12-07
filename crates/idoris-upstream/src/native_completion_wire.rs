//! Shared OpenAI wire conversion for lifecycle adapters. Lifecycle admission,
//! transport deadlines and cancellation remain the adapter/Supervisor's job.
use idoris_backend::{BackendError, ChatRequest, ChatResponse};
use serde_json::{Value, json};

pub fn request_body(request: &ChatRequest, engine_model: &str) -> Value {
    let mut body = request
        .native
        .as_ref()
        .map(|native| native.parameters.clone())
        .unwrap_or_default();
    let messages = request
        .native
        .as_ref()
        .map(|native| native.messages.clone())
        .unwrap_or_else(|| {
            request
                .messages
                .iter()
                .map(|message| json!({"role": message.role, "content": message.content}))
                .collect()
        });
    body.insert("model".into(), json!(engine_model));
    body.insert("messages".into(), json!(messages));
    Value::Object(body)
}

/// Formal native completions must identify their actual backend model.
/// Selected/requested model identities are not evidence of what served a call.
pub fn response(raw: Value) -> Result<ChatResponse, BackendError> {
    let model = raw
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.trim().is_empty())
        .ok_or_else(|| BackendError::Upstream {
            message: "native runtime response missing a nonempty actual model".into(),
        })?
        .to_string();
    let invalid = || BackendError::Upstream {
        message: "native runtime response missing text or tool completion".into(),
    };
    let message = raw
        .pointer("/choices/0/message")
        .and_then(Value::as_object)
        .ok_or_else(invalid)?;
    let content = match message.get("content") {
        Some(Value::String(content)) => content.clone(),
        None | Some(Value::Null)
            if message
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|calls| !calls.is_empty()) =>
        {
            String::new()
        }
        // A completion the engine finished without any visible text — for example `max_tokens: 1` spent on a
        // special or thinking token, so oMLX answers `finish_reason: "length"` and a message with only `role` —
        // is a valid, empty completion, not an upstream fault. Only the normal finishes count: an empty message
        // ending in `error`, `abort`, `content_filter` or anything else is still an upstream fault.
        None | Some(Value::Null)
            if raw
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| matches!(reason, "length" | "stop")) =>
        {
            String::new()
        }
        _ => return Err(invalid()),
    };
    Ok(ChatResponse {
        model,
        content,
        native: Some(raw),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::response;

    #[test]
    fn a_finished_completion_without_content_is_an_empty_success() {
        for reason in ["length", "stop"] {
            let raw = json!({
                "model": "Qwen3-0.6B-4bit",
                "choices": [{"index": 0, "message": {"role": "assistant"}, "finish_reason": reason}],
                "usage": {"prompt_tokens": 9, "completion_tokens": 1}
            });
            let parsed = response(raw.clone()).expect("a finished, empty completion is valid");
            assert_eq!(parsed.content, "");
            assert_eq!(parsed.native, Some(raw));
        }
        let null_content = json!({
            "model": "m",
            "choices": [{"message": {"role": "assistant", "content": null}, "finish_reason": "length"}]
        });
        assert_eq!(response(null_content).unwrap().content, "");
    }

    #[test]
    fn an_empty_message_without_a_normal_finish_is_still_an_upstream_error() {
        for raw in [
            json!({"model": "m", "choices": [{"message": {"role": "assistant"}}]}),
            json!({"model": "m", "choices": [{"message": {"role": "assistant"}, "finish_reason": ""}]}),
            json!({"model": "m", "choices": [{"message": {"role": "assistant"}, "finish_reason": null}]}),
            json!({"model": "m", "choices": [{"message": {"role": "assistant"}, "finish_reason": "error"}]}),
            json!({"model": "m", "choices": [{"message": {"role": "assistant"}, "finish_reason": "abort"}]}),
            json!({"model": "m", "choices": [{"message": {"role": "assistant"}, "finish_reason": "content_filter"}]}),
            json!({"model": "m", "choices": [{"message": {"content": 7}, "finish_reason": "stop"}]}),
        ] {
            let error = response(raw).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("missing text or tool completion"),
                "{error}"
            );
        }
    }
}
