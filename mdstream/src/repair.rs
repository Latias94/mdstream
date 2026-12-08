use std::{collections::HashMap, ops::Range};

/// How [`TailRepairOptions`] renders incomplete Markdown links (`[label](https://par`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum LinkRepairMode {
    /// Emit a `NodeKind::Link { destination: None, pending: true, .. }` node so hosts can style
    /// link text without exposing an activatable partial URL.
    #[default]
    PendingNode,
    /// Render only the visible link text without link markup until `)` arrives.
    TextOnly,
}

/// Opt-in configuration for non-destructive streaming tail repair.
///
/// Canonical `Document::source()` is never mutated, and repair is never applied on `finish()`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TailRepairOptions {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub inline_code: bool,
    pub block_math: bool,
    pub links: bool,
    pub link_mode: LinkRepairMode,
    pub images: bool,
    pub setext_headings: bool,
    pub incomplete_html_tags: bool,
}

impl Default for TailRepairOptions {
    fn default() -> Self {
        Self {
            bold: true,
            italic: true,
            strikethrough: true,
            inline_code: true,
            block_math: true,
            links: true,
            link_mode: LinkRepairMode::PendingNode,
            images: true,
            setext_headings: true,
            incomplete_html_tags: true,
        }
    }
}

/// Piecewise mapping from a byte range in [`RepairedTail::text`] back to canonical raw tail bytes.
///
/// Replacements map to the bytes they replace. Synthetic bytes map to a zero-width anchor
/// at the insertion point, or at the end of the raw tail when appended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMapSegment {
    pub repaired: Range<usize>,
    pub raw: Range<usize>,
}

/// Sentinel URL emitted internally for [`LinkRepairMode::PendingNode`] so the compiler can tag
/// incomplete links with `pending: true` and `destination: None`.
pub(crate) const PENDING_LINK_SENTINEL: &str = "mdstream:pending-link";
pub(crate) const PENDING_IMAGE_SENTINEL: &str = "mdstream:pending-image";

/// Result of running [`repair_markdown_tail`] on a provisional tail slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairedTail {
    pub text: String,
    pub raw_len: usize,
    pub segments: Vec<SourceMapSegment>,
}

impl RepairedTail {
    pub fn identity(raw: &str) -> Self {
        let len = raw.len();
        Self {
            text: raw.to_string(),
            raw_len: len,
            segments: vec![SourceMapSegment {
                repaired: 0..len,
                raw: 0..len,
            }],
        }
    }

    /// Map a byte offset in `self.text` back to a guaranteed valid UTF-8 char boundary in `raw`.
    pub fn map_offset(&self, raw: &str, repaired_offset: usize) -> usize {
        self.map_boundary(raw, repaired_offset, true)
    }

    /// Map a byte range in `self.text` back to a valid UTF-8 range inside `0..=raw.len()`.
    pub fn map_range(&self, raw: &str, range: Range<usize>) -> Range<usize> {
        let start = self.map_offset(raw, range.start);
        let end = if range.is_empty() {
            start
        } else {
            self.map_boundary(raw, range.end, false).max(start)
        };
        start..end
    }

    fn map_boundary(&self, raw: &str, offset: usize, prefer_right: bool) -> usize {
        // At an omission, a range's start belongs to the slice on its right and its end
        // belongs to the slice on its left.
        let index = self.segments.partition_point(|seg| {
            seg.repaired.end < offset
                || (prefer_right && seg.repaired.end == offset && offset < self.text.len())
        });
        let Some(seg) = self.segments.get(index) else {
            return raw.len();
        };
        let raw_offset = if seg.raw.len() == seg.repaired.len() {
            seg.raw.start + offset.saturating_sub(seg.repaired.start)
        } else if offset == seg.repaired.start {
            seg.raw.start
        } else {
            seg.raw.end
        };
        snap_char_boundary(raw, raw_offset)
    }

    fn append_segment(&mut self, text: &str, raw: Range<usize>) {
        if !text.is_empty() {
            let start = self.text.len();
            self.text.push_str(text);
            self.segments.push(SourceMapSegment {
                repaired: start..self.text.len(),
                raw,
            });
        }
    }
}

fn snap_char_boundary(s: &str, offset: usize) -> usize {
    let mut off = offset.min(s.len());
    while off > 0 && !s.is_char_boundary(off) {
        off -= 1;
    }
    off
}

