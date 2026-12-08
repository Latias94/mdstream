use std::{collections::BTreeMap, ops::Range};

use crate::{
    LimitKind, Limits, StreamError,
    container::{
        ContainerScanner, HORIZONTAL_SPACE, HtmlBlockEnd, ScanMode, atx_heading_content,
        block_line_content, continue_containers, definition_marker_len, html_literal_end,
        interrupts_paragraph, is_commonmark_blank_line, is_setext_underline, is_thematic_break,
        physical_line_start, run_len,
    },
};

/// Delimiter family for a declarative standalone custom block.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CustomBlockKind {
    /// XML-like standalone block tag (e.g. `<thinking>...</thinking>`).
    Tag,
    /// Fenced directive container (e.g. `:::note ... :::`).
    Directive,
}

/// Declarative setup-only specification for a standalone custom block (e.g. `<thinking>`, `:::note`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomBlockSpec {
    pub name: String,
    pub kind: CustomBlockKind,
    /// When true, body bytes are preserved opaquely rather than parsed as nested Markdown or
    /// scanned for global link/footnote/citation definitions.
    pub opaque: bool,
}

impl CustomBlockSpec {
    pub fn tag(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: CustomBlockKind::Tag,
            opaque: false,
        }
    }

    pub fn directive(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: CustomBlockKind::Directive,
            opaque: false,
        }
    }

    pub fn opaque(mut self, opaque: bool) -> Self {
        self.opaque = opaque;
        self
    }

    pub(crate) fn validate(&self) -> Result<(), StreamError> {
        if self.name.is_empty()
            || !self.name.as_bytes()[0].is_ascii_alphabetic()
            || !self.name.bytes().all(name_byte)
        {
            return Err(StreamError::InvalidCustomBlock(format!(
                "invalid custom block name `{}`",
                self.name
            )));
        }
        Ok(())
    }
}

/// Left-side physical line context carried across a frozen frontier boundary so custom block
/// opening eligibility matches full-document parsing (e.g. a closed code fence immediately
/// followed by `<thinking>` without a blank line does NOT start a custom block).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum CustomStartContext {
    #[default]
    DocumentStart,
    AfterBlankLine,
    AfterNonBlankLine,
}

