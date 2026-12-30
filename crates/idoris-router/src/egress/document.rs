//! 写过策略时的请求体扫描：把请求体切成片段，并能按同样的顺序写回去。

use std::convert::Infallible;

use idoris_policy::inspect::Segment;
use serde_json::{Map, Value};

use super::json_text::{self, Kind};
use crate::inspect::{
    MEDIA_TYPE_NAMES, OPAQUE_MEDIA_KEYS, READABLE_PART_TYPES, SCHEMA_KEYS, TOOL_CALL_PART_TYPES,
    is_data_url, is_integer_token_array,
};

struct OwnedSegment {
    text: String,
    replaceable: bool,
}

/// 一个请求体和它的全部片段。含原文，故意不实现 `Debug`。
pub(super) struct Document {
    pub value: Value,
    segments: Vec<OwnedSegment>,
    /// 含图片、音频、附件、token 数组等读不了的内容。
    pub opaque: bool,
}

impl Document {
    pub fn read(mut value: Value) -> Self {
        let mut segments = Vec::new();
        let mut opaque = value.get("input").is_some_and(is_integer_token_array);
        walk(
            &mut value,
            "",
            Place::default(),
            &mut opaque,
            &mut |text, replaceable| {
                segments.push(OwnedSegment {
                    text: text.to_string(),
                    replaceable,
                });
                None
            },
        );
        Self {
            value,
            segments,
            opaque,
        }
    }

    pub fn segments(&self) -> Vec<Segment<'_>> {
        self.segments
            .iter()
            .map(|segment| Segment {
                text: &segment.text,
                replaceable: segment.replaceable,
            })
            .collect()
    }

    /// 写回与片段一一对应的新文本。遍历和 [`Self::read`] 是同一个函数，顺序不会错位。
    pub fn write_back(mut self, texts: Vec<String>) -> Value {
        let mut texts = texts.into_iter();
        walk(
            &mut self.value,
            "",
            Place::default(),
            &mut false,
            &mut |text, replaceable| texts.next().filter(|new| replaceable && new != text),
        );
        self.value
    }
}

/// 正在走的子树是什么。
#[derive(Clone, Copy, Default)]
struct Place {
    /// `content` 的直接内容块，要过可读类型白名单。
    direct: bool,
    /// schema 或工具参数：键名和 `type` 是数据，不代表附件。
    data: bool,
    /// 工具参数：`name`、`type`、`id` 也是普通数据，可以替换。
    arguments: bool,
}

type Edit<'a> = dyn FnMut(&str, bool) -> Option<String> + 'a;

fn walk(value: &mut Value, key: &str, place: Place, opaque: &mut bool, edit: &mut Edit<'_>) {
    match value {
        Value::String(text) => {
            *opaque |= is_data_url(text);
            let new = if key == "arguments" && json_text::is_container(text) {
                walk_arguments(text, opaque, edit)
            } else {
                edit(text, place.arguments || !is_structural(key))
            };
            if let Some(new) = new {
                *text = new;
            }
        }
        Value::Number(number) => {
            edit(&number.to_string(), false);
        }
        Value::Array(items) => {
            for item in items {
                walk(item, key, place, opaque, edit);
            }
        }
        Value::Object(map) => {
            let kind = map.get("type").and_then(Value::as_str);
            let kind_in = |names: &[&str]| kind.is_some_and(|kind| is_one_of(kind, names));
            if !place.data {
                *opaque |= map.keys().any(|key| is_one_of(key, OPAQUE_MEDIA_KEYS))
                    || kind_in(MEDIA_TYPE_NAMES)
                    || (place.direct && !kind_in(READABLE_PART_TYPES));
            }
            // 工具参数里真的带了附件内容（`source: {type: base64, data}`），和参数恰好叫这个名字不同。
            *opaque |= is_base64_source(map);
            let tool_call = !place.data && kind_in(TOOL_CALL_PART_TYPES);
            for (key, item) in map.iter_mut() {
                edit(key, false);
                let arguments = place.arguments || (tool_call && key.eq_ignore_ascii_case("input"));
                let data = place.data || arguments || is_one_of(key, SCHEMA_KEYS);
                let place = Place {
                    direct: !data && key.eq_ignore_ascii_case("content"),
                    data,
                    arguments,
                };
                walk(item, key, place, opaque, edit);
            }
        }
        Value::Bool(_) | Value::Null => {}
    }
}

/// 工具参数是 JSON 文本：按解码后的内容切片段，没有替换就保留原字符串。
fn walk_arguments(raw: &str, opaque: &mut bool, edit: &mut Edit<'_>) -> Option<String> {
    *opaque |= serde_json::from_str(raw).is_ok_and(|value| has_base64_source(&value));
    let rewritten = json_text::rewrite::<Infallible>(raw, |token| {
        *opaque |= is_data_url(token.text);
        Ok(edit(token.text, token.kind == Kind::Text))
    });
    match rewritten {
        Ok(new) => new,
        Err(never) => match never {},
    }
}

fn is_base64_source(map: &Map<String, Value>) -> bool {
    map.get("type").and_then(Value::as_str) == Some("base64")
        && map.get("data").is_some_and(Value::is_string)
}

fn has_base64_source(value: &Value) -> bool {
    match value {
        Value::Object(map) => is_base64_source(map) || map.values().any(has_base64_source),
        Value::Array(items) => items.iter().any(has_base64_source),
        _ => false,
    }
}

/// 结构字段：参与扫描，但不能换成占位符。
fn is_structural(key: &str) -> bool {
    matches!(key, "model" | "role" | "type" | "name" | "id")
        || key.ends_with("_id")
        || key.ends_with("_ids")
}

fn is_one_of(value: &str, names: &[&str]) -> bool {
    names.iter().any(|name| value.eq_ignore_ascii_case(name))
}