/// Produce a non-destructive repaired copy of a provisional Markdown tail for live display.
///
/// Strictly respects CommonMark container-aware fenced code blocks and inline code spans so
/// literal code content is never modified.
pub fn repair_markdown_tail(raw_tail: &str, options: &TailRepairOptions) -> RepairedTail {
    if !(options.bold
        || options.italic
        || options.strikethrough
        || options.inline_code
        || options.block_math
        || options.links
        || options.images
        || options.setext_headings
        || options.incomplete_html_tags)
    {
        return RepairedTail::identity(raw_tail);
    }

    let mut containers = Vec::new();
    let mut fence: Option<Fence> = None;
    let mut html_block: Option<HtmlBlock> = None;
    let mut inline = InlineScan::default();
    let mut paragraph = false;
    let mut keep_end = raw_tail.len();
    let mut remaining = raw_tail;

    while !remaining.is_empty() {
        let start = raw_tail.len() - remaining.len();
        let line_len = remaining.find(['\n', '\r']).unwrap_or(remaining.len());
        let (line, ending) = remaining.split_at(line_len);
        remaining = ending
            .strip_prefix("\r\n")
            .or_else(|| ending.strip_prefix(['\n', '\r']))
            .unwrap_or(ending);

        let mut prefix = LinePrefix::new(line);
        let kept = containers
            .iter()
            .take_while(|&&container| prefix.continue_in(container))
            .count();
        let same_container = kept == containers.len();
        let (mut indent, mut content) = prefix.content();

        if let Some(open) = fence {
            if same_container {
                if indent < 4 && open.closes(content) {
                    fence = None;
                }
                continue;
            }
            // A fence ends implicitly with its enclosing container.
            fence = None;
        }
        if let Some(block) = &mut html_block {
            let blank = block.end == HtmlBlockEnd::BlankLine && content.is_empty();
            if same_container && !blank {
                if block.end.closes(content) {
                    html_block = None;
                } else if html_name(content).is_some() {
                    block.last_tag = Some(start + line.len() - content.len());
                }
                continue;
            }
            html_block = None;
        }

        if paragraph && same_container && indent < 4 && is_setext(content) && !inline.in_math() {
            if options.setext_headings && ending.is_empty() {
                let before_line = &raw_tail[..start];
                keep_end = before_line
                    .strip_suffix("\r\n")
                    .or_else(|| before_line.strip_suffix(['\n', '\r']))
                    .unwrap_or(before_line)
                    .len();
                break;
            }
            inline.break_paragraph();
            paragraph = false;
            continue;
        }

        // A lazy paragraph continuation can omit a container prefix. A new block cannot.
        let interrupts = indent < 4
            && (interrupts_paragraph(content, same_container, inline.in_math())
                || HtmlBlockEnd::opening(content, false).is_some());
        if inline.in_math() && !same_container {
            inline.literal = Literal::None;
            paragraph = false;
        }
        if !paragraph || interrupts || content.is_empty() {
            inline.break_paragraph();
            containers.truncate(kept);
            while let Some(container) = prefix.open_container() {
                if matches!(container, Container::Footnote)
                    && matches!(containers.last(), Some(Container::Footnote))
                {
                    containers.pop();
                }
                containers.push(container);
            }
            (indent, content) = prefix.content();

            if indent >= 4 || content.is_empty() || is_thematic_break(content) {
                paragraph = false;
                continue;
            }
            if let Some(open) = Fence::opening(content) {
                fence = Some(open);
                inline.literal = Literal::None;
                paragraph = false;
                continue;
            }
            if let Some(end) = HtmlBlockEnd::opening(content, true) {
                if !end.closes(content) {
                    let last_tag = html_name(content).map(|_| start + line.len() - content.len());
                    html_block = Some(HtmlBlock { end, last_tag });
                }
                paragraph = false;
                continue;
            }
        }

        let heading_len = atx_marker_len(content);
        let start = start + line.len() - content.len() + heading_len;
        let end = start + content.len() - heading_len;
        let was_in_math = inline.in_math();
        inline.scan(raw_tail, start..end, !ending.is_empty());
        paragraph = heading_len == 0 && (!was_in_math || inline.in_math());
        if heading_len != 0 && !ending.is_empty() {
            inline.break_paragraph();
        }
    }

    if fence.is_some() {
        return RepairedTail::identity(raw_tail);
    }
    if !inline.in_math() {
        keep_end = html_block
            .and_then(|block| block.last_tag)
            .filter(|&start| {
                can_strip_incomplete_html(raw_tail, start, options)
                    && !HtmlTag::new(start).has_terminator(&raw_tail[start..])
            })
            .unwrap_or(keep_end);
    }
    inline.repair(raw_tail, keep_end, &containers, options)
}

const HORIZONTAL_SPACE: [char; 2] = [' ', '\t'];

fn is_horizontal_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn run_len(bytes: &[u8], marker: u8) -> usize {
    bytes.iter().take_while(|&&byte| byte == marker).count()
}

#[derive(Clone, Copy)]
struct Fence {
    marker: u8,
    len: usize,
}

impl Fence {
    fn opening(line: &str) -> Option<Self> {
        let marker @ (b'`' | b'~') = *line.as_bytes().first()? else {
            return None;
        };
        let len = run_len(line.as_bytes(), marker);
        (len >= 3 && (marker == b'~' || !line[len..].contains('`'))).then_some(Self { marker, len })
    }

    fn closes(self, line: &str) -> bool {
        let len = run_len(line.as_bytes(), self.marker);
        len >= self.len && line[len..].trim_end_matches(HORIZONTAL_SPACE).is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HtmlBlockEnd {
    BlankLine,
    Token(&'static str),
}

struct HtmlBlock {
    end: HtmlBlockEnd,
    last_tag: Option<usize>,
}

impl HtmlBlockEnd {
    fn opening(line: &str, at_block_start: bool) -> Option<Self> {
        if let Some(end) = html_markup_end(line) {
            return Some(Self::Token(end));
        }
        let (name, rest) = html_name(line)?;
        let next = rest.as_bytes().first().copied();
        if !line.starts_with("</") && next.is_none_or(|b| b == b'>' || is_horizontal_space(b)) {
            for (tag, end) in [
                ("pre", "</pre>"),
                ("script", "</script>"),
                ("style", "</style>"),
                ("textarea", "</textarea>"),
            ] {
                if name.eq_ignore_ascii_case(tag) {
                    return Some(Self::Token(end));
                }
            }
        }
        let block_tag = (next.is_none_or(|b| b == b'>' || is_horizontal_space(b))
            || rest.starts_with("/>"))
            && HTML_BLOCK_TAGS
                .split_ascii_whitespace()
                .any(|tag| name.eq_ignore_ascii_case(tag));
        let standalone_tag = at_block_start
            && complete_tag_rest(rest, line.starts_with("</"))
                .is_some_and(|tail| tail.trim_matches(HORIZONTAL_SPACE).is_empty());
        (block_tag || standalone_tag).then_some(Self::BlankLine)
    }

    fn closes(self, line: &str) -> bool {
        match self {
            Self::BlankLine => false,
            Self::Token(end) => line
                .as_bytes()
                .windows(end.len())
                .any(|bytes| bytes.eq_ignore_ascii_case(end.as_bytes())),
        }
    }
}

const HTML_BLOCK_TAGS: &str = "address article aside base basefont blockquote body caption center
    col colgroup dd details dialog dir div dl dt fieldset figcaption figure footer form frame
    frameset h1 h2 h3 h4 h5 h6 head header hr html iframe legend li link main menu menuitem nav
    noframes ol optgroup option p param search section summary table tbody td tfoot th thead
    title tr track ul";

fn html_markup_end(line: &str) -> Option<&'static str> {
    if line.starts_with("<!--") {
        Some("-->")
    } else if line.starts_with("<?") {
        Some("?>")
    } else if line.starts_with("<![CDATA[") {
        Some("]]>")
    } else if line
        .strip_prefix("<!")
        .is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_alphabetic))
    {
        Some(">")
    } else {
        None
    }
}

fn html_name(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('<')?;
    let name = rest.strip_prefix('/').unwrap_or(rest);
    if !name.as_bytes().first()?.is_ascii_alphabetic() {
        return None;
    }
    let len = name
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .count();
    Some(name.split_at(len))
}