impl CustomStartContext {
    pub(crate) const fn opening_allowed(self) -> bool {
        matches!(self, Self::DocumentStart | Self::AfterBlankLine)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CustomBlockMatch {
    pub(crate) spec_index: usize,
    pub(crate) closed: bool,
    pub(crate) source: Range<usize>,
    pub(crate) body: Range<usize>,
    pub(crate) attributes: BTreeMap<String, String>,
    pub(crate) children: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CustomScan {
    pub(crate) blocks: Vec<CustomBlockMatch>,
    pub(crate) roots: Vec<usize>,
    /// Earliest byte offset of an unclosed custom block or open HTML literal/comment that blocks
    /// freezing past it.
    pub(crate) unclosed_start: Option<usize>,
    pub(crate) scanned_bytes: usize,
}

/// Scan `source` for declarative custom blocks (`<tag>` and `:::directive`).
///
/// All returned byte ranges (`CustomBlockMatch::{source, body}` and `CustomScan::unclosed_start`)
/// are relative to `0..source.len()`.
pub(crate) fn scan_custom_blocks(
    source: &str,
    specs: &[CustomBlockSpec],
    start_context: CustomStartContext,
    limits: &Limits,
    finishing: bool,
) -> Result<CustomScan, StreamError> {
    if specs.is_empty() {
        return Ok(CustomScan::default());
    }
    let mut result = CustomScan {
        scanned_bytes: source.len(),
        ..CustomScan::default()
    };
    let mut containers = MarkdownContainers::default();
    let mut literals = MarkdownLiterals::default();
    let mut open = Vec::<OpenCustom>::new();
    let mut metadata_bytes = 0;
    let mut offset = 0;
    let mut line_context = start_context;
    for raw_line in source.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let complete = raw_line.len() != line.len() || finishing;
        let can_open = !open.is_empty() || line_context.opening_allowed();
        line_context = if is_commonmark_blank_line(line) {
            CustomStartContext::AfterBlankLine
        } else {
            CustomStartContext::AfterNonBlankLine
        };

        let frame = open.last().copied();
        let opaque = frame.is_some_and(|frame| specs[result.blocks[frame.index].spec_index].opaque);
        let content_start = if opaque {
            line_start
        } else {
            if literals.consume_html_line(source, line_start, line, &containers) {
                continue;
            }

            let Some((content, continues_paragraph)) = containers.scan_line(line, complete) else {
                literals = MarkdownLiterals::default();
                continue;
            };
            let content_start = line_start + line.len() - content.len();
            if !continues_paragraph {
                literals = MarkdownLiterals::default();
                if let Some(end) = html_literal_end(content, ScanMode::Markdown) {
                    if !end.closes(content) {
                        literals.html = Some(HtmlLiteral {
                            start: content_start,
                            depth: containers.scanner.container_depth(),
                            kind: HtmlLiteralKind::Block(end),
                        });
                    }
                    continue;
                }
            }
            content_start
        };

        if literals.backticks == 0 {
            if let Some(frame) = frame
                .filter(|frame| frame.closes(line, &specs[result.blocks[frame.index].spec_index]))
            {
                if complete {
                    let block = &mut result.blocks[frame.index];
                    block.closed = true;
                    block.source.end = offset;
                    block.body.end = line_start;
                    open.pop();
                    containers = MarkdownContainers::default();
                }
                continue;
            }
            if !opaque && can_open {
                if let Some(opening) = parse_opening(line, specs) {
                    if let Some(attributes) =
                        parse_attributes(opening.attributes, &mut metadata_bytes, limits)?
                    {
                        check_limit(LimitKind::Depth, open.len() + 1, limits.max_depth)?;
                        let index = result.blocks.len();
                        if let Some(parent) = frame {
                            result.blocks[parent.index].children.push(index);
                        } else {
                            result.roots.push(index);
                        }
                        let closed = complete && opening.inline_body.is_some();
                        let body = opening.inline_body.map_or(offset..source.len(), |body| {
                            line_start + body.start..line_start + body.end
                        });
                        result.blocks.push(CustomBlockMatch {
                            spec_index: opening.spec_index,
                            closed,
                            source: line_start..if closed { offset } else { source.len() },
                            body,
                            attributes,
                            children: Vec::new(),
                        });
                        if !closed {
                            open.push(OpenCustom {
                                index,
                                colons: opening.colons,
                            });
                        }
                        containers = MarkdownContainers::default();
                        continue;
                    }
                }
            }
        }
        if !opaque {
            literals.scan_inline(source, content_start, line_start + line.len(), &containers);
        }
    }
    result.unclosed_start = open
        .first()
        .map(|frame| result.blocks[frame.index].source.start)
        .into_iter()
        .chain(literals.html.filter(|_| !finishing).map(|html| html.start))
        .min();
    Ok(result)
}

pub(crate) fn custom_start_context_at(
    source: &str,
    initial: CustomStartContext,
    offset: usize,
) -> CustomStartContext {
    let current_start = physical_line_start(source, offset);
    if current_start == 0 {
        return initial;
    }
    let previous_end = current_start - 1;
    let previous_start = physical_line_start(source, previous_end);
    if is_commonmark_blank_line(&source[previous_start..previous_end]) {
        CustomStartContext::AfterBlankLine
    } else {
        CustomStartContext::AfterNonBlankLine
    }
}

fn split_name(text: &str) -> Option<(&str, &str)> {
    if !text.as_bytes().first()?.is_ascii_alphabetic() {
        return None;
    }
    let length = text.bytes().take_while(|&byte| name_byte(byte)).count();
    Some(text.split_at(length))
}

fn name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':')
}

enum Closing<'a> {
    Tag(&'a str),
    Directive(usize),
}

fn parse_closing(line: &str) -> Option<Closing<'_>> {
    let content = block_line_content(line)?;
    if let Some(tag) = content.strip_prefix("</") {
        let (name, tail) = split_name(tag)?;
        let after_angle = tail
            .trim_start_matches(HORIZONTAL_SPACE)
            .strip_prefix('>')?;
        return is_commonmark_blank_line(after_angle).then_some(Closing::Tag(name));
    }
    let colons = content.bytes().take_while(|&byte| byte == b':').count();
    (colons >= 3 && is_commonmark_blank_line(&content[colons..]))
        .then_some(Closing::Directive(colons))
}

#[derive(Clone, Copy)]
struct OpenCustom {
    index: usize,
    colons: usize,
}

