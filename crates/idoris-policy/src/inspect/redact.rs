//! 可逆脱敏引擎（docs/15 §1.4，M5-12）：稳定占位符替换、脱敏后二次扫描、
//! 回填与流式回填。纯函数，不接线——请求路径何时允许 REDACT 取决于调用方
//! 同意的线上表示，那是另一个决定。
//!
//! - 同一个原值在一次请求里永远得到同一个占位符 `[KIND_N]`。
//! - 脱敏后的文本再跑一遍完整 L0；只要还有命中就拒绝（fail-closed），
//!   绝不把「替换了一部分」的文本放出去。
//! - R-1/R-2：回填时，输出里出现映射表之外的占位符形状，或者已知占位符被
//!   改写（宽字符折叠、ASCII 字母数字大写归一化后匹配），拒绝回填，不猜。
//!   仅完整落在同一个原始字面量内的匹配豁免；分隔文本也参与归一化。
//!   合法回填条目被原值替换后重置匹配缓冲，不把消失的名字和后续数字拼接。
//! - 回复没有用到的占位符不算错误。
//! - 整个请求体的所有片段共用一张回填表；含「永远只拦」的类别就拒绝。
//! - R-4：映射表只活在这个值里；`Debug` 不打印原值。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use idoris_contracts::common::PrivacyClass;
use idoris_contracts::inspect::{InspectAction, InspectResponse};

use super::{
    EntityKind, InspectCtx, ScanStatus, Segment, SegmentScan, SemanticHit, SemanticKind,
    count_kinds, inspect, join,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedactError {
    /// 判定或上下文不允许脱敏（没有同意、不许出网、扫描不完整）。
    NotRedactable,
    /// 含「永远只拦」的类别。
    AlwaysBlocked,
    /// 有命中换不掉（对象键、数字、跨片段），或替换后仍能找到。
    ResidualFinding,
    /// span 越界、为空，或不落在合法的字符边界上。
    InvalidSpan,
}

impl fmt::Display for RedactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotRedactable => "redaction is not permitted for this input",
            Self::AlwaysBlocked => "input contains a kind that is never redacted",
            Self::ResidualFinding => "sensitive content would remain after redaction",
            Self::InvalidSpan => "a finding has an invalid span",
        })
    }
}

impl std::error::Error for RedactError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreError {
    /// R-2：输出里有映射表之外的占位符。
    UnknownPlaceholder,
    /// R-1：已知占位符被模型改写。
    MangledPlaceholder,
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownPlaceholder => "output contains an unknown placeholder",
            Self::MangledPlaceholder => "output contains a mangled placeholder",
        })
    }
}

impl std::error::Error for RestoreError {}

/// 回填时原值怎么写进输出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreFormat {
    /// 原样写入。
    Text,
    /// 输出是 JSON 文本（工具参数 `arguments`），占位符在字符串里：原值按
    /// JSON 字符串转义。
    JsonString,
}

struct Entry {
    placeholder: String,
    value: String,
    kind: EntityKind,
}

/// 一次请求的回填表，只在内存里。同一张表可以同时开多个互不影响的
/// [`StreamRestorer`]。
pub struct RestoreTable {
    /// 按占位符首次出现的顺序。
    entries: Vec<Entry>,
    /// Placeholder-shaped tokens the input already contained. They are the
    /// user's own text: `restore` must pass them through untouched instead of
    /// demanding they be in the table.
    literals: HashSet<String>,
    /// Normalized placeholder names, sorted for prefix lookup.
    names: Vec<String>,
    max_name: usize,
    /// Longest bracket spelling worth buffering.
    limit: usize,
}