fn complete_tag_rest(mut rest: &str, closing: bool) -> Option<&str> {
    if closing {
        return rest.trim_start_matches(HORIZONTAL_SPACE).strip_prefix('>');
    }
    loop {
        let text = rest.trim_start_matches(HORIZONTAL_SPACE);
        if let Some(tail) = text.strip_prefix('>').or_else(|| text.strip_prefix("/>")) {
            return Some(tail);
        }
        if text.len() == rest.len()
            || !text
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b':'))
        {
            return None;
        }
        let name_len = text
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-'))
            .count();
        rest = &text[name_len..];
        if let Some(value) = rest.trim_start_matches(HORIZONTAL_SPACE).strip_prefix('=') {
            let value = value.trim_start_matches(HORIZONTAL_SPACE);
            if let Some(quote @ ('\'' | '"')) = value.chars().next() {
                let end = value[1..].find(quote)? + 2;
                rest = &value[end..];
            } else {
                let end = value
                    .find([' ', '\t', '"', '\'', '=', '<', '>', '`'])
                    .unwrap_or(value.len());
                if end == 0 {
                    return None;
                }
                rest = &value[end..];
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Container {
    Quote,
    List(usize),
    Footnote,
}

#[derive(Clone, Copy)]
struct LinePrefix<'a> {
    rest: &'a str,
    column: usize,
    tab_spaces: usize,
}

impl<'a> LinePrefix<'a> {
    fn new(rest: &'a str) -> Self {
        Self {
            rest,
            column: 0,
            tab_spaces: 0,
        }
    }

    fn spaces(&mut self, limit: usize) -> usize {
        let start = self.column;
        while self.column - start < limit {
            if self.tab_spaces == 0 {
                self.tab_spaces = match self.rest.as_bytes().first() {
                    Some(b' ') => 1,
                    Some(b'\t') => 4 - self.column % 4,
                    _ => break,
                };
                self.rest = &self.rest[1..];
            }
            let used = self.tab_spaces.min(limit - (self.column - start));
            self.column += used;
            self.tab_spaces -= used;
        }
        self.column - start
    }

    fn marker(&mut self, len: usize) {
        self.rest = &self.rest[len..];
        self.column += len;
    }

    fn quote(&mut self) -> bool {
        if self.rest.starts_with('>') {
            self.marker(1);
            self.spaces(1);
            true
        } else {
            false
        }
    }

    fn continue_in(&mut self, container: Container) -> bool {
        let mut next = *self;
        let matched = match container {
            Container::Quote => next.spaces(4) < 4 && next.quote(),
            Container::List(indent) => next.spaces(indent) == indent || next.rest.is_empty(),
            Container::Footnote => next.spaces(4) == 4 || next.rest.is_empty(),
        };
        if matched {
            *self = next;
        }
        matched
    }

    fn open_container(&mut self) -> Option<Container> {
        let mut next = *self;
        let indent = next.spaces(4);
        if indent == 4 {
            return None;
        }
        if next.quote() {
            *self = next;
            return Some(Container::Quote);
        }
        if let Some(marker_len) = footnote_marker_len(next.rest) {
            // The parser starts a fresh line prefix after the definition marker and padding.
            *self = Self::new(next.rest[marker_len..].trim_start_matches(HORIZONTAL_SPACE));
            return Some(Container::Footnote);
        }
        let (marker_len, _) = list_marker(next.rest)?;
        if is_thematic_break(next.rest) {
            return None;
        }
        next.marker(marker_len);
        let mut after_marker = next;
        let padding = after_marker.spaces(5);
        let padding = if padding == 5 || after_marker.rest.is_empty() {
            next.spaces(1);
            1
        } else {
            next = after_marker;
            padding
        };
        *self = next;
        Some(Container::List(indent + marker_len + padding))
    }

    fn content(mut self) -> (usize, &'a str) {
        let indent = self.spaces(4);
        (indent, self.rest.trim_start_matches(HORIZONTAL_SPACE))
    }
}

fn footnote_marker_len(line: &str) -> Option<usize> {
    let label = line.strip_prefix("[^")?;
    let mut chars = label.char_indices().peekable();
    let mut has_content = false;
    while let Some((index, ch)) = chars.next() {
        match ch {
            '[' => return None,
            ']' => {
                return (has_content && label.as_bytes().get(index + 1) == Some(&b':'))
                    .then_some(index + 4);
            }
            '\\' if chars
                .peek()
                .is_some_and(|(_, ch)| ch.is_ascii_punctuation()) =>
            {
                chars.next();
                has_content = true;
            }
            _ => has_content |= !ch.is_ascii_whitespace(),
        }
    }
    None
}

// The bool indicates whether the marker can interrupt an existing paragraph.
fn list_marker(line: &str) -> Option<(usize, bool)> {
    let bytes = line.as_bytes();
    let (len, can_interrupt) = match bytes.first()? {
        b'-' | b'+' | b'*' => (1, true),
        b'0'..=b'9' => {
            let digits = bytes
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .take(10)
                .count();
            if digits > 9 || !matches!(bytes.get(digits), Some(b'.' | b')')) {
                return None;
            }
            let one = bytes[..digits]
                .strip_suffix(b"1")
                .is_some_and(|prefix| prefix.iter().all(|&byte| byte == b'0'));
            (digits + 1, one)
        }
        _ => return None,
    };
    if bytes
        .get(len)
        .is_some_and(|&byte| !is_horizontal_space(byte))
    {
        return None;
    }
    Some((
        len,
        can_interrupt && !line[len..].trim_start_matches(HORIZONTAL_SPACE).is_empty(),
    ))
}

fn atx_marker_len(line: &str) -> usize {
    let bytes = line.as_bytes();
    let count = run_len(bytes, b'#');
    if (1..=6).contains(&count) && bytes.get(count).is_none_or(|&b| is_horizontal_space(b)) {
        count
    } else {
        0
    }
}

fn is_thematic_break(line: &str) -> bool {
    let Some(&marker @ (b'-' | b'*' | b'_')) = line.as_bytes().first() else {
        return false;
    };
    let mut count = 0;
    for byte in line.bytes().filter(|&byte| !is_horizontal_space(byte)) {
        if byte != marker {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn is_setext(line: &str) -> bool {
    let Some(&marker @ (b'-' | b'=')) = line.as_bytes().first() else {
        return false;
    };
    line.trim_end_matches(HORIZONTAL_SPACE)
        .bytes()
        .all(|byte| byte == marker)
}

fn interrupts_paragraph(line: &str, same_container: bool, in_math: bool) -> bool {
    line.starts_with('>')
        || atx_marker_len(line) != 0
        || Fence::opening(line).is_some()
        || (!in_math && is_thematic_break(line))
        || footnote_marker_len(line).is_some()
        || list_marker(line).is_some_and(|(_, can_interrupt)| !same_container || can_interrupt)
}

#[derive(Default)]
struct InlineScan {
    literal: Literal,
    brackets: Vec<Bracket>,
    delimiters: Vec<Delimiter>,
    first_hidden_backtick: Option<usize>,
}

#[derive(Default)]
enum Literal {
    #[default]
    None,
    Code {
        start: usize,
        len: usize,
    },
    Math {
        start: usize,
    },
    Html(HtmlTag),
    Destination(Destination),
}

struct Bracket {
    start: usize,
    image: bool,
    delimiter_count: usize,
}

struct Destination {
    parens: usize,
    label: Range<usize>,
    bracket: Bracket,
    first: bool,
    after_space: bool,
    quoted_end: Option<u8>,
}

impl Destination {
    fn consume(&mut self, byte: u8, escaped: bool) -> bool {
        if escaped {
            self.first = false;
            self.after_space = false;
        } else if let Some(end) = self.quoted_end {
            if byte == end {
                self.quoted_end = None;
            }
        } else {
            match byte {
                b'<' if self.first => self.quoted_end = Some(b'>'),
                b'"' | b'\'' if self.after_space && self.parens == 1 => {
                    self.quoted_end = Some(byte)
                }
                b'(' => self.parens += 1,
                b')' => self.parens -= 1,
                _ => {}
            }
            self.after_space = is_horizontal_space(byte);
            self.first &= self.after_space;
        }
        self.parens == 0
    }
}

struct HtmlTag {
    start: usize,
    quote: Option<u8>,
    after_equals: bool,
}

impl HtmlTag {
    fn new(start: usize) -> Self {
        Self {
            start,
            quote: None,
            after_equals: false,
        }
    }

    fn consume(&mut self, byte: u8) -> bool {
        if let Some(quote) = self.quote {
            if byte == quote {
                self.quote = None;
            }
        } else {
            match byte {
                b'>' => return true,
                b'"' | b'\'' if self.after_equals => self.quote = Some(byte),
                _ => {}
            }
            if !is_horizontal_space(byte) {
                self.after_equals = byte == b'=';
            }
        }
        false
    }

    fn has_terminator(mut self, raw: &str) -> bool {
        raw.bytes()
            .filter(|byte| !matches!(byte, b'\r' | b'\n'))
            .any(|byte| self.consume(byte))
    }
}

struct Delimiter {
    marker: u8,
    len: usize,
    original_len: usize,
    end: usize,
    can_close: bool,
}

impl InlineScan {
    fn in_math(&self) -> bool {
        matches!(self.literal, Literal::Math { .. })
    }

    fn break_paragraph(&mut self) {
        self.brackets.clear();
        self.delimiters.clear();
        if let Literal::Code { start, .. } = self.literal {
            self.first_hidden_backtick.get_or_insert(start);
        }
        if !self.in_math() {
            self.literal = Literal::None;
        }
    }

    fn scan(&mut self, raw: &str, line: Range<usize>, ends_with_break: bool) {
        let bytes = raw.as_bytes();
        let mut i = line.start;
        while i < line.end {
            let rest = &bytes[i..line.end];
            let byte = rest[0];
            let escaped = byte == b'\\' && rest.get(1).is_some_and(u8::is_ascii_punctuation);
            let advance = 1 + usize::from(escaped);
            if byte == b'`' && matches!(self.literal, Literal::Html(_) | Literal::Destination(_)) {
                self.first_hidden_backtick.get_or_insert(i);
            }
            match &mut self.literal {
                Literal::Code { len, .. } => {
                    if byte == b'`' {
                        let ticks = run_len(rest, byte);
                        if ticks == *len {
                            self.literal = Literal::None;
                        }
                        i += ticks;
                    } else {
                        i += 1;
                    }
                }
                Literal::Math { .. } => {
                    if rest.starts_with(b"$$") {
                        self.literal = Literal::None;
                        i += 2;
                    } else {
                        i += advance;
                    }
                }
                Literal::Html(tag) => {
                    if tag.quote.is_none() && byte == b'<' {
                        self.literal = Literal::None;
                        continue;
                    }
                    if tag.consume(byte) {
                        self.literal = Literal::None;
                    }
                    i += 1;
                }
                Literal::Destination(destination) => {
                    if destination.consume(byte, escaped) {
                        self.delimiters
                            .truncate(destination.bracket.delimiter_count);
                        self.literal = Literal::None;
                    }
                    i += advance;
                }
                Literal::None if escaped => i += advance,
                Literal::None => match byte {
                    b'`' => {
                        let len = run_len(rest, byte);
                        self.literal = Literal::Code { start: i, len };
                        i += len;
                    }
                    b'$' if rest.starts_with(b"$$") => {
                        self.literal = Literal::Math { start: i };
                        i += 2;
                    }
                    b'<' if html_name(&raw[i..line.end]).is_some() => {
                        self.literal = Literal::Html(HtmlTag::new(i));
                        i += 1;
                    }
                    b'[' | b'!' if byte == b'[' || rest.starts_with(b"![") => {
                        let image = byte == b'!';
                        i += usize::from(image);
                        self.brackets.push(Bracket {
                            start: i,
                            image,
                            delimiter_count: self.delimiters.len(),
                        });
                        i += 1;
                    }
                    b']' => {
                        if let Some(bracket) = self.brackets.pop() {
                            if rest.starts_with(b"](") {
                                self.literal = Literal::Destination(Destination {
                                    parens: 1,
                                    label: bracket.start + 1..i,
                                    bracket,
                                    first: true,
                                    after_space: false,
                                    quoted_end: None,
                                });
                                i += 1;
                            }
                        }
                        i += 1;
                    }
                    b'*' | b'_' | b'~' => {
                        let len = run_len(rest, byte);
                        if byte != b'~' || len == 2 {
                            self.delimiter(raw, i, len, byte);
                        }
                        i += len;
                    }
                    _ => i += 1,
                },
            }
        }
        if ends_with_break {
            if let Literal::Destination(destination) = &mut self.literal {
                destination.after_space = true;
            }
        }
    }

    fn delimiter(&mut self, raw: &str, start: usize, len: usize, marker: u8) {
        let end = start + len;
        let before = raw[..start].chars().next_back();
        let after = raw[end..].chars().next();
        let left_space = before.is_none_or(char::is_whitespace);
        let right_space = after.is_none_or(char::is_whitespace);
        let left_punct = before.is_some_and(|c| c.is_ascii_punctuation());
        let right_punct = after.is_some_and(|c| c.is_ascii_punctuation());
        let left_flanking = !right_space && (!right_punct || left_space || left_punct);
        let right_flanking = !left_space && (!left_punct || right_space || right_punct);
        let can_open = left_flanking && (marker != b'_' || !right_flanking || left_punct);
        let can_close = right_flanking && (marker != b'_' || !left_flanking || right_punct);

        let mut remaining = len;
        if can_close {
            let floor = self
                .brackets
                .last()
                .map_or(0, |bracket| bracket.delimiter_count);
            while remaining > 0 {
                let Some(index) = self.delimiters[floor..].iter().rposition(|open| {
                    // When either run can both open and close, a multiple-of-three sum
                    // requires both lengths to be multiples of three.
                    open.marker == marker
                        && (marker == b'~'
                            || !(open.can_close || can_open)
                            || (open.original_len + len) % 3 != 0
                            || (open.original_len % 3 == 0 && len % 3 == 0))
                }) else {
                    break;
                };
                let index = floor + index;
                self.delimiters.truncate(index + 1);
                let open = &mut self.delimiters[index];
                let used = remaining.min(open.len);
                open.len -= used;
                remaining -= used;
                if open.len == 0 {
                    self.delimiters.pop();
                }
            }
        }
        if can_open && remaining > 0 {
            self.delimiters.push(Delimiter {
                marker,
                len: remaining,
                original_len: len,
                end,
                can_close,
            });
        }
    }

    fn repair(
        mut self,
        raw: &str,
        end: usize,
        containers: &[Container],
        options: &TailRepairOptions,
    ) -> RepairedTail {
        let visible = &raw[..end];
        let mut edit = TailEdit::Keep(end);
        let mut suffix = String::new();
        match self.literal {
            Literal::Math { start } => {
                let body = &visible[start + 2..];
                if options.block_math && !code_span_overlaps(body, 0..body.len()) {
                    if !raw.ends_with(['\n', '\r']) {
                        suffix.push('\n');
                    }
                    append_container_prefix(&mut suffix, containers);
                    suffix.push_str("$$");
                }
                self.delimiters.clear();
            }
            Literal::Code { start, len } => {
                let body = &raw[start + len..end];
                let hidden_opener = self.first_hidden_backtick.is_some_and(|tick| tick < start)
                    && code_span_overlaps(visible, start..start + len);
                if options.inline_code && !hidden_opener && !code_span_overlaps(body, 0..body.len())
                {
                    if visible.ends_with('`') {
                        suffix.push(' ');
                    } else if len >= 3 && visible.ends_with(['\n', '\r']) {
                        // Keep a line-start run of three or more ticks in the paragraph.
                        append_container_prefix(&mut suffix, containers);
                        suffix.push_str("    ");
                    }
                    suffix.extend(std::iter::repeat_n('`', len));
                } else {
                    self.delimiters.clear();
                }
            }
            Literal::Html(tag) => {
                if can_strip_incomplete_html(visible, tag.start, options) {
                    edit = TailEdit::Keep(tag.start);
                } else {
                    self.delimiters.clear();
                }
            }
            Literal::Destination(destination) => {
                let start = destination.label.end + 1;
                let bracket = destination.bracket.start;
                let image = destination.bracket.image;
                let text_only = !image && options.link_mode == LinkRepairMode::TextOnly;
                let enabled = if image { options.images } else { options.links };
                let bracket_may_be_code = text_only
                    && self
                        .first_hidden_backtick
                        .is_some_and(|tick| tick < bracket)
                    && code_span_overlaps(visible, bracket..bracket + 1);
                let can_repair =
                    enabled && !bracket_may_be_code && !code_span_overlaps(visible, start..end);
                if can_repair && text_only {
                    edit = TailEdit::Label(destination.label);
                } else {
                    self.delimiters
                        .truncate(destination.bracket.delimiter_count);
                    if can_repair {
                        let sentinel = if image {
                            PENDING_IMAGE_SENTINEL
                        } else {
                            PENDING_LINK_SENTINEL
                        };
                        edit = TailEdit::Pending(start..end, sentinel);
                    }
                }
            }
            Literal::None => {}
        }

        let has_literal_closer = !suffix.is_empty();
        let content_end = edit.content_end();
        for delimiter in self.delimiters.iter().rev().filter(|d| d.end < content_end) {
            let count = match delimiter.marker {
                b'~' => 2 * usize::from(options.strikethrough),
                _ => {
                    delimiter.len / 2 * 2 * usize::from(options.bold)
                        + delimiter.len % 2 * usize::from(options.italic)
                }
            };
            suffix.extend(std::iter::repeat_n(char::from(delimiter.marker), count));
        }
        edit.apply(raw, suffix, has_literal_closer)
    }
}

fn append_container_prefix(text: &mut String, containers: &[Container]) {
    for container in containers {
        match *container {
            Container::Quote => text.push_str("> "),
            Container::List(indent) => text.extend(std::iter::repeat_n(' ', indent)),
            Container::Footnote => text.push_str("    "),
        }
    }
}

fn can_strip_incomplete_html(raw: &str, start: usize, options: &TailRepairOptions) -> bool {
    options.incomplete_html_tags && !code_span_overlaps(raw, start..raw.len())
}

// Unfinished or malformed markup can expose its bytes as ordinary Markdown. Check for a matching
// run even when its opener was hidden by one of the provisional literals in the inline scan.
fn code_span_overlaps(raw: &str, range: Range<usize>) -> bool {
    if range.is_empty() || !raw[range.start..].contains('`') {
        return false;
    }
    let mut openings = HashMap::new();
    let mut cursor = 0;
    while let Some(offset) = raw[cursor..].find('`') {
        let start = cursor + offset;
        let len = run_len(&raw.as_bytes()[start..], b'`');
        cursor = start + len;
        if cursor > range.start && openings.get(&len).is_some_and(|&open| open < range.end) {
            return true;
        }
        let escaped = usize::from(ends_with_escape(&raw[..start]));
        if len > escaped {
            openings.entry(len - escaped).or_insert(start + escaped);
        }
    }
    false
}

fn ends_with_escape(text: &str) -> bool {
    text.bytes().rev().take_while(|&byte| byte == b'\\').count() % 2 != 0
}

enum TailEdit {
    Keep(usize),
    Label(Range<usize>),
    Pending(Range<usize>, &'static str),
}

impl TailEdit {
    fn content_end(&self) -> usize {
        match self {
            Self::Keep(end) => *end,
            Self::Label(range) | Self::Pending(range, _) => range.end,
        }
    }

    fn apply(self, raw: &str, mut suffix: String, has_literal_closer: bool) -> RepairedTail {
        let raw_len = raw.len();
        if matches!(self, Self::Keep(end) if end == raw_len) && suffix.is_empty() {
            return RepairedTail::identity(raw);
        }
        let mut repaired = RepairedTail {
            text: String::new(),
            raw_len,
            segments: Vec::new(),
        };
        let preserved = match self {
            Self::Keep(end) => 0..end,
            Self::Label(label) => {
                let prefix = label.start - 1;
                repaired.append_segment(&raw[..prefix], 0..prefix);
                label
            }
            Self::Pending(destination, sentinel) => {
                repaired.append_segment(&raw[..destination.start], 0..destination.start);
                repaired.append_segment(&format!("({sentinel})"), destination);
                raw_len..raw_len
            }
        };
        let start = preserved.start;
        let end = preserved.end;
        let emphasis_only = !has_literal_closer && !suffix.is_empty();
        let insert_at = if emphasis_only {
            start + raw[preserved].trim_end_matches(HORIZONTAL_SPACE).len()
        } else {
            end
        };
        repaired.append_segment(&raw[start..insert_at], start..insert_at);
        if emphasis_only && ends_with_escape(&repaired.text) {
            suffix.insert(0, '\\');
        }
        let anchor = if insert_at < end { insert_at } else { raw_len };
        repaired.append_segment(&suffix, anchor..anchor);
        repaired.append_segment(&raw[insert_at..end], insert_at..end);
        repaired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_repairs(cases: &[(&str, &str)]) {
        for &(raw, expected) in cases {
            let repaired = repair_markdown_tail(raw, &TailRepairOptions::default());
            assert_eq!(repaired.text, expected, "{raw:?}");
        }
    }

    fn disabled_options() -> TailRepairOptions {
        TailRepairOptions {
            bold: false,
            italic: false,
            strikethrough: false,
            inline_code: false,
            block_math: false,
            links: false,
            link_mode: LinkRepairMode::PendingNode,
            images: false,
            setext_headings: false,
            incomplete_html_tags: false,
        }
    }

    #[test]
    fn repairs_inline_formatting_in_reverse_order() {
        assert_repairs(&[
            ("**hello", "**hello**"),
            ("*hello", "*hello*"),
            ("_hello", "_hello_"),
            ("__hello", "__hello__"),
            ("***hello", "***hello***"),
            ("**hello *world", "**hello *world***"),
            ("_hello **world", "_hello **world**_"),
            ("~~gone", "~~gone~~"),
            ("**done**, then *open", "**done**, then *open*"),
            ("**bold *done* text", "**bold *done* text**"),
            ("***bold and italic**", "***bold and italic***"),
            ("**bold\\", "**bold\\\\**"),
            (
                "foo_bar a_b_c snake__case 中文_单词",
                "foo_bar a_b_c snake__case 中文_单词",
            ),
            ("**", "**"),
            ("* ", "* "),
            ("2 * ", "2 * "),
            (
                r"\*literal \_underscore \~tilde",
                r"\*literal \_underscore \~tilde",
            ),
            ("**first\n\n*second", "**first\n\n*second*"),
            ("- **first\n- *second", "- **first\n- *second*"),
            ("**first\n# *second", "**first\n# *second*"),
            ("# *done\n", "# *done\n"),
        ]);
    }

    #[test]
    fn inserts_formatting_closers_before_trailing_horizontal_space() {
        use pulldown_cmark::{Event, Parser, Tag};

        assert_repairs(&[
            ("**hello ", "**hello** "),
            ("_hello\t", "_hello_\t"),
            ("~~hello \t", "~~hello~~ \t"),
            ("**hello\\ ", "**hello\\\\** "),
        ]);

        let raw = "**你好 \t";
        let end = "**你好".len();
        let repaired = repair_markdown_tail(raw, &TailRepairOptions::default());
        assert_eq!(repaired.text, "**你好** \t");
        assert!(
            Parser::new(&repaired.text).any(|event| matches!(event, Event::Start(Tag::Strong)))
        );
        assert_eq!(
            repaired.segments,
            [
                SourceMapSegment {
                    repaired: 0..end,
                    raw: 0..end,
                },
                SourceMapSegment {
                    repaired: end..end + 2,
                    raw: end..end,
                },
                SourceMapSegment {
                    repaired: end + 2..repaired.text.len(),
                    raw: end..raw.len(),
                },
            ]
        );
        assert_eq!(repaired.map_range(raw, end..end + 2), end..end);
        assert_eq!(
            repaired.map_range(raw, end + 2..repaired.text.len()),
            end..raw.len()
        );
    }

    #[test]
    fn repairs_unclosed_code_and_protects_closed_spans() {
        assert_repairs(&[
            ("`code", "`code`"),
            ("``code", "``code``"),
            ("``code`", "``code` ``"),
            ("`code ", "`code `"),
            ("text ```code\n", "text ```code\n    ```"),
            ("> - text ```code\n", "> - text ```code\n>       ```"),
            ("`not closed ``actual code``", "`not closed ``actual code``"),
            ("`**code", "`**code`"),
            ("**`code", "**`code`**"),
            ("`incomplete\n\n**text", "`incomplete\n\n**text**"),
            (
                "`**[label](url <span $$` *live",
                "`**[label](url <span $$` *live*",
            ),
            (
                "> `**code\n> $$ <tag` *live",
                "> `**code\n> $$ <tag` *live*",
            ),
            ("`code\n---", "`code`"),
            (r"\`literal **live", r"\`literal **live**"),
        ]);
    }

    #[test]
    fn display_math_is_opaque_until_its_closer() {
        assert_repairs(&[
            ("$$\nx + y", "$$\nx + y\n$$"),
            ("$$\n**x [y](z <tag\n", "$$\n**x [y](z <tag\n$$"),
            ("$$\nx\n---", "$$\nx\n---\n$$"),
            ("$$\n**x <tag\n$$ *live", "$$\n**x <tag\n$$ *live*"),
            ("$$\nx\n---\n$$ *live", "$$\nx\n---\n$$ *live*"),
            ("> - $$\n>   x + y", "> - $$\n>   x + y\n>   $$"),
            (r"\$$ **live", r"\$$ **live**"),
        ]);
    }

    #[test]
    fn repairs_only_started_link_and_image_destinations() {
        assert_repairs(&[
            ("[docs](https://ex", "[docs](mdstream:pending-link)"),
            ("[docs](", "[docs](mdstream:pending-link)"),
            ("[docs](https://ex/a(b)", "[docs](mdstream:pending-link)"),
            (r"[docs](https://ex/a\)", "[docs](mdstream:pending-link)"),
            ("[docs](https://ex/a(b))", "[docs](https://ex/a(b))"),
            (
                "[a [nested] label](url",
                "[a [nested] label](mdstream:pending-link)",
            ),
            ("[a `]` label](url", "[a `]` label](mdstream:pending-link)"),
            ("**[docs](url", "**[docs](mdstream:pending-link)**"),
            ("![logo](https://ex", "![logo](mdstream:pending-image)"),
            ("![**logo](", "![**logo](mdstream:pending-image)"),
            ("![logo](", "![logo](mdstream:pending-image)"),
            ("[label", "[label"),
            ("[x]", "[x]"),
            ("!(url", "!(url"),
            (r"\[label](url", r"\[label](url"),
            (r"\![label](url", r"\![label](mdstream:pending-link)"),
            ("[docs](url\n\n*live", "[docs](url\n\n*live*"),
            (
                "text <span `code> [docs](url`",
                "text <span `code> [docs](url`",
            ),
            (
                "text [old](invalid `code) [docs](url`",
                "text [old](invalid `code) [docs](url`",
            ),
            ("[docs](`actual code`", "[docs](`actual code`"),
        ]);

        let options = TailRepairOptions {
            link_mode: LinkRepairMode::TextOnly,
            ..TailRepairOptions::default()
        };
        let repaired = repair_markdown_tail("[docs](https://ex", &options);
        assert_eq!(repaired.text, "docs");
        assert_eq!(repaired.map_range("[docs](https://ex", 0..4), 1..5);
        let repaired = repair_markdown_tail("**[*docs](https://ex", &options);
        assert_eq!(repaired.text, "***docs***");
        let raw = "text <span `code> [docs` label](url";
        assert_eq!(
            repair_markdown_tail(raw, &options),
            RepairedTail::identity(raw)
        );
    }

    #[test]
    fn suppresses_only_provisional_setext_lines_and_html_openers() {
        assert_repairs(&[
            ("paragraph\n-", "paragraph"),
            ("paragraph\n---", "paragraph"),
            ("paragraph\n=", "paragraph"),
            ("paragraph\n   === \t", "paragraph"),
            ("paragraph\n\n-", "paragraph\n\n-"),
            ("paragraph\n---\n", "paragraph\n---\n"),
            ("# heading\n---", "# heading\n---"),
            ("```\ntext\n```\n---", "```\ntext\n```\n---"),
            ("**paragraph\n-", "**paragraph**"),
            ("Hello <span class=\"x", "Hello "),
            ("Hello <span title=\"a > b", "Hello "),
            ("Hello <span title='a > b'", "Hello "),
            ("<div title=\"a > b", ""),
            ("Hello `<span title=\"a > b`", "Hello `<span title=\"a > b`"),
            ("Hello <span title=\"a > `b`", "Hello <span title=\"a > `b`"),
            ("Hello <span title='a > b'>", "Hello <span title='a > b'>"),
            ("Hello </div", "Hello "),
            ("text <x `foo> <tag `bar", "text <x `foo> <tag `bar"),
            ("<div", ""),
            ("<div>\n---", "<div>\n---"),
            ("<div>\n<span", "<div>\n"),
            ("<div>\n```\n\n**live", "<div>\n```\n\n**live**"),
            ("<!--\n```\n-->\n**live", "<!--\n```\n-->\n**live**"),
            ("a < b", "a < b"),
            ("x < 5", "x < 5"),
            ("<https://example.com>", "<https://example.com>"),
            (
                "Hello <span title=\"**value\"> *live",
                "Hello <span title=\"**value\"> *live*",
            ),
            (r"Hello \<span", r"Hello \<span"),
        ]);
    }

    #[test]
    fn open_fences_return_exact_identity() {
        for raw in [
            "```\n**not bold",
            "- ~~~\n  [not](link",
            "> ```\n> ~~nope",
            "42) text\n    ~~~\n    ![no](url",
            "- > ````\n  > ```\n  > **no",
            ">\t-\t~~~\n>\t\t[no](url",
            "[^n]: ~~~\n    **sample",
            "> [^n]: ~~~\n>     **sample",
            "text\n[^n]:\n\t~~~\n\t**sample",
            "[^a\\]b]: ~~~\n    **sample",
            "```\n``` not a closer\n**no",
            "```\n```\u{a0}\n**no",
        ] {
            assert_eq!(
                repair_markdown_tail(raw, &TailRepairOptions::default()),
                RepairedTail::identity(raw),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn repairs_only_after_fenced_code() {
        assert_repairs(&[
            ("```\n**no\n````` \t\n*live", "```\n**no\n````` \t\n*live*"),
            (
                "- ~~~\n  [no](url\n  ~~~\n  *live",
                "- ~~~\n  [no](url\n  ~~~\n  *live*",
            ),
            ("> ```\n> **no\n*live", "> ```\n> **no\n*live*"),
            ("- ```\n  **no\n- *live", "- ```\n  **no\n- *live*"),
            ("    ```\n    **no\n*live", "    ```\n    **no\n*live*"),
            (
                "[^n]: ~~~\n    **no\n    ~~~\n    *live",
                "[^n]: ~~~\n    **no\n    ~~~\n    *live*",
            ),
            ("[^n]: ~~~\n    **no\n*live", "[^n]: ~~~\n    **no\n*live*"),
            ("[^]: ~~~\n    **live", "[^]: ~~~\n    **live**"),
        ]);
    }

    #[test]
    fn source_map_is_contiguous_monotonic_and_utf8_safe() {
        for (raw, mode) in [
            ("你好 **世界🦀", LinkRepairMode::PendingNode),
            ("[文档🦀](https://ex", LinkRepairMode::PendingNode),
            ("é ![文档](🦀é", LinkRepairMode::PendingNode),
            ("é **[文档🦀](https://ex", LinkRepairMode::TextOnly),
            ("é **文档🦀<tag", LinkRepairMode::TextOnly),
            ("é 中🦀\n---", LinkRepairMode::PendingNode),
            ("<tag é", LinkRepairMode::PendingNode),
            ("", LinkRepairMode::PendingNode),
        ] {
            let options = TailRepairOptions {
                link_mode: mode,
                ..TailRepairOptions::default()
            };
            let repaired = repair_markdown_tail(raw, &options);
            let mut repaired_end = 0;
            let mut raw_end = 0;
            for seg in &repaired.segments {
                assert_eq!(seg.repaired.start, repaired_end, "{raw:?}");
                assert!(seg.repaired.start <= seg.repaired.end);
                assert!(raw_end <= seg.raw.start && seg.raw.start <= seg.raw.end);
                assert!(repaired.text.is_char_boundary(seg.repaired.start));
                assert!(repaired.text.is_char_boundary(seg.repaired.end));
                assert!(raw.is_char_boundary(seg.raw.start));
                assert!(raw.is_char_boundary(seg.raw.end));
                if !seg.repaired.is_empty() {
                    assert_eq!(repaired.map_range(raw, seg.repaired.clone()), seg.raw);
                }
                repaired_end = seg.repaired.end;
                raw_end = seg.raw.end;
            }
            assert_eq!(repaired_end, repaired.text.len());
            assert_eq!(repaired.raw_len, raw.len());
            let boundaries: Vec<_> = repaired
                .text
                .char_indices()
                .map(|(i, _)| i)
                .chain([repaired.text.len()])
                .collect();
            for (index, &start) in boundaries.iter().enumerate() {
                assert!(raw.is_char_boundary(repaired.map_offset(raw, start)));
                for &end in &boundaries[index..] {
                    let range = repaired.map_range(raw, start..end);
                    assert!(range.start <= range.end);
                    assert!(raw.is_char_boundary(range.start));
                    assert!(raw.is_char_boundary(range.end));
                }
            }
        }
    }

    #[test]
    fn source_map_covers_the_exact_pending_destination_and_suffix() {
        let raw = "é **[文档🦀](🦀é";
        let repaired = repair_markdown_tail(raw, &TailRepairOptions::default());
        let destination = raw.find('(').unwrap();
        let raw_end = raw.len();
        let suffix = repaired.text.len() - 2;
        assert_eq!(repaired.text, "é **[文档🦀](mdstream:pending-link)**");
        assert_eq!(
            repaired.segments,
            [
                SourceMapSegment {
                    repaired: 0..destination,
                    raw: 0..destination
                },
                SourceMapSegment {
                    repaired: destination..suffix,
                    raw: destination..raw_end
                },
                SourceMapSegment {
                    repaired: suffix..suffix + 2,
                    raw: raw_end..raw_end
                },
            ]
        );
    }

    #[test]
    fn parser_recognizes_the_synthesized_code_and_math_closers() {
        use pulldown_cmark::{Event, Options, Parser};

        for raw in ["``code`", "`code ", "text ```code\n", "> - text ```code\n"] {
            let repaired = repair_markdown_tail(raw, &TailRepairOptions::default());
            assert!(
                Parser::new(&repaired.text).any(|event| matches!(event, Event::Code(_))),
                "{raw:?}"
            );
        }
        for raw in ["$$\nx + y", "> - $$\n>   x + y"] {
            let repaired = repair_markdown_tail(raw, &TailRepairOptions::default());
            assert!(
                Parser::new_ext(&repaired.text, Options::ENABLE_MATH)
                    .any(|event| matches!(event, Event::DisplayMath(_))),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn options_can_enable_each_repair_independently() {
        type OptionSetter = fn(&mut TailRepairOptions);
        let cases: [(&str, &str, OptionSetter); 9] = [
            ("**a", "**a**", |o| o.bold = true),
            ("_a", "_a_", |o| o.italic = true),
            ("~~a", "~~a~~", |o| o.strikethrough = true),
            ("`a", "`a`", |o| o.inline_code = true),
            ("$$\na", "$$\na\n$$", |o| o.block_math = true),
            ("[a](u", "[a](mdstream:pending-link)", |o| o.links = true),
            ("![a](u", "![a](mdstream:pending-image)", |o| {
                o.images = true
            }),
            ("para\n-", "para", |o| o.setext_headings = true),
            ("a <tag", "a ", |o| o.incomplete_html_tags = true),
        ];
        for (raw, expected, enable) in cases {
            let mut options = disabled_options();
            enable(&mut options);
            assert_eq!(
                repair_markdown_tail(raw, &options).text,
                expected,
                "{raw:?}"
            );
        }
    }

    #[test]
    fn all_repairs_can_be_disabled() {
        for raw in [
            "é **bold",
            "`code",
            "$$\nx",
            "[docs](url",
            "![logo](url",
            "paragraph\n-",
            "<tag",
        ] {
            assert_eq!(
                repair_markdown_tail(raw, &disabled_options()),
                RepairedTail::identity(raw)
            );
        }
        let options = TailRepairOptions {
            bold: true,
            ..disabled_options()
        };
        assert_eq!(
            repair_markdown_tail("***hello", &options).text,
            "***hello**"
        );
        assert_eq!(repair_markdown_tail("`**code", &options).text, "`**code");
        assert_eq!(
            repair_markdown_tail("$$\n**math", &options).text,
            "$$\n**math"
        );
    }
}