impl OpenCustom {
    fn closes(self, line: &str, spec: &CustomBlockSpec) -> bool {
        match (parse_closing(line), &spec.kind) {
            (Some(Closing::Tag(name)), CustomBlockKind::Tag) => name == spec.name,
            (Some(Closing::Directive(colons)), CustomBlockKind::Directive) => colons >= self.colons,
            _ => false,
        }
    }
}

struct Opening<'a> {
    spec_index: usize,
    colons: usize,
    attributes: &'a str,
    /// In-line body offsets, relative to the physical line, for single-line and empty blocks.
    inline_body: Option<Range<usize>>,
}

fn parse_opening<'a>(line: &'a str, specs: &[CustomBlockSpec]) -> Option<Opening<'a>> {
    let content = block_line_content(line)?;
    if let Some(tag) = content.strip_prefix('<') {
        let (name, tail) = split_name(tag)?;
        let spec_index = specs
            .iter()
            .position(|spec| spec.kind == CustomBlockKind::Tag && spec.name == name)?;
        if !tail.starts_with([' ', '\t', '>', '/']) {
            return None;
        }
        let angle = opening_tag_end(tail)?;
        let attributes = &tail[..angle];
        let rest = &tail[angle + 1..];
        let body_start = line.len() - rest.len();
        let (attributes, inline_body) = if let Some(attributes) =
            self_closing_attributes(attributes)
        {
            if !is_commonmark_blank_line(rest) {
                return None;
            }
            (attributes, Some(body_start..body_start))
        } else if is_commonmark_blank_line(rest) {
            (attributes, None)
        } else {
            let close = rest.rfind("</")?;
            if !matches!(parse_closing(&rest[close..]), Some(Closing::Tag(closing)) if closing == name)
            {
                return None;
            }
            (attributes, Some(body_start..body_start + close))
        };
        return Some(Opening {
            spec_index,
            colons: 0,
            attributes,
            inline_body,
        });
    }

    let colons = content.bytes().take_while(|&byte| byte == b':').count();
    if colons < 3 {
        return None;
    }
    let (name, attributes) = split_name(content[colons..].trim_start_matches(HORIZONTAL_SPACE))?;
    let spec_index = specs
        .iter()
        .position(|spec| spec.kind == CustomBlockKind::Directive && spec.name == name)?;
    if !attributes.is_empty() && !attributes.starts_with(HORIZONTAL_SPACE) {
        return None;
    }
    Some(Opening {
        spec_index,
        colons,
        attributes,
        inline_body: None,
    })
}

fn opening_tag_end(tail: &str) -> Option<usize> {
    let mut quote = None;
    for (offset, byte) in tail.bytes().enumerate() {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
            None if byte == b'>' => return Some(offset),
            None if byte == b'<' => return None,
            None => {}
        }
    }
    None
}

fn self_closing_attributes(raw: &str) -> Option<&str> {
    let attributes = raw.strip_suffix('/')?;
    let mut remaining = raw;
    loop {
        remaining = remaining.trim_start_matches(HORIZONTAL_SPACE);
        if remaining == "/" {
            return Some(attributes);
        }
        let (_, _, rest) = next_attribute(remaining)?;
        if rest != "/" && !rest.starts_with(HORIZONTAL_SPACE) {
            return None;
        }
        remaining = rest;
    }
}

pub(super) fn custom_line_is_boundary(line: &str, specs: &[CustomBlockSpec]) -> bool {
    if specs.is_empty() {
        return false;
    }
    parse_opening(line, specs).is_some()
        || match parse_closing(line) {
            Some(Closing::Tag(name)) => specs
                .iter()
                .any(|spec| spec.kind == CustomBlockKind::Tag && spec.name == name),
            Some(Closing::Directive(_)) => specs
                .iter()
                .any(|spec| spec.kind == CustomBlockKind::Directive),
            None => false,
        }
}

fn check_limit(kind: LimitKind, actual: usize, limit: usize) -> Result<(), StreamError> {
    if actual > limit {
        return Err(StreamError::LimitExceeded {
            kind,
            limit,
            actual,
        });
    }
    Ok(())
}