impl fmt::Debug for RestoreTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestoreTable")
            .field("placeholders", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl RestoreTable {
    fn new(entries: Vec<Entry>, literals: HashSet<String>) -> Self {
        let limit = entries
            .iter()
            .map(|entry| entry.placeholder.len())
            .chain(literals.iter().map(String::len))
            .max()
            .unwrap_or(0)
            .max(64);
        let mut names: Vec<_> = entries
            .iter()
            .map(|entry| normalize(&entry.placeholder))
            .collect();
        names.sort_unstable();
        let max_name = names.iter().map(String::len).max().unwrap_or(0);
        Self {
            entries,
            literals,
            names,
            max_name,
            limit,
        }
    }

    /// 占位符个数。
    pub fn placeholder_count(&self) -> usize {
        self.entries.len()
    }

    /// 按审计名统计占位符个数，不含原值。
    pub fn kind_counts(&self) -> BTreeMap<&'static str, usize> {
        count_kinds(self.entries.iter().map(|entry| entry.kind))
    }

    pub fn stream(self: &Arc<Self>, format: RestoreFormat) -> StreamRestorer {
        StreamRestorer {
            table: Arc::clone(self),
            format,
            token: None,
            normalized: String::new(),
            origins: Vec::new(),
            after_word: false,
            escape: 0,
            code: 0,
            decoded: None,
            held: String::new(),
            released: 0,
            hold_from: None,
            failed: None,
        }
    }

    /// Restore with the same scanner as streaming.
    pub fn restore(
        self: &Arc<Self>,
        output: &str,
        format: RestoreFormat,
    ) -> Result<String, RestoreError> {
        let mut stream = self.stream(format);
        let mut result = stream.push(output)?;
        result.push_str(&stream.finish()?);
        Ok(result)
    }
}

/// 单个字符串的脱敏结果：发出去的文本 + 只在内存里的回填表。
pub struct Redaction {
    pub text: String,
    table: Arc<RestoreTable>,
}

impl fmt::Debug for Redaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redaction")
            .field("text", &self.text)
            .field("placeholders", &self.table.placeholder_count())
            .finish_non_exhaustive()
    }
}

/// 整个请求体的脱敏结果。
pub struct SegmentRedaction {
    /// 与输入片段一一对应的新文本；不可替换的片段原样返回。
    pub texts: Vec<String>,
    pub table: Arc<RestoreTable>,
}

/// Never prints the outgoing text.
impl fmt::Debug for SegmentRedaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SegmentRedaction")
            .field("segments", &self.texts.len())
            .field("placeholders", &self.table.placeholder_count())
            .finish_non_exhaustive()
    }
}

/// 按 `verdict`（必须是对同一个 `input` 的 REDACT 判定）替换每个命中。
pub fn redact(
    input: &str,
    verdict: &InspectResponse,
    ctx: &InspectCtx,
) -> Result<Redaction, RedactError> {
    if verdict.action != InspectAction::Redact {
        return Err(RedactError::NotRedactable);
    }
    let mut hits = Vec::with_capacity(verdict.findings.len());
    for finding in &verdict.findings {
        let span = finding.span.ok_or(RedactError::NotRedactable)?;
        hits.push(Located {
            segment: 0,
            start: usize::try_from(span.start).map_err(|_| RedactError::InvalidSpan)?,
            length: usize::try_from(span.length).map_err(|_| RedactError::InvalidSpan)?,
            kind: EntityKind::Rule(finding.kind),
        });
    }
    let segment = Segment {
        text: input,
        replaceable: true,
    };
    let SegmentRedaction { texts, table } = substitute(&[segment], hits, ctx)?;
    Ok(Redaction {
        text: texts.concat(),
        table,
    })
}

