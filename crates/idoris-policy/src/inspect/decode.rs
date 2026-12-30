//! L0 编码类逃逸（docs/15 §1.6）：base64 / base64url、百分号编码、hex。
//!
//! 对每个长得像编码串的 token 解码**一层**，解出合法 UTF-8 就用同一套 L0
//! （先归一化再扫描）检查解码后的文本；有命中就按命中的类别和敏感度报告
//! 整个编码串的原位置。只解一层：嵌套编码的成本无界。
//!
//! 百分号编码：只要有 ≥ 1 个合法 `%XX` 就解码；非法 `%`（如 `%ZZ`）原样保留并
//! 继续扫描，避免一个坏转义把整段合法内容抹掉。短百分号密钥（例如一个转义
//! 藏起 `sk-`）不依赖高熵规则。
//!
//! JSON 式 `\uXXXX`（十六进制大小写不限，含代理对）和 HTML 数字字符引用
//! `&#NN;`、`&#xHH;` / `&#XHH;` 同样只解一层：有合法转义才把解码视图再扫一遍，
//! 命中区间盖住原文里的整段写法。非法转义原样留下，从下一个 unit 继续。
//!
//! 已知缺口（不在本层覆盖）：UTF-16LE base64（如 PowerShell `-EncodedCommand`）
//! 解出的数字被 NUL 隔开；按 76 列折行的 MIME/PEM base64 跨行密钥。

use super::Hit;

/// 至少编码 9 个字节才值得解（短于 12 个字符的 base64 太容易撞上普通词）。
const MIN_BASE64: usize = 12;
const MIN_HEX: usize = 16;
const MIN_PERCENT_ESCAPES: usize = 1;

pub(super) fn scan(units: &[u16], hits: &mut Vec<Hit>) {
    // base64/hex: the base64url-or-standard alphabet plus up to two `=` of
    // padding. `=` elsewhere separates (`payload=<token>`).
    for (start, run_end) in runs(units, |b| b.is_ascii_alphanumeric() || b"+/_-".contains(&b)) {
        let mut end = run_end;
        while end < units.len() && end - run_end < 2 && units[end] == u16::from(b'=') {
            end += 1;
        }
        let token = ascii_bytes(&units[start..end]);
        for decoded in [decode_hex(&token), decode_base64(&token)]
            .into_iter()
            .flatten()
        {
            report(&decoded, start, end - start, hits);
        }
    }
    if let Some(view) = decode_percent(units) {
        report_mapped(&view, hits);
    }
}

/// `\uXXXX` 与 HTML 数字引用解一层后再扫。只对原文调用一次；解码视图自己会过一遍各种归一化视图。
pub(super) fn scan_textual_escapes(units: &[u16], hits: &mut Vec<Hit>) {
    if let Some(view) = decode_textual_escapes(units) {
        #[cfg(test)]
        TEXTUAL_ESCAPE_RESCANS.with(|count| count.set(count.get().saturating_add(1)));
        report_mapped(&view, hits);
    }
}

fn report_mapped(view: &MappedView, hits: &mut Vec<Hit>) {
    for mut hit in super::scan_all_views(&view.units, super::l0::scan_plain) {
        let first = view.origin[hit.start].0;
        let end = view.origin[hit.start + hit.length - 1].1;
        hit.start = first;
        hit.length = end - first;
        hits.push(hit);
    }
}