fn parse_attributes(
    mut raw: &str,
    metadata_bytes: &mut usize,
    limits: &Limits,
) -> Result<Option<BTreeMap<String, String>>, StreamError> {
    let mut attributes = BTreeMap::new();
    let mut bytes = *metadata_bytes;
    loop {
        raw = raw.trim_start_matches(HORIZONTAL_SPACE);
        if raw.is_empty() {
            break;
        }
        let Some((key, value, rest)) = next_attribute(raw) else {
            return Ok(None);
        };
        raw = rest;
        if (!raw.is_empty() && !raw.starts_with(HORIZONTAL_SPACE)) || attributes.contains_key(key) {
            return Ok(None);
        }
        check_limit(
            LimitKind::CustomAttributes,
            attributes.len() + 1,
            limits.max_custom_attributes,
        )?;
        bytes = bytes.saturating_add(key.len()).saturating_add(value.len());
        check_limit(LimitKind::MetadataBytes, bytes, limits.max_metadata_bytes)?;
        attributes.insert(key.to_owned(), value.to_owned());
    }
    *metadata_bytes = bytes;
    Ok(Some(attributes))
}

fn next_attribute(raw: &str) -> Option<(&str, &str, &str)> {
    let key_len = raw
        .bytes()
        .take_while(|&b| name_byte(b) || b == b'.')
        .count();
    if key_len == 0 {
        return None;
    }
    let (key, tail) = raw.split_at(key_len);
    if let Some(assignment) = tail.trim_start_matches(HORIZONTAL_SPACE).strip_prefix('=') {
        let (value, rest) = attribute_value(assignment.trim_start_matches(HORIZONTAL_SPACE))?;
        Some((key, value, rest))
    } else {
        Some((key, "true", tail))
    }
}

fn attribute_value(raw: &str) -> Option<(&str, &str)> {
    if let Some(quote @ ('\'' | '"')) = raw.chars().next() {
        return raw[1..].split_once(quote);
    }
    let length = raw
        .bytes()
        .take_while(|&byte| {
            !matches!(
                byte,
                b' ' | b'\t' | b'\'' | b'"' | b'<' | b'>' | b'=' | b'`'
            )
        })
        .count();
    (length > 0).then(|| raw.split_at(length))
}

/// Tracks paragraph continuation for custom blocks and inline literal lookahead.
#[derive(Clone, Default)]
struct MarkdownContainers {
    scanner: ContainerScanner,
    paragraph: bool,
}

impl MarkdownContainers {
    /// Returns Markdown content outside fenced or indented code, and whether it continues a
    /// paragraph from the preceding line.
    fn scan_line<'a>(&mut self, line: &'a str, complete: bool) -> Option<(&'a str, bool)> {
        let (prefix, matched) = self.scanner.begin_line(line, complete)?;
        let same_container = matched == self.scanner.container_depth();
        let blank = is_commonmark_blank_line(prefix.rest());
        let setext = self.paragraph
            && same_container
            && prefix
                .indented()
                .is_some_and(|p| is_setext_underline(p.rest()));
        let continues_paragraph = self.paragraph
            && !blank
            && !setext
            && !interrupts_paragraph(prefix, same_container, false, ScanMode::Markdown);
        if continues_paragraph {
            // Lazy paragraph continuation can omit its containers. Keep the stack available
            // for the next line, where the explicit prefixes may return.
            return Some((prefix.rest(), true));
        }

        self.paragraph = false;
        let prefix = self
            .scanner
            .open_containers(prefix, matched, ScanMode::Markdown);
        if self.scanner.open_fence(prefix) {
            return None;
        }
        let text = prefix.indented()?.rest();
        self.paragraph = !setext
            && !is_commonmark_blank_line(text)
            && atx_heading_content(text).is_none()
            && !is_thematic_break(text)
            && html_literal_end(text, ScanMode::Markdown).is_none()
            && definition_marker_len(text).is_none();
        Some((text, false))
    }
}

#[derive(Clone, Copy)]
enum HtmlLiteralKind {
    Block(HtmlBlockEnd),
    InlineComment,
}

#[derive(Clone, Copy)]
struct HtmlLiteral {
    start: usize,
    depth: usize,
    kind: HtmlLiteralKind,
}

#[derive(Default)]
struct MarkdownLiterals {
    html: Option<HtmlLiteral>,
    backticks: usize,
    last_tick_run: BTreeMap<usize, usize>,
    indexed_until: usize,
}