/// 替换整个请求体里的 L0 与 L1 命中，所有片段共用一张回填表。`scan` 必须是
/// 对同一组 `segments` 的 [`super::inspect_segments`] 结果。
pub fn redact_segments(
    segments: &[Segment<'_>],
    scan: &SegmentScan,
    semantic: &[SemanticHit],
    ctx: &InspectCtx,
) -> Result<SegmentRedaction, RedactError> {
    if scan.status != ScanStatus::Complete
        || ctx.declared == PrivacyClass::LocalOnly
        || !ctx.remote_allowed
        || !ctx.redact_consent
    {
        return Err(RedactError::NotRedactable);
    }
    if scan
        .hits
        .iter()
        .map(|hit| EntityKind::Rule(hit.kind))
        .chain(semantic.iter().map(|hit| EntityKind::Semantic(hit.kind)))
        .any(|kind| !kind.is_redactable())
    {
        return Err(RedactError::AlwaysBlocked);
    }
    let mut hits = Vec::with_capacity(scan.hits.len() + semantic.len());
    for hit in &scan.hits {
        let span = hit.span.ok_or(RedactError::ResidualFinding)?;
        hits.push(Located {
            segment: span.segment,
            start: span.start,
            length: span.length,
            kind: EntityKind::Rule(hit.kind),
        });
    }
    hits.extend(semantic.iter().map(|hit| Located {
        segment: hit.segment,
        start: hit.start,
        length: hit.length,
        kind: EntityKind::Semantic(hit.kind),
    }));
    substitute(segments, hits, ctx)
}

/// One finding of either layer, in UTF-16 units of its segment.
struct Located {
    segment: usize,
    start: usize,
    length: usize,
    kind: EntityKind,
}

/// 唯一的替换实现。重叠的命中合并成一段，用最先出现的那个类别命名。
fn substitute(
    segments: &[Segment<'_>],
    mut hits: Vec<Located>,
    ctx: &InspectCtx,
) -> Result<SegmentRedaction, RedactError> {
    if hits.iter().any(|hit| !hit.kind.is_redactable()) {
        return Err(RedactError::AlwaysBlocked);
    }
    let units: Vec<Vec<u16>> = segments
        .iter()
        .map(|segment| segment.text.encode_utf16().collect())
        .collect();
    // 每条命中自己的原文也要复查：被合并进更长一段的人名，在别处仍可能单独出现。
    let mut originals = HashSet::new();
    for hit in &hits {
        let units = units.get(hit.segment).ok_or(RedactError::InvalidSpan)?;
        let end = hit
            .start
            .checked_add(hit.length)
            .filter(|&end| hit.length > 0 && end <= units.len())
            .ok_or(RedactError::InvalidSpan)?;
        originals.insert(utf16(&units[hit.start..end])?);
    }
    if hits.iter().any(|hit| !segments[hit.segment].replaceable) {
        return Err(RedactError::ResidualFinding);
    }
    hits.sort_by_key(|hit| (hit.segment, hit.start));

    let mut names = Allocator::new(segments);
    let mut texts = Vec::with_capacity(segments.len());
    let mut pending = hits.iter().peekable();
    for (index, units) in units.iter().enumerate() {
        let mut text = String::new();
        let mut cursor = 0;
        while let Some(first) = pending.next_if(|hit| hit.segment == index) {
            let mut end = first.start + first.length;
            while let Some(next) = pending.next_if(|hit| hit.segment == index && hit.start < end) {
                end = end.max(next.start + next.length);
            }
            text.push_str(&utf16(&units[cursor..first.start])?);
            let original = utf16(&units[first.start..end])?;
            text.push_str(names.placeholder(original, first.kind));
            cursor = end;
        }
        text.push_str(&utf16(&units[cursor..])?);
        texts.push(text);
    }

    originals.extend(names.entries.iter().map(|entry| entry.value.clone()));
    // 同一个值写在 JSON 文本里（历史工具参数）是转义后的样子，也要查；只查一层。
    let escaped: Vec<_> = originals.iter().map(|value| json_escape(value)).collect();
    originals.extend(escaped);
    let residual = !inspect(&join(texts.iter().map(String::as_str)), ctx)
        .findings
        .is_empty()
        || originals
            .iter()
            .any(|value| texts.iter().any(|text| text.contains(value.as_str())));
    if residual {
        return Err(RedactError::ResidualFinding);
    }
    let literals = segments
        .iter()
        .flat_map(|segment| placeholder_tokens(segment.text))
        .collect();
    Ok(SegmentRedaction {
        texts,
        table: Arc::new(RestoreTable::new(names.entries, literals)),
    })
}

/// Mints placeholders in order of first appearance.
struct Allocator {
    /// Normalized input, one NUL-terminated run per segment.
    taken: String,
    counters: HashMap<String, usize>,
    by_value: HashMap<String, usize>,
    entries: Vec<Entry>,
}

impl Allocator {
    fn new(segments: &[Segment<'_>]) -> Self {
        let normalized: Vec<_> = segments.iter().map(|s| normalize(s.text)).collect();
        Self {
            taken: join(normalized.iter().map(String::as_str)),
            counters: HashMap::new(),
            by_value: HashMap::new(),
            entries: Vec::new(),
        }
    }

    fn placeholder(&mut self, value: String, kind: EntityKind) -> &str {
        let index = match self.by_value.get(&value) {
            Some(&index) => index,
            None => {
                let label = kind.label();
                let n = self.counters.entry(label.clone()).or_insert(0);
                // U1: reserve normalized input names, including bare and fullwidth
                // spellings, before minting placeholders.
                let placeholder = loop {
                    *n += 1;
                    let candidate = format!("[{label}_{n}]");
                    if !self.taken.contains(&normalize(&candidate)) {
                        break candidate;
                    }
                };
                self.by_value.insert(value.clone(), self.entries.len());
                self.entries.push(Entry {
                    placeholder,
                    value,
                    kind,
                });
                self.entries.len() - 1
            }
        };
        &self.entries[index].placeholder
    }
}

impl Redaction {
    #[cfg(test)]
    pub(super) fn empty_for_test() -> Self {
        Self::from_table_for_test(Arc::new(RestoreTable::new(Vec::new(), HashSet::new())))
    }

    #[cfg(test)]
    pub(super) fn from_table_for_test(table: Arc<RestoreTable>) -> Self {
        Self {
            text: String::new(),
            table,
        }
    }

    /// Restore plain text with the same scanner as streaming.
    pub fn restore(&self, output: &str) -> Result<String, RestoreError> {
        self.table.restore(output, RestoreFormat::Text)
    }

    pub fn stream(&self) -> StreamRestorer {
        self.table.stream(RestoreFormat::Text)
    }
}

/// Bounded bracket classifier. After the spelling buffer fills, structural
/// state still follows the entire token: overflow never becomes an exemption.
struct Token {
    spelling: String,
    overflow: bool,
    uppercase: bool,
    reserved: bool,
    digits: bool,
    indexed: bool,
}

impl Token {
    fn new() -> Self {
        Self {
            spelling: "[".into(),
            overflow: false,
            uppercase: true,
            reserved: false,
            digits: false,
            indexed: false,
        }
    }

    fn advance(&mut self, c: char) {
        let c = fold_width(c);
        self.uppercase &= !c.is_ascii_lowercase();
        if c == '_' {
            self.reserved = !self.overflow
                && reserved_kind(
                    &self.spelling[1..]
                        .chars()
                        .map(fold_width)
                        .collect::<String>(),
                );
            self.indexed = self.overflow || self.spelling.len() > 1;
            self.digits = false;
        } else if c.is_ascii_digit() {
            self.digits = self.indexed;
        } else {
            self.indexed = false;
            self.digits = false;
        }
    }

    fn placeholder(&self) -> bool {
        self.digits && (self.uppercase || self.reserved)
    }
}

/// Most output bytes withheld while a de-bracketed placeholder name may still
/// be forming. Separators inside a name are unlimited, so past this the text is
/// released while detection keeps its state.
const HOLD_LIMIT: usize = 256;

/// Incremental restoration over UTF-8 strings. Call `finish` to validate the
/// tail, even after the last `push` emitted text. All output is provisional
/// until `finish` succeeds; discard it on any error. A failed `push`
/// permanently poisons the restorer.
///
/// A de-bracketed name must start at a word boundary and stay on one line, so
/// `cyborg 1` or a line ending in `who.org` before a numbered list is ordinary.
///
/// Text that may be the start of a de-bracketed placeholder is withheld until
/// it is ruled out, so a rejected name is not half shown to the user. A
/// placeholder the output never used is not an error.
///
/// Held spelling is bounded by max(64, longest table entry or input literal)
/// plus [`HOLD_LIMIT`]. Shape state and the normalized suffix remain bounded
/// independently of output length, including unclosed brackets and arbitrarily
/// long separator runs.
pub struct StreamRestorer {
    table: Arc<RestoreTable>,
    format: RestoreFormat,
    token: Option<Token>,
    /// The last `max_name` normalized characters.
    normalized: String,
    /// Output position of each `normalized` character that may start a name;
    /// `None` when it directly follows another ASCII letter or digit.
    origins: Vec<Option<usize>>,
    /// The previous output character was an ASCII letter or digit.
    after_word: bool,
    /// JSON escape progress: 0 outside, 5 after the backslash, then the number
    /// of `\uXXXX` digits left.
    escape: u8,
    /// Value of the `\uXXXX` digits seen so far.
    code: u32,
    /// Bracket token as the JSON string will read once decoded: catches a
    /// placeholder spelled with escapes, which `token` cannot see.
    decoded: Option<Token>,
    /// Output accepted but not yet released.
    held: String,
    /// Bytes already released, i.e. the output position of `held`.
    released: usize,
    /// Output position where a possible placeholder name starts.
    hold_from: Option<usize>,
    failed: Option<RestoreError>,
}

impl StreamRestorer {
    pub fn push(&mut self, chunk: &str) -> Result<String, RestoreError> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let result = self.scan(chunk);
        if let Err(error) = result {
            self.failed = Some(error);
        }
        result
    }

    fn scan(&mut self, chunk: &str) -> Result<String, RestoreError> {
        let mut out = String::new();
        for c in chunk.chars() {
            if c == ']' && self.token.is_some() {
                let mut token = self.token.take().ok_or(RestoreError::MangledPlaceholder)?;
                if !token.overflow {
                    token.spelling.push(c);
                    if self.table.literals.contains(&token.spelling) {
                        self.emit(&token.spelling, true, &mut out)?;
                        continue;
                    }
                    if let Some(entry) = self
                        .table
                        .entries
                        .iter()
                        .find(|entry| entry.placeholder == token.spelling)
                    {
                        // The spelling disappears from visible output; unlike an input literal,
                        // it must not combine with following digits into a different name.
                        let value = match self.format {
                            RestoreFormat::Text => entry.value.clone(),
                            RestoreFormat::JsonString => json_escape(&entry.value),
                        };
                        self.reset_match();
                        self.decoded = None;
                        self.after_word = false;
                        self.escape = 0;
                        self.release(self.held.len(), &mut out);
                        out.push_str(&value);
                        continue;
                    }
                }
                if token.placeholder() {
                    return Err(if token.uppercase {
                        RestoreError::UnknownPlaceholder
                    } else {
                        RestoreError::MangledPlaceholder
                    });
                }
                if token.overflow {
                    self.plain("]", &mut out)?;
                } else {
                    self.plain(&token.spelling, &mut out)?;
                }
                continue;
            }
            if (fold_width(c).is_ascii_alphanumeric() || fold_width(c) == '_')
                && let Some(mut token) = self.token.take()
            {
                token.advance(c);
                if !token.overflow && token.spelling.len() + c.len_utf8() < self.table.limit {
                    token.spelling.push(c);
                } else {
                    if !token.overflow {
                        self.plain(&token.spelling, &mut out)?;
                        token.spelling.clear();
                        token.overflow = true;
                    }
                    self.plain(&c.to_string(), &mut out)?;
                }
                self.token = Some(token);
                continue;
            }
            // Advance only one opening bracket: malformed outer brackets never
            // hide a valid or malformed inner token.
            if let Some(token) = self.token.take() {
                self.plain(&token.spelling, &mut out)?;
            }
            if c == '[' {
                self.token = Some(Token::new());
            } else {
                self.plain(&c.to_string(), &mut out)?;
            }
        }
        Ok(out)
    }

    fn plain(&mut self, text: &str, out: &mut String) -> Result<(), RestoreError> {
        self.emit(text, false, out)
    }

    /// Append `text` to the output, checking for mangled names and releasing
    /// whatever can no longer be part of one.
    // Only a match wholly inside this exact literal/restoration event is exempt.
    // Its characters still participate in matches spanning either boundary.
    fn emit(&mut self, text: &str, literal: bool, out: &mut String) -> Result<(), RestoreError> {
        let mut inside = 0;
        for c in text.chars() {
            if self.held.len() + c.len_utf8() > HOLD_LIMIT {
                self.release(self.held.len(), out);
            }
            let position = self.released + self.held.len();
            self.held.push(c);
            let folded = match self.format {
                RestoreFormat::Text => fold_width(c),
                RestoreFormat::JsonString => match self.unescape(c) {
                    Some(c) => {
                        self.check_decoded(c, literal)?;
                        fold_width(c)
                    }
                    None => continue,
                },
            };
            let word = folded.is_ascii_alphanumeric();
            if word {
                inside += usize::from(literal);
                self.normalized.push(folded.to_ascii_uppercase());
                self.origins.push((!self.after_word).then_some(position));
                self.match_names(inside)?;
            } else if matches!(folded, '\n' | '\r') {
                self.reset_match();
            }
            self.after_word = word;
        }
        let ready = self.hold_from.map_or(self.held.len(), |position| {
            position.saturating_sub(self.released)
        });
        self.release(ready, out);
        Ok(())
    }

    fn reset_match(&mut self) {
        self.normalized.clear();
        self.origins.clear();
        self.hold_from = None;
    }

    /// The character the JSON text stands for: `None` while an escape is still
    /// incomplete. Of the short escapes only `\n` / `\r` matter (line breaks);
    /// the others, and half a surrogate pair, are mere separators.
    fn unescape(&mut self, c: char) -> Option<char> {
        let (escape, seen) = match (self.escape, c) {
            (0, '\\') => (5, None),
            // A quote ends one key or value; names never span two of them.
            (0, '"') => (0, Some('\n')),
            (0, _) => (0, Some(c)),
            (5, 'u') => {
                self.code = 0;
                (4, None)
            }
            (5, 'n' | 'r') => (0, Some('\n')),
            (5, _) => (0, Some(' ')),
            (left, _) => {
                self.code = self.code * 16 + c.to_digit(16).unwrap_or(0);
                let decoded = char::from_u32(self.code).unwrap_or(' ');
                (left - 1, (left == 1).then_some(decoded))
            }
        };
        self.escape = escape;
        seen
    }

    /// Judge a bracket token by its decoded characters, like `scan` does by the raw ones.
    fn check_decoded(&mut self, c: char, literal: bool) -> Result<(), RestoreError> {
        let token = self.decoded.take();
        if literal {
            return Ok(());
        }
        match (c, token) {
            ('[', _) => self.decoded = Some(Token::new()),
            (']', Some(token)) => {
                let known = !token.overflow
                    && self
                        .table
                        .literals
                        .contains(&format!("{}]", token.spelling));
                if token.placeholder() && !known {
                    return Err(if token.uppercase {
                        RestoreError::UnknownPlaceholder
                    } else {
                        RestoreError::MangledPlaceholder
                    });
                }
            }
            (c, Some(mut token))
                if fold_width(c).is_ascii_alphanumeric() || fold_width(c) == '_' =>
            {
                token.advance(c);
                if token.spelling.len() + c.len_utf8() < self.table.limit {
                    token.spelling.push(c);
                } else {
                    token.overflow = true;
                }
                self.decoded = Some(token);
            }
            _ => {}
        }
        Ok(())
    }

    /// Reject a completed name, else hold from the longest suffix that is still
    /// a proper prefix of one.
    fn match_names(&mut self, inside: usize) -> Result<(), RestoreError> {
        let excess = self.normalized.len().saturating_sub(self.table.max_name);
        self.normalized.drain(..excess);
        self.origins.drain(..excess);
        self.hold_from = None;
        for (start, &origin) in self.origins.iter().enumerate() {
            if origin.is_none() {
                continue;
            }
            let suffix = &self.normalized[start..];
            let names = &self.table.names;
            let at = names.partition_point(|name| name.as_str() < suffix);
            let complete = names.get(at).is_some_and(|name| name == suffix);
            if complete && suffix.len() > inside {
                return Err(RestoreError::MangledPlaceholder);
            }
            if self.hold_from.is_none()
                && names
                    .get(at + usize::from(complete))
                    .is_some_and(|name| name.starts_with(suffix))
            {
                self.hold_from = origin;
            }
        }
        Ok(())
    }

    fn release(&mut self, bytes: usize, out: &mut String) {
        out.extend(self.held.drain(..bytes));
        self.released += bytes;
    }

    pub fn finish(mut self) -> Result<String, RestoreError> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let mut tail = String::new();
        if let Some(token) = self.token.take() {
            self.plain(&token.spelling, &mut tail)?;
        }
        tail.push_str(&self.held);
        Ok(tail)
    }
}

/// Escape `value` for the inside of a JSON string literal, spelled as
/// `serde_json` does.
pub(super) fn json_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

fn fold_width(c: char) -> char {
    if ('\u{ff01}'..='\u{ff5e}').contains(&c) {
        char::from_u32(c as u32 - 0xfee0).unwrap_or(c)
    } else {
        c
    }
}

fn normalize(text: &str) -> String {
    text.chars()
        .map(fold_width)
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

// Uppercase indexed identifiers reserve the generic placeholder namespace.
// Lowercase prose identifiers remain ordinary, except actual entity kinds.
fn reserved_kind(kind: &str) -> bool {
    use idoris_contracts::inspect::FindingKind::*;
    [
        SemanticKind::Person,
        SemanticKind::Organization,
        SemanticKind::Address,
    ]
    .iter()
    .any(|&k| kind.eq_ignore_ascii_case(&EntityKind::Semantic(k).label()))
        || [
            CnResidentId,
            CnMobile,
            BankCard,
            CnUnifiedSocialCreditCode,
            CnLicensePlate,
            CnPassport,
            HkIdentityCard,
            HkMacauTravelPermit,
            EmailAddress,
            ApiKey,
            PrivateKey,
            HighEntropySecret,
            CredentialPath,
            InputLimitExceeded,
        ]
        .iter()
        .any(|k| kind.eq_ignore_ascii_case(k.as_str()))
}

/// The same bracket grammar used by restoration, advancing one `[` at a time.
/// Record all input literals (including ordinary lowercase indexed identifiers)
/// before minting names. Their shapes are allowed; names crossing their
/// boundaries still undergo mangling checks.
fn placeholder_tokens(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut token: Option<Token> = None;
    for c in text.chars() {
        if c == '[' {
            token = Some(Token::new());
        } else if let Some(mut current) = token.take() {
            if c == ']' {
                current.spelling.push(c);
                found.push(current.spelling);
            } else if fold_width(c).is_ascii_alphanumeric() || fold_width(c) == '_' {
                current.advance(c);
                current.spelling.push(c);
                token = Some(current);
            }
        }
    }
    found
}

fn utf16(units: &[u16]) -> Result<String, RedactError> {
    String::from_utf16(units).map_err(|_| RedactError::InvalidSpan)
}

#[cfg(test)]
mod scanner_bounds {
    use super::*;

    fn mobile_redaction(literals: &[&str]) -> Redaction {
        let entry = Entry {
            placeholder: "[CN_MOBILE_1]".into(),
            value: "value".into(),
            kind: EntityKind::Rule(idoris_contracts::inspect::FindingKind::CnMobile),
        };
        let literals = literals.iter().map(|&literal| literal.to_owned()).collect();
        Redaction::from_table_for_test(Arc::new(RestoreTable::new(vec![entry], literals)))
    }

    #[test]
    fn exemptions_belong_to_one_literal_event_only() {
        let r = mobile_redaction(&[
            "[cn_mobile_1]",
            "[ＣＮ＿ＭＯＢＩＬＥ＿１]",
            "[CN]",
            "[MOBILE]",
            "[1]",
            "[]",
        ]);
        for (text, accepted) in [
            ("[CN_MOBILE_1] [cn_mobile_1]", true),
            ("[CN_MOBILE_1] [ＣＮ＿ＭＯＢＩＬＥ＿１]", true),
            ("[CN_MOBILE_1] [CN][MOBILE][1]", false),
            ("[CN_MOBILE_1] CN_MOBILE_[1]", false),
            ("[CN_MOBILE_1] [CN_MOBILE_[]1]", false),
            ("[CN_MOBILE_1] cn_mobile_1", false),
            ("[CN_MOBILE_1] ＣＮ＿ＭＯＢＩＬＥ＿１", false),
            ("CN_MOBILE[CN_MOBILE_1]1", true),
        ] {
            super::super::redact_tests::assert_all_partitions(&r, text, accepted);
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn multibyte_continuations_respect_the_byte_limit_before_appending() {
        let r = mobile_redaction(&[]);
        // Leave 1 or 2 bytes before the limit, then append a 3-byte character.
        // All-fullwidth prefixes alone can land exactly on 64 and miss overshoot.
        for ascii_count in [61, 62] {
            let mut stream = r.stream();
            stream
                .push(&format!("[{}", "A".repeat(ascii_count)))
                .unwrap();
            stream.push("Ａ").unwrap();
            assert!(stream.token.as_ref().unwrap().spelling.len() <= stream.table.limit);
        }
        for prefix in ["[Ａ", "[ＰＥＲＳＯＮ＿"] {
            let mut stream = r.stream();
            stream.push("[CN_MOBILE_1]").unwrap();
            stream.push(prefix).unwrap();
            for _ in 0..80 {
                stream.push("Ａ").unwrap();
                assert!(stream.token.as_ref().unwrap().spelling.len() <= stream.table.limit);
            }
            assert!(stream.push("＿１]").is_err());
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn overflow_keeps_bounded_state_without_losing_the_final_shape() {
        let r = mobile_redaction(&[]);
        for prefix in ["[PERSON_", "[person_", "[A"] {
            let mut stream = r.stream();
            stream.push("[CN_MOBILE_1]").unwrap();
            stream.push(prefix).unwrap();
            for _ in 0..1_000 {
                stream.push("1111111111").unwrap();
                assert!(stream.token.as_ref().unwrap().spelling.len() <= stream.table.limit);
                assert!(stream.normalized.len() <= normalize("[CN_MOBILE_1]").len());
            }
            if prefix == "[A" {
                stream.push("_").unwrap();
            }
            assert!(stream.push("1]").is_err());
        }
    }
}