/// Maximal runs of ASCII bytes accepted by `member`, as `[start, end)`.
fn runs(units: &[u16], member: impl Fn(u8) -> bool) -> Vec<(usize, usize)> {
    let is_member = |u: u16| u8::try_from(u).is_ok_and(|b| b.is_ascii() && member(b));
    let mut out = Vec::new();
    let mut i = 0;
    while i < units.len() {
        if !is_member(units[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < units.len() && is_member(units[i]) {
            i += 1;
        }
        out.push((start, i));
    }
    out
}

/// Callers only pass runs of ASCII units.
fn ascii_bytes(units: &[u16]) -> Vec<u8> {
    units.iter().map(|&u| u as u8).collect()
}

fn report(decoded: &[u8], start: usize, length: usize, hits: &mut Vec<Hit>) {
    let Ok(text) = std::str::from_utf8(decoded) else {
        return;
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    for inner in super::scan_all_views(&units, super::l0::scan_plain) {
        hits.push(Hit {
            kind: inner.kind,
            start,
            length,
            sensitivity: inner.sensitivity,
        });
    }
}

struct MappedView {
    units: Vec<u16>,
    origin: Vec<(usize, usize)>,
}

#[cfg(test)]
thread_local! {
    static TEXTUAL_ESCAPE_VISITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static TEXTUAL_ESCAPE_RESCANS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_textual_escape_counters() {
    TEXTUAL_ESCAPE_VISITS.with(|visits| visits.set(0));
    TEXTUAL_ESCAPE_RESCANS.with(|count| count.set(0));
}

#[cfg(test)]
pub(super) fn textual_escape_visits() -> u64 {
    TEXTUAL_ESCAPE_VISITS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn textual_escape_rescans() -> u64 {
    TEXTUAL_ESCAPE_RESCANS.with(std::cell::Cell::get)
}

fn note_textual_visit() {
    #[cfg(test)]
    TEXTUAL_ESCAPE_VISITS.with(|visits| visits.set(visits.get().saturating_add(1)));
}

fn unit_at(input: &[u16], index: usize) -> Option<u16> {
    note_textual_visit();
    input.get(index).copied()
}

/// Decode one percent layer across the whole input, preserving separators and
/// UTF-16 source ranges. Invalid escapes/UTF-8 stay literal, never erase text.
/// `+` stays literal: this is percent encoding, not form-urlencoded parsing.
fn decode_percent(input: &[u16]) -> Option<MappedView> {
    fn byte_at(input: &[u16], at: usize) -> Option<u8> {
        let chunk = input.get(at..at + 3)?;
        if chunk[0] != u16::from(b'%') {
            return None;
        }
        Some(
            hex_value(u8::try_from(chunk[1]).ok()?)? << 4
                | hex_value(u8::try_from(chunk[2]).ok()?)?,
        )
    }
    let mut view = MappedView {
        units: Vec::with_capacity(input.len()),
        origin: Vec::with_capacity(input.len()),
    };
    let mut escapes = 0;
    let mut i = 0;
    while i < input.len() {
        let decoded = byte_at(input, i).and_then(|first| {
            let width = match first {
                0..=0x7f => 1,
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => return None,
            };
            let mut bytes = [0u8; 4];
            for (n, byte) in bytes.iter_mut().enumerate().take(width) {
                *byte = byte_at(input, i + n * 3)?;
            }
            let text = std::str::from_utf8(&bytes[..width]).ok()?;
            Some((text.chars().next()?, width * 3))
        });
        if let Some((character, consumed)) = decoded {
            let mut buffer = [0; 2];
            for &unit in character.encode_utf16(&mut buffer).iter() {
                view.units.push(unit);
                view.origin.push((i, i + consumed));
            }
            escapes += 1;
            i += consumed;
        } else {
            view.units.push(input[i]);
            view.origin.push((i, i + 1));
            i += 1;
        }
    }
    (escapes >= MIN_PERCENT_ESCAPES).then_some(view)
}

/// 数字字符引用最多读这么多位。更长直接当非法，避免为找分号扫到输入末尾。
const MAX_NUMERIC_DIGITS: usize = 8;

/// 转义前后各留这么多个 unit（再放宽到整行）。跨行身份证最长约 70 个 unit，手机号看前后 64 个 unit 的提示词，都在这个范围内。
const ESCAPE_CONTEXT: usize = 256;

/// 解一层 `\uXXXX` 与 `&#NN;` / `&#xHH;`。没有任何标记时不分配解码视图。
/// 有标记但没有合法转义时返回 `None`，调用方不得再扫解码文本。
/// 视图里只留转义附近的行：别处没有变化，已经按原文扫过了，长文里夹一个转义不必整篇再扫一遍。
/// 连续去掉的行用一个 NUL 顶替，免得前后两行被当成相邻。
fn decode_textual_escapes(input: &[u16]) -> Option<MappedView> {
    if !contains_escape_marker(input) {
        return None;
    }
    let mut full = MappedView {
        units: Vec::with_capacity(input.len()),
        origin: Vec::with_capacity(input.len()),
    };
    // 转义在解码视图里的位置，递增。
    let mut escapes = Vec::new();
    let mut i = 0;
    while i < input.len() {
        if let Some((ch, consumed)) = unicode_escape(input, i).or_else(|| html_numeric(input, i)) {
            escapes.push(full.units.len());
            push_decoded(&mut full, ch, i, i + consumed);
            i += consumed;
        } else {
            full.units.push(input[i]);
            full.origin.push((i, i + 1));
            i += 1;
        }
    }
    if escapes.is_empty() {
        return None;
    }
    let mut view = MappedView {
        units: Vec::new(),
        origin: Vec::new(),
    };
    let mut next = 0;
    let mut start = 0;
    let mut dropped = false;
    for line in full.units.split_inclusive(|&unit| unit == u16::from(b'\n')) {
        let end = start + line.len();
        // 跳过离这一行太远的转义；行是递增的，跳过的不会再用到。
        while escapes
            .get(next)
            .is_some_and(|&at| at + ESCAPE_CONTEXT < start)
        {
            next += 1;
        }
        if escapes
            .get(next)
            .is_some_and(|&at| at < end + ESCAPE_CONTEXT)
        {
            view.units.extend_from_slice(line);
            view.origin.extend_from_slice(&full.origin[start..end]);
            dropped = false;
        } else if !dropped {
            view.units.push(0);
            view.origin.push(full.origin[start]);
            dropped = true;
        }
        start = end;
    }
    Some(view)
}

fn contains_escape_marker(input: &[u16]) -> bool {
    let mut i = 0;
    while i < input.len() {
        let Some(unit) = unit_at(input, i) else {
            return false;
        };
        if unit == u16::from(b'\\') || unit == u16::from(b'&') {
            return true;
        }
        i += 1;
    }
    false
}

fn push_decoded(view: &mut MappedView, ch: char, start: usize, end: usize) {
    let mut buf = [0u16; 2];
    for &unit in ch.encode_utf16(&mut buf).iter() {
        view.units.push(unit);
        view.origin.push((start, end));
    }
}

/// `\u` 加四位十六进制。高代理必须紧跟低代理，否则整段留在原文里。
fn unicode_escape(input: &[u16], i: usize) -> Option<(char, usize)> {
    if unit_at(input, i)? != u16::from(b'\\') || unit_at(input, i + 1)? != u16::from(b'u') {
        return None;
    }
    let first = hex_unit(input, i + 2)?;
    if (0xD800..=0xDBFF).contains(&first) {
        if unit_at(input, i + 6)? != u16::from(b'\\') || unit_at(input, i + 7)? != u16::from(b'u') {
            return None;
        }
        let second = hex_unit(input, i + 8)?;
        if !(0xDC00..=0xDFFF).contains(&second) {
            return None;
        }
        let scalar = 0x1_0000 + ((u32::from(first) - 0xD800) << 10) + (u32::from(second) - 0xDC00);
        return char::from_u32(scalar).map(|ch| (ch, 12));
    }
    if (0xDC00..=0xDFFF).contains(&first) {
        return None;
    }
    char::from_u32(u32::from(first)).map(|ch| (ch, 6))
}

fn hex_unit(input: &[u16], at: usize) -> Option<u16> {
    let mut value = 0u16;
    for offset in 0..4 {
        let byte = u8::try_from(unit_at(input, at + offset)?).ok()?;
        value = (value << 4) | u16::from(hex_value(byte)?);
    }
    Some(value)
}

/// `&#十进制;` 或 `&#x十六进制;`，分号不能省。超出位数上限或不是标量值则失败。
fn html_numeric(input: &[u16], i: usize) -> Option<(char, usize)> {
    if unit_at(input, i)? != u16::from(b'&') || unit_at(input, i + 1)? != u16::from(b'#') {
        return None;
    }
    let third = unit_at(input, i + 2)?;
    let hex = third == u16::from(b'x') || third == u16::from(b'X');
    let (mut value, mut digits, mut cursor) = if hex {
        (0u32, 0usize, i + 3)
    } else {
        (u32::from(numeric_digit(third, false)?), 1usize, i + 3)
    };
    while digits < MAX_NUMERIC_DIGITS {
        let Some(unit) = unit_at(input, cursor) else {
            break;
        };
        let Some(digit) = numeric_digit(unit, hex) else {
            break;
        };
        let base = if hex { 16 } else { 10 };
        value = value.saturating_mul(base).saturating_add(u32::from(digit));
        digits += 1;
        cursor += 1;
    }
    if digits == 0 {
        return None;
    }
    let next = unit_at(input, cursor);
    if next.is_some_and(|unit| numeric_digit(unit, hex).is_some()) {
        return None;
    }
    if next != Some(u16::from(b';')) {
        return None;
    }
    char::from_u32(value).map(|ch| (ch, cursor + 1 - i))
}

fn numeric_digit(unit: u16, hex: bool) -> Option<u8> {
    let byte = u8::try_from(unit).ok()?;
    if hex {
        hex_value(byte)
    } else if byte.is_ascii_digit() {
        Some(byte - b'0')
    } else {
        None
    }
}

fn decode_hex(token: &[u8]) -> Option<Vec<u8>> {
    if token.len() < MIN_HEX || !token.len().is_multiple_of(2) {
        return None;
    }
    token
        .chunks(2)
        .map(|pair| Some(hex_value(pair[0])? << 4 | hex_value(pair[1])?))
        .collect()
}

/// 标准与 URL-safe 字母表都认，补位可有可无。
fn decode_base64(token: &[u8]) -> Option<Vec<u8>> {
    let body = token
        .strip_suffix(b"==")
        .or_else(|| token.strip_suffix(b"="))
        .unwrap_or(token);
    if body.len() < MIN_BASE64 || body.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for &c in body {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buffer = buffer << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