impl MarkdownLiterals {
    fn consume_html_line(
        &mut self,
        source: &str,
        start: usize,
        line: &str,
        containers: &MarkdownContainers,
    ) -> bool {
        let Some(html) = self.html else {
            return false;
        };
        if continue_containers(containers.scanner.containers(), line).1 < html.depth {
            *self = Self::default();
            return false;
        }

        // Content inside an HTML literal must leave the container and fence state untouched.
        match html.kind {
            HtmlLiteralKind::Block(end) => {
                if end.closes(line) {
                    self.html = None;
                }
            }
            HtmlLiteralKind::InlineComment => {
                self.scan_inline(source, start, start + line.len(), containers);
            }
        }
        true
    }

    fn scan_inline(
        &mut self,
        source: &str,
        mut cursor: usize,
        end: usize,
        containers: &MarkdownContainers,
    ) {
        while cursor < end {
            let rest = &source[cursor..end];
            if self
                .html
                .is_some_and(|html| matches!(html.kind, HtmlLiteralKind::InlineComment))
            {
                let Some(close) = rest.find("-->") else {
                    return;
                };
                self.html = None;
                cursor += close + 3;
                continue;
            }
            let Some(syntax) = rest.find(['`', '\\', '<']) else {
                return;
            };
            cursor += syntax;
            let rest = &source[cursor..end];
            if rest.starts_with('`') {
                let run = run_len(rest.as_bytes(), b'`');
                if self.backticks == run {
                    self.backticks = 0;
                } else if self.backticks == 0
                    && self.has_code_closer(source, cursor, end, run, containers)
                {
                    self.backticks = run;
                }
                cursor += run;
            } else if self.backticks == 0 && rest.starts_with("<!--") {
                self.html = Some(HtmlLiteral {
                    start: cursor,
                    depth: containers.scanner.container_depth(),
                    kind: HtmlLiteralKind::InlineComment,
                });
                cursor += 4;
            } else if self.backticks == 0
                && rest.starts_with('\\')
                && rest.as_bytes().get(1).is_some_and(u8::is_ascii_punctuation)
            {
                cursor += 2;
            } else {
                cursor += 1;
            }
        }
    }

    fn has_code_closer(
        &mut self,
        source: &str,
        cursor: usize,
        end: usize,
        run: usize,
        containers: &MarkdownContainers,
    ) -> bool {
        if cursor >= self.indexed_until {
            // Index once per paragraph. An unmatched backtick run remains plain text, so a
            // later `<!--` can still start an HTML comment.
            self.last_tick_run.clear();
            self.index_runs(&source[cursor + run..end], cursor + run);
            let mut offset = end + usize::from(end < source.len());
            let mut lookahead = containers.clone();
            for raw_line in source[offset..].split_inclusive('\n') {
                let line = raw_line.strip_suffix('\n').unwrap_or(raw_line);
                let Some((content, true)) = lookahead.scan_line(line, raw_line.len() != line.len())
                else {
                    break;
                };
                self.index_runs(content, offset + line.len() - content.len());
                offset += raw_line.len();
            }
            self.indexed_until = offset;
        }
        self.last_tick_run
            .get(&run)
            .is_some_and(|&close| close > cursor)
    }

