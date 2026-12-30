//! 在 JSON 原文上逐个改写字符串，其余字节（数字、空白、键的顺序、重复的键）一个不动。

use std::ops::Range;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Key,
    Text,
    Number,
}

/// 原文里的一个键、字符串或数字。
pub(super) struct Token<'a> {
    pub kind: Kind,
    /// 解码后的字符串；数字是原文。
    pub text: &'a str,
    /// 这个值紧跟在 `arguments` 键后面。
    pub under_arguments: bool,
}

/// `raw` 是不是一个 JSON 对象或数组。
pub(super) fn is_container(raw: &str) -> bool {
    matches!(
        serde_json::from_str::<Value>(raw),
        Ok(Value::Object(_) | Value::Array(_))
    )
}

/// 把 `raw`（必须是合法 JSON）里的每个键、字符串、数字交给 `edit`；它返回新文本就重新编码替换。
/// 一处都没换返回 `None`。扫的是原文，所以重复的键、丢精度的数字也看得到。
pub(super) fn rewrite<E>(
    raw: &str,
    mut edit: impl FnMut(Token<'_>) -> Result<Option<String>, E>,
) -> Result<Option<String>, E> {
    let mut out = String::new();
    let mut copied = 0;
    for (range, kind, under_arguments) in lex(raw) {
        let source = &raw[range.clone()];
        let decoded;
        let text = match kind {
            Kind::Number => source,
            Kind::Key | Kind::Text => {
                // `raw` 已经是合法 JSON，解码不会失败；万一失败，按原文扫，不漏过去。
                decoded =
                    serde_json::from_str::<String>(source).unwrap_or_else(|_| source.to_string());
                &decoded
            }
        };
        let token = Token {
            kind,
            text,
            under_arguments,
        };
        if let Some(new) = edit(token)? {
            out.push_str(&raw[copied..range.start]);
            out.push_str(&Value::String(new).to_string());
            copied = range.end;
        }
    }
    if copied == 0 {
        return Ok(None);
    }
    out.push_str(&raw[copied..]);
    Ok(Some(out))
}

fn lex(raw: &str) -> Vec<(Range<usize>, Kind, bool)> {
    let bytes = raw.as_bytes();
    let mut tokens = Vec::new();
    let mut under_arguments = false;
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        match bytes[at] {
            b'"' => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                at = (at + 1).min(bytes.len());
                let is_key = bytes[at..]
                    .iter()
                    .find(|byte| !byte.is_ascii_whitespace())
                    .is_some_and(|&byte| byte == b':');
                if is_key {
                    tokens.push((start..at, Kind::Key, false));
                    under_arguments = serde_json::from_str::<String>(&raw[start..at])
                        .is_ok_and(|key| key == "arguments");
                } else {
                    tokens.push((start..at, Kind::Text, under_arguments));
                    under_arguments = false;
                }
            }
            b'-' | b'0'..=b'9' => {
                while at < bytes.len()
                    && matches!(bytes[at], b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E')
                {
                    at += 1;
                }
                tokens.push((start..at, Kind::Number, false));
                under_arguments = false;
            }
            b'{' | b'[' => {
                under_arguments = false;
                at += 1;
            }
            _ => at += 1,
        }
    }
    tokens
}