    fn index_runs(&mut self, mut text: &str, mut offset: usize) {
        while let Some(start) = text.find('`') {
            let run = run_len(&text.as_bytes()[start..], b'`');
            self.last_tick_run.insert(run, offset + start);
            offset += start + run;
            text = &text[start + run..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LimitKind, MdStream, NodeKind};

    fn scan(source: &str, finishing: bool) -> CustomScan {
        scan_custom_blocks(
            source,
            &[
                CustomBlockSpec::tag("thinking"),
                CustomBlockSpec::directive("note"),
                CustomBlockSpec::tag("x").opaque(true),
            ],
            CustomStartContext::DocumentStart,
            &Limits::default(),
            finishing,
        )
        .unwrap()
    }

    #[test]
    fn standalone_and_inline_custom_blocks_have_exact_ranges() {
        let source = "  <thinking title=\"a > b\" mode='wide' id=one open>\nbody\n</thinking> \t\n\n< thinking>\n\n<thinking>你好</thinking>\n\n<x />\n";
        let result = scan(source, false);
        assert_eq!(result.scanned_bytes, source.len());
        assert_eq!(result.roots, [0, 1, 2]);
        assert_eq!(result.unclosed_start, None);
        assert!(result.blocks.iter().all(|block| block.closed));
        let first = &result.blocks[0];
        assert!(source[first.source.clone()].starts_with("  <thinking"));
        assert_eq!(&source[first.body.clone()], "body\n");
        assert_eq!(
            first.attributes,
            BTreeMap::from([
                ("title".into(), "a > b".into()),
                ("mode".into(), "wide".into()),
                ("id".into(), "one".into()),
                ("open".into(), "true".into()),
            ])
        );
        assert_eq!(&source[result.blocks[1].body.clone()], "你好");
        assert!(result.blocks[2].body.is_empty());
    }

    #[test]
    fn nested_directives_and_opaque_tags_follow_their_own_delimiters() {
        let source = "<thinking>\n:::: note type=wide\n::: \n<x>\n```\n<thinking>\n<!--\n</x>\n::::: \n</thinking>\n";
        let result = scan(source, false);
        assert_eq!(result.roots, [0]);
        assert_eq!(result.unclosed_start, None);
        assert_eq!(result.blocks.len(), 3);
        let [outer, directive, opaque] = result.blocks.as_slice() else {
            unreachable!()
        };
        assert_eq!(outer.children, [1]);
        assert_eq!(directive.children, [2]);
        assert_eq!(directive.attributes["type"], "wide");
        assert!(source[directive.body.clone()].starts_with("::: \n"));
        assert_eq!(&source[opaque.body.clone()], "```\n<thinking>\n<!--\n");
        assert!(opaque.children.is_empty());
        assert!(result.blocks.iter().all(|block| block.closed));
    }

    #[test]
    fn custom_openers_respect_fences_comments_and_physical_line_context() {
        for source in [
            "```text\nbody\n```\n<thinking>\nbody\n</thinking>\n",
            "a <!--\n\n<x>\n\n</x>\n",
            "a\n\u{00a0}\n<x>\n</x>\n",
            "a\n\n\t<x>\n</x>\n",
            "- one:\n\n  ```cpp\n\n  <thinking>\n  body\n  </thinking>\n  ```\n",
            "> - ~~~\n>   text\n>   ~~~\n<thinking>\n</thinking>\n",
        ] {
            assert!(scan(source, false).blocks.is_empty(), "{source:?}");
        }
        assert_eq!(scan("a <!--\n\n<x>\n", false).unclosed_start, Some(2));
        assert_eq!(scan("a <!--\n\n<x>\n", true).unclosed_start, None);
        assert_eq!(scan("a <!--\n\n<x>\n-->\n\n<x>\n</x>\n", false).roots, [0]);
        assert_eq!(
            scan("a `<!--\ncomment -->`\n\n<x>\n</x>\n", false).roots,
            [0]
        );

        let source = "- ~~~\n  text\n\n<thinking>\nbody\n</thinking>\n";
        assert_eq!(scan(source, false).roots, [0]);
        let source = "<thinking>\n```\n</thinking>\n```\n</thinking>\n";
        let result = scan(source, false);
        assert_eq!(
            &source[result.blocks[0].body.clone()],
            "```\n</thinking>\n```\n"
        );
    }

    #[test]
    fn custom_directives_respect_raw_html_and_container_exits() {
        for (source, expected_custom_roots) in [
            ("<pre>\n\n:::note\nx\n:::\n</pre>\n", 0),
            ("> <!--\n\n:::note\nx\n:::\n", 1),
            ("> <pre>\n\n:::note\nx\n:::\n", 1),
            ("> paragraph\n<pre>\n\n:::note\nx\n:::\n</pre>\n", 0),
            ("> text <!--\n\n:::note\nx\n:::\n", 1),
        ] {
            let mut stream = MdStream::builder()
                .custom_block(CustomBlockSpec::directive("note"))
                .build()
                .unwrap();
            stream.push(source).unwrap();
            for finishing in [false, true] {
                if finishing {
                    stream.finish().unwrap();
                }
                let doc = stream.document();
                let count = doc
                    .roots()
                    .iter()
                    .filter_map(|&id| doc.node(id))
                    .filter(|node| matches!(&node.kind, NodeKind::Custom { name, .. } if name == "note"))
                    .count();
                assert_eq!(
                    count, expected_custom_roots,
                    "{source:?}, finishing={finishing}"
                );
            }
        }
    }

    #[test]
    fn raw_html_uses_its_matching_closer_and_ignores_markdown_in_its_body() {
        for (opening, closing) in [
            ("<pre>", "</PRE>"),
            ("<ScRiPt type=text/plain>", "</script>"),
            ("<STYLE>", "</sTyLe>"),
            ("<textarea>", "</TEXTAREA>"),
        ] {
            let body = format!("{opening}\n\n</div>\n\n:::note\nhidden\n:::\n~~~\n");
            let pending = scan(&body, false);
            assert!(pending.blocks.is_empty(), "{opening}");
            assert_eq!(pending.unclosed_start, Some(0), "{opening}");

            let source = format!("{body}{closing}\n\n:::note\nvisible\n:::\n");
            let result = scan(&source, false);
            assert_eq!(result.unclosed_start, None, "{opening}");
            assert_eq!(result.roots, [0], "{opening}");
            assert_eq!(&source[result.blocks[0].body.clone()], "visible\n");
        }
    }

    #[test]
    fn provisional_inline_custom_block_displays_only_its_parsed_body() {
        let source = "<x>正文</x>";
        let pending = scan(source, false);
        assert_eq!(pending.unclosed_start, Some(0));
        assert_eq!(pending.roots, [0]);
        assert_eq!(pending.blocks[0].body, 3..9);
        assert!(!pending.blocks[0].closed);

        let mut stream = MdStream::builder()
            .custom_block(CustomBlockSpec::tag("x").opaque(true))
            .build()
            .unwrap();
        stream.push(source).unwrap();
        for finishing in [false, true] {
            if finishing {
                stream.finish().unwrap();
            }
            let doc = stream.document();
            let id = doc.roots()[0];
            assert_eq!(doc.display_text(id).as_deref(), Some("正文"));
            assert_eq!(doc.collect_plain_text(id), "正文");
            assert_eq!(doc.node(id).unwrap().is_closed(), finishing);
        }
    }

    #[test]
    fn trailing_open_blocks_report_the_earliest_barrier() {
        let source = "intro\n\n<thinking>\n:::note\n<!--\n";
        let result = scan(source, false);
        assert_eq!(result.unclosed_start, Some(7));
        assert_eq!(result.blocks.len(), 2);
        assert!(
            result
                .blocks
                .iter()
                .all(|b| !b.closed && b.body.end == source.len() && b.source.end == source.len())
        );

        let source = "<thinking>\ntext\n</thinking>";
        assert!(!scan(source, false).blocks[0].closed);
        assert!(scan(source, true).blocks[0].closed);
    }

    #[test]
    fn custom_limits_apply_to_attributes_total_metadata_and_depth() {
        let specs = [CustomBlockSpec::tag("thinking")];
        for (source, limits, kind, limit, actual) in [
            (
                "<thinking a=1 flag>\n",
                Limits {
                    max_custom_attributes: 1,
                    ..Limits::default()
                },
                LimitKind::CustomAttributes,
                1,
                2,
            ),
            (
                "<thinking a=1 />\n\n<thinking b=2 />\n",
                Limits {
                    max_metadata_bytes: 3,
                    ..Limits::default()
                },
                LimitKind::MetadataBytes,
                3,
                4,
            ),
            (
                "<thinking>\n<thinking>\n",
                Limits {
                    max_depth: 1,
                    ..Limits::default()
                },
                LimitKind::Depth,
                1,
                2,
            ),
        ] {
            assert_eq!(
                scan_custom_blocks(
                    source,
                    &specs,
                    CustomStartContext::DocumentStart,
                    &limits,
                    false
                ),
                Err(StreamError::LimitExceeded {
                    kind,
                    limit,
                    actual
                })
            );
        }
        assert_eq!(
            scan_custom_blocks(
                "<!--\n<thinking>\n",
                &[],
                CustomStartContext::DocumentStart,
                &Limits::default(),
                false
            )
            .unwrap(),
            CustomScan::default()
        );
    }

    #[test]
    fn custom_context_comes_from_the_previous_physical_line() {
        let source = "first\n \t\n\u{00a0}\nlast";
        let initial = CustomStartContext::DocumentStart;
        for (offset, expected) in [
            (0, initial),
            (3, initial),
            (6, CustomStartContext::AfterNonBlankLine),
            (7, CustomStartContext::AfterNonBlankLine),
            (9, CustomStartContext::AfterBlankLine),
            (11, CustomStartContext::AfterBlankLine),
            (12, CustomStartContext::AfterNonBlankLine),
            (source.len(), CustomStartContext::AfterNonBlankLine),
        ] {
            assert_eq!(
                custom_start_context_at(source, initial, offset),
                expected,
                "byte {offset}"
            );
        }
    }
}
