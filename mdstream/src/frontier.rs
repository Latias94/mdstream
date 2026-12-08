use std::ops::Range;

use crate::{
    CodeBlockSyntax, CodeFenceMarker, Document, Limits, Node, NodeId, NodeKind, SemanticText,
    custom::{
        CustomBlockSpec, CustomStartContext, block_html_closer, custom_line_is_boundary,
        custom_start_context_at,
    },
};

/// Active open fenced code block context tracked through CommonMark container columns
/// (4-column tab stops, list content indents, blockquote `>` depth, and fence marker/length).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OpenFenceContext {
    pub(crate) marker: CodeFenceMarker,
    pub(crate) length: u32,
    pub(crate) list_indent: usize,
    pub(crate) quote_depth: usize,
    pub(crate) fence_indent_within_container: usize,
}

/// Container-aware summary of a top-level root or mutable frontier tail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FrontierState {
    pub(crate) frozen_offset: usize,
    pub(crate) frozen_root_count: usize,
    pub(crate) custom_start_context: CustomStartContext,
    pub(crate) next_checkpoint_bytes: usize,
    pub(crate) fast_path: FastPathCache,
}

impl FrontierState {
    pub(crate) fn new(limits: &Limits) -> Self {
        Self {
            frozen_offset: 0,
            frozen_root_count: 0,
            custom_start_context: CustomStartContext::DocumentStart,
            next_checkpoint_bytes: next_checkpoint_after(0, limits),
            fast_path: FastPathCache::default(),
        }
    }

    pub(crate) fn reset(&mut self, limits: &Limits) {
        *self = Self::new(limits);
    }
}

/// Summary of a top-level compiled root passed into the unified freeze analyzer.
///
/// All byte offsets (`source`, `unclosed_custom_start`, `earliest_unclaimed_def_start`) are
/// absolute byte offsets into the full canonical `Document::source()`, where `frontier_source`
/// corresponds to `full_source[frontier_base..]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RootSummary {
    pub(crate) source: Range<usize>,
    pub(crate) closed: bool,
    pub(crate) is_container_or_list: bool,
    pub(crate) is_footnote_def: bool,
    pub(crate) is_table: bool,
    pub(crate) is_paragraph: bool,
    pub(crate) is_fenced_code: bool,
    pub(crate) is_html_block: bool,
    pub(crate) is_custom: bool,
}

/// Output of the single authoritative freeze-cut analyzer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FreezeDecision {
    pub(crate) stable_draft_roots: usize,
    pub(crate) next_frozen_offset: usize,
    pub(crate) next_custom_context: CustomStartContext,
}

/// Fast-path update computed without re-invoking `pulldown-cmark`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FastPathPlan {
    /// Extend a proven-safe plain `Text` leaf and its ancestors, from its parent up to the root.
    ExtendTextLeaf {
        leaf_id: NodeId,
        ancestors: Vec<NodeId>,
        appended_range: Range<usize>,
    },
    /// Extend an open fenced `CodeBlock` and its ancestors, from its parent up to the root.
    ExtendOpenCodeFence {
        code_node_id: NodeId,
        ancestors: Vec<NodeId>,
        appended_range: Range<usize>,
        /// Stripped semantic text to append if the code block uses `SemanticText::Normalized`,
        /// or `None` when raw source slicing is already exact.
        normalized_delta: Option<String>,
    },
}

pub(crate) fn is_commonmark_blank_line(line: &str) -> bool {
    line.strip_suffix('\n')
        .unwrap_or(line)
        .bytes()
        .all(horizontal_space)
}

fn horizontal_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

pub(super) fn physical_line_start(source: &str, offset: usize) -> usize {
    let prefix = source.get(..offset);
    let newline = match prefix {
        Some(prefix) => prefix.rfind('\n'),
        None => source.as_bytes()[..offset]
            .iter()
            .rposition(|&byte| byte == b'\n'),
    };
    newline.map_or(0, |n| n + 1)
}

fn marker_byte(marker: CodeFenceMarker) -> u8 {
    match marker {
        CodeFenceMarker::Backtick => b'`',
        CodeFenceMarker::Tilde => b'~',
    }
}

fn leading_run(text: &str, byte: u8) -> usize {
    text.bytes().take_while(|&next| next == byte).count()
}

pub(super) fn block_line_content(line: &str) -> Option<&str> {
    LinePrefix::new(line).indented().map(LinePrefix::rest)
}

/// Byte and column cursor for the prefix of one physical line. A container may consume only
/// part of a tab stop. The remaining columns then act as indentation for the next prefix.
#[derive(Clone, Copy)]
struct LinePrefix<'a> {
    line: &'a str,
    byte: usize,
    column: usize,
    virtual_spaces: usize,
    tab_origin: usize,
}

impl<'a> LinePrefix<'a> {
    fn new(line: &'a str) -> Self {
        Self {
            line,
            byte: 0,
            column: 0,
            virtual_spaces: 0,
            tab_origin: 0,
        }
    }

    fn rest(self) -> &'a str {
        &self.line[self.byte..]
    }

    fn spaces(&mut self, limit: usize) -> usize {
        let start = self.column;
        while self.column - start < limit {
            if self.virtual_spaces == 0 {
                self.virtual_spaces = match self.line.as_bytes().get(self.byte) {
                    Some(b' ') => 1,
                    Some(b'\t') => 4 - (self.column - self.tab_origin) % 4,
                    _ => break,
                };
                self.byte += 1;
            }
            let consumed = self.virtual_spaces.min(limit - (self.column - start));
            self.virtual_spaces -= consumed;
            self.column += consumed;
        }
        self.column - start
    }

    fn indented(mut self) -> Option<Self> {
        (self.spaces(4) < 4).then_some(self)
    }

    fn advance(&mut self, bytes: usize) {
        self.byte += bytes;
        self.column += bytes;
    }

    fn quote(self) -> Option<Self> {
        let mut prefix = self.indented()?;
        if !prefix.rest().starts_with('>') {
            return None;
        }
        prefix.advance(1);
        prefix.spaces(1);
        Some(prefix)
    }

    fn list(self) -> Option<ListPrefix<'a>> {
        self.list_prefix(false)
    }

    fn list_prefix(self, known_list: bool) -> Option<ListPrefix<'a>> {
        let mut prefix = self.indented()?;
        let marker = prefix.rest().as_bytes();
        let (length, can_interrupt) = match *marker.first()? {
            b'-' | b'+' | b'*' if known_list || !is_thematic_break(prefix.rest()) => (1, true),
            b'0'..=b'9' => {
                let digits = marker
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                if digits > 9 || !matches!(marker.get(digits), Some(b'.' | b')')) {
                    return None;
                }
                let starts_at_one = marker[..digits].ends_with(b"1")
                    && marker[..digits - 1].iter().all(|&byte| byte == b'0');
                (digits + 1, starts_at_one)
            }
            _ => return None,
        };
        prefix.advance(length);
        let blank = prefix
            .rest()
            .bytes()
            .find(|&byte| !horizontal_space(byte))
            .is_none_or(|byte| byte == b'\n');
        let marker_end = prefix;
        let spaces = prefix.spaces(5);
        if spaces == 0 && !blank {
            return None;
        }
        let indent = if blank || spaces == 5 {
            prefix = marker_end;
            prefix.spaces(1);
            marker_end.column + 1 - self.column
        } else {
            prefix.column - self.column
        };
        Some(ListPrefix {
            content: prefix,
            indent,
            interrupts: can_interrupt && !blank,
        })
    }

    fn footnote(self) -> Option<Self> {
        let mut prefix = self.indented()?;
        let text = prefix.rest();
        if !text.starts_with("[^") {
            return None;
        }
        prefix.advance(definition_marker_len(text)?);
        prefix.spaces(usize::MAX);
        // GFM starts a fresh line prefix after a footnote's definition marker.
        prefix.tab_origin = prefix.column;
        Some(prefix)
    }

    fn fence(self, containers: &[Container]) -> Option<OpenFenceContext> {
        let prefix = self.indented()?;
        let text = prefix.rest();
        let marker = match text.as_bytes().first()? {
            b'`' => CodeFenceMarker::Backtick,
            b'~' => CodeFenceMarker::Tilde,
            _ => return None,
        };
        let length = leading_run(text, marker_byte(marker));
        if length < 3 || (marker == CodeFenceMarker::Backtick && text[length..].contains('`')) {
            return None;
        }
        Some(OpenFenceContext {
            marker,
            length: u32::try_from(length).ok()?,
            list_indent: containers
                .iter()
                .map(|container| match container {
                    Container::Quote => 0,
                    Container::Indent(width) => *width,
                    Container::Footnote => 4,
                })
                .sum(),
            quote_depth: containers
                .iter()
                .filter(|&&container| container == Container::Quote)
                .count(),
            fence_indent_within_container: prefix.column - self.column,
        })
    }

    fn starts_with_marker(self, marker: CodeFenceMarker) -> bool {
        self.indented()
            .is_some_and(|prefix| prefix.rest().as_bytes().first() == Some(&marker_byte(marker)))
    }

    fn closes(self, fence: OpenFenceContext) -> bool {
        self.indented().is_some_and(|prefix| {
            looks_like_fence_close(
                prefix.rest(),
                marker_byte(fence.marker),
                fence.length as usize,
            )
        })
    }
}

struct ListPrefix<'a> {
    content: LinePrefix<'a>,
    indent: usize,
    interrupts: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    Quote,
    Indent(usize),
    Footnote,
}

fn continue_containers<'a>(containers: &[Container], line: &'a str) -> (LinePrefix<'a>, usize) {
    let mut prefix = LinePrefix::new(line);
    for (index, container) in containers.iter().enumerate() {
        let next = match *container {
            Container::Quote => prefix.quote(),
            Container::Indent(indent) => continue_indented(prefix, indent),
            Container::Footnote => continue_indented(prefix, 4),
        };
        let Some(next) = next else {
            return (prefix, index);
        };
        prefix = next;
    }
    (prefix, containers.len())
}

fn continue_indented(mut prefix: LinePrefix<'_>, indent: usize) -> Option<LinePrefix<'_>> {
    (prefix.spaces(indent) == indent || prefix.rest().is_empty()).then_some(prefix)
}

fn looks_like_fence_close(line: &str, marker: u8, minimum: usize) -> bool {
    let length = leading_run(line, marker);
    length >= minimum && is_commonmark_blank_line(&line[length..])
}

fn atx_heading_content(line: &str) -> Option<&str> {
    let run = leading_run(line, b'#');
    if (1..=6).contains(&run)
        && line
            .as_bytes()
            .get(run)
            .copied()
            .is_none_or(horizontal_space)
    {
        return Some(&line[run..]);
    }
    None
}

fn is_thematic_break(line: &str) -> bool {
    let Some(marker @ (b'-' | b'*' | b'_')) = line.bytes().next() else {
        return false;
    };
    let mut count = 0;
    for byte in line.bytes() {
        if byte == marker {
            count += 1;
        } else if !horizontal_space(byte) {
            return false;
        }
    }
    count >= 3
}

fn is_setext_underline(line: &str) -> bool {
    let Some(marker @ (b'=' | b'-')) = line.bytes().next() else {
        return false;
    };
    is_commonmark_blank_line(&line[leading_run(line, marker)..])
}

fn definition_marker_len(line: &str) -> Option<usize> {
    let label = line.strip_prefix('[')?;
    let mut bytes = label.bytes().enumerate().peekable();
    while let Some((index, byte)) = bytes.next() {
        match byte {
            b'\\'
                if bytes
                    .peek()
                    .is_some_and(|(_, byte)| byte.is_ascii_punctuation()) =>
            {
                bytes.next();
            }
            b'[' => return None,
            b']' => {
                return (index > 0 && label.as_bytes().get(index + 1) == Some(&b':'))
                    .then_some(index + 3);
            }
            _ => {}
        }
    }
    None
}

fn interrupts_paragraph(prefix: LinePrefix<'_>, same_container: bool) -> bool {
    let Some(content) = prefix.indented() else {
        return false;
    };
    let text = content.rest();
    atx_heading_content(text).is_some()
        || is_thematic_break(text)
        || prefix.fence(&[]).is_some()
        || text.starts_with('>')
        || block_html_closer(text).is_some()
        || (text.starts_with("[^") && definition_marker_len(text).is_some())
        || prefix
            .list()
            .is_some_and(|list| list.interrupts || !same_container)
}

/// Tracks the Markdown containers and fence through successive physical lines. Containers stay
/// in source order, so interleaved lists and quotes use the same tab stops on every line.
#[derive(Clone, Default)]
pub(super) struct ContainerScanner {
    containers: Vec<Container>,
    fence: Option<OpenFenceContext>,
    paragraph: bool,
}

impl ContainerScanner {
    pub(super) fn container_depth(&self) -> usize {
        self.containers.len()
    }

    pub(super) fn continues_at_depth(&self, line: &str, depth: usize) -> bool {
        continue_containers(&self.containers, line).1 >= depth
    }

    /// Returns Markdown content outside fenced or indented code, and whether it continues a
    /// paragraph from the preceding line.
    pub(super) fn scan_line<'a>(
        &mut self,
        line: &'a str,
        complete: bool,
    ) -> Option<(&'a str, bool)> {
        let (mut prefix, matched) = continue_containers(&self.containers, line);
        let same_container = matched == self.containers.len();
        if let Some(fence) = self.fence {
            if same_container {
                if complete && prefix.closes(fence) {
                    self.fence = None;
                }
                return None;
            }
            self.fence = None;
        }
        let blank = is_commonmark_blank_line(prefix.rest());
        let setext = self.paragraph
            && same_container
            && prefix
                .indented()
                .is_some_and(|p| is_setext_underline(p.rest()));
        let continues_paragraph =
            self.paragraph && !blank && !setext && !interrupts_paragraph(prefix, same_container);
        if continues_paragraph {
            // Lazy paragraph continuation can omit its containers. Keep the stack available
            // for the next line, where the explicit prefixes may return.
            return Some((prefix.rest(), true));
        }

        self.paragraph = false;
        self.containers.truncate(matched);
        loop {
            let (container, next) = if let Some(quote) = prefix.quote() {
                (Container::Quote, quote)
            } else if let Some(list) = prefix.list() {
                (Container::Indent(list.indent), list.content)
            } else if let Some(footnote) = prefix.footnote() {
                if self.containers.last() == Some(&Container::Footnote) {
                    self.containers.pop();
                }
                (Container::Footnote, footnote)
            } else {
                break;
            };
            self.containers.push(container);
            prefix = next;
        }

        self.fence = prefix.fence(&self.containers);
        if self.fence.is_some() {
            return None;
        }
        let text = prefix.indented()?.rest();
        self.paragraph = !setext
            && !is_commonmark_blank_line(text)
            && atx_heading_content(text).is_none()
            && !is_thematic_break(text)
            && block_html_closer(text).is_none()
            && definition_marker_len(text).is_none();
        Some((text, false))
    }
}

fn opening_line(source: &str, from: usize) -> (usize, &str) {
    let start = physical_line_start(source, from);
    let line = source[start..]
        .split_once('\n')
        .map_or(&source[start..], |(line, _)| line);
    (start, line)
}

/// Pulldown ends a fenced block on the explicit closer or on its last body line.
/// Recover the exact container prefixes from the active parser ancestors.
pub(crate) fn fenced_code_is_explicitly_closed<'a>(
    source: &str,
    node_source: Range<usize>,
    ancestors: impl IntoIterator<Item = (&'a NodeKind, usize)>,
    marker: CodeFenceMarker,
    length: u32,
    finishing: bool,
) -> bool {
    if node_source.is_empty() {
        return false;
    }
    let opener_start = physical_line_start(source, node_source.start);
    let (last_start, last_line) = opening_line(source, node_source.end - 1);
    if last_start <= opener_start || (!finishing && last_start + last_line.len() == source.len()) {
        return false;
    }
    let Some((_, containers)) = fence_ancestor_prefix(source, ancestors, opener_start) else {
        return false;
    };
    let (prefix, matched) = continue_containers(&containers, last_line);
    matched == containers.len()
        && prefix.indented().is_some_and(|prefix| {
            looks_like_fence_close(prefix.rest(), marker_byte(marker), length as usize)
        })
}

/// Choose the longest prefix whose successor proves it can be compiled independently.
pub(crate) fn analyze_freeze(
    frontier_source: &str,
    frontier_base: usize,
    roots: &[RootSummary],
    unclosed_custom_start: Option<usize>,
    earliest_unclaimed_def_start: Option<usize>,
    current_custom_context: CustomStartContext,
    finishing: bool,
) -> FreezeDecision {
    if finishing {
        return FreezeDecision {
            stable_draft_roots: roots.len(),
            next_frozen_offset: frontier_base + frontier_source.len(),
            next_custom_context: custom_start_context_at(
                frontier_source,
                current_custom_context,
                frontier_source.len(),
            ),
        };
    }

    let barrier = unclosed_custom_start
        .into_iter()
        .chain(earliest_unclaimed_def_start)
        .min()
        .unwrap_or(usize::MAX);
    let max_cut = roots
        .iter()
        .take(roots.len().saturating_sub(1))
        .take_while(|root| root.source.end <= barrier)
        .count();
    for cut in (1..=max_cut).rev() {
        let prev = &roots[cut - 1];
        let next = &roots[cut];
        if !prev.closed || prev.source.end > next.source.start {
            continue;
        }
        let Some(next_offset) = next
            .source
            .start
            .checked_sub(frontier_base)
            .filter(|&offset| offset < frontier_source.len())
        else {
            continue;
        };
        let next_line = physical_line_start(frontier_source, next_offset);
        let absolute_line = frontier_base + next_line;
        if absolute_line < prev.source.end
            || absolute_line <= prev.source.start
            || absolute_line > barrier
        {
            continue;
        }
        let Some((first_line, _)) = frontier_source[next_line..].split_once('\n') else {
            continue;
        };
        let context = custom_start_context_at(frontier_source, current_custom_context, next_line);
        if cut == roots.len() - 1
            && !last_root_proves_exit(
                frontier_source,
                frontier_base,
                prev,
                next,
                first_line,
                next_line,
                context,
            )
        {
            continue;
        }
        return FreezeDecision {
            stable_draft_roots: cut,
            next_frozen_offset: absolute_line,
            next_custom_context: context,
        };
    }
    FreezeDecision {
        stable_draft_roots: 0,
        next_frozen_offset: frontier_base,
        next_custom_context: current_custom_context,
    }
}

fn last_root_proves_exit(
    source: &str,
    base: usize,
    prev: &RootSummary,
    next: &RootSummary,
    line: &str,
    line_start: usize,
    context: CustomStartContext,
) -> bool {
    let prefix = LinePrefix::new(line);
    if prev.is_container_or_list {
        return !line
            .as_bytes()
            .first()
            .copied()
            .is_some_and(horizontal_space)
            && !next.is_container_or_list
            && (atx_heading_content(line).is_some()
                || is_thematic_break(line)
                || prefix.fence(&[]).is_some()
                || next.is_custom
                || next.is_html_block
                || next.is_table
                || (next.is_paragraph
                    && !line.starts_with('>')
                    && prefix.list().is_none()
                    && definition_marker_len(line).is_none()));
    }
    if prev.is_footnote_def {
        return prefix.indented().is_some();
    }
    if prev.is_paragraph || prev.is_table {
        let prev_end = prev.source.end - base;
        let gap = &source[prev_end..line_start];
        let full_lines = if prev_end == 0 || source.as_bytes()[prev_end - 1] == b'\n' {
            gap
        } else {
            gap.split_once('\n').map_or("", |(_, rest)| rest)
        };
        let separated = context == CustomStartContext::AfterBlankLine
            || full_lines
                .split_terminator('\n')
                .any(is_commonmark_blank_line);
        if prev.is_table {
            return separated || !next.is_table;
        }
        if separated {
            return true;
        }

        // An unseparated paragraph can still be a multiline reference label. A plain dash
        // underline can also replace that paragraph with a setext heading.
        let prev_start = prev.source.start - base;
        let prev_starts_as_label = source[prev_start..]
            .trim_start_matches([' ', '\t'])
            .starts_with('[');
        let setext_underline = prefix
            .indented()
            .is_some_and(|p| is_setext_underline(p.rest()));
        return !prev_starts_as_label
            && !setext_underline
            && (interrupts_paragraph(prefix, true) || next.is_html_block || next.is_custom);
    }
    true
}

/// Decide whether a `push` should compile the mutable frontier immediately or defer until
/// `flush()` / next checkpoint / `finish()`.
pub(crate) fn should_compile_now(
    frontier_source: &str,
    suffix: &str,
    frontier_state: &FrontierState,
    custom_blocks: &[CustomBlockSpec],
    limits: &Limits,
) -> bool {
    if frontier_source.len() <= limits.immediate_compile_bytes
        || frontier_source.len() >= frontier_state.next_checkpoint_bytes
    {
        return true;
    }
    if !suffix.contains('\n') {
        return false;
    }
    let compile_on_blank =
        frontier_source.len() <= limits.immediate_compile_bytes.saturating_mul(4);
    let join = frontier_source.len().saturating_sub(suffix.len());
    frontier_source[physical_line_start(frontier_source, join)..]
        .split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n'))
        .any(|line| {
            (compile_on_blank && is_commonmark_blank_line(line))
                || is_structural_boundary(line, custom_blocks)
        })
}

fn is_structural_boundary(line: &str, custom_blocks: &[CustomBlockSpec]) -> bool {
    let mut prefix = LinePrefix::new(line);
    loop {
        if let Some(content) = prefix.indented() {
            let text = content.rest();
            if atx_heading_content(text).is_some()
                || is_thematic_break(text)
                || definition_marker_len(text).is_some()
            {
                return true;
            }
        }
        if let Some(quote) = prefix.quote() {
            prefix = quote;
        } else if let Some(list) = prefix.list() {
            prefix = list.content;
        } else {
            break;
        }
    }
    // At this gate the preceding list indent is unknown. A fence-shaped line at column four
    // or beyond can still be a closer once the compiler consumes the list prefix.
    let mut candidate = prefix.rest().trim_start_matches([' ', '\t']);
    while let Some(rest) = candidate.strip_prefix('>') {
        candidate = rest.trim_start_matches([' ', '\t']);
    }
    looks_like_fence_close(candidate, b'`', 3)
        || looks_like_fence_close(candidate, b'~', 3)
        || custom_line_is_boundary(line, custom_blocks)
}

/// Advance the geometric checkpoint after a compile.
pub(crate) fn next_checkpoint_after(remaining_frontier_bytes: usize, limits: &Limits) -> usize {
    let min_step = limits.immediate_compile_bytes.max(256);
    remaining_frontier_bytes
        .checked_add(1)
        .and_then(usize::checked_next_power_of_two)
        .unwrap_or(usize::MAX)
        .max(min_step)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FastPathCache {
    cursor: usize,
    line_start: usize,
    text_line_safe: bool,
    in_entity_tail: bool,
    fence_ctx: Option<CachedOpenFence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CachedOpenFence {
    context: OpenFenceContext,
    line_has_content: bool,
    container_prefix_satisfied: bool,
}

impl CachedOpenFence {
    fn unindented(self) -> bool {
        self.context.list_indent == 0
            && self.context.quote_depth == 0
            && self.context.fence_indent_within_container == 0
    }
}

impl FastPathCache {
    pub(crate) fn from_projection(doc: &Document, custom_blocks: &[CustomBlockSpec]) -> Self {
        let cursor = doc.projection_cursor();
        let source = doc.source();
        let line_start = physical_line_start(source, cursor);
        let line = &source[line_start..cursor];
        let mut cache = Self {
            cursor,
            line_start,
            ..Self::default()
        };
        let Some((leaf, parents)) = right_edge(doc, cursor) else {
            return cache;
        };
        match &leaf.kind {
            NodeKind::Text {
                text: SemanticText::Source,
            } => {
                cache.text_line_safe = parents
                    .last()
                    .is_some_and(|parent| safe_text_line(&parent.kind, line, custom_blocks));
                cache.in_entity_tail = line
                    .bytes()
                    .rev()
                    .find(|&byte| byte != b'#' && !byte.is_ascii_alphanumeric())
                    == Some(b'&');
            }
            NodeKind::CodeBlock {
                syntax: CodeBlockSyntax::Fenced { marker, length },
                ..
            } if !leaf.closed => {
                let (opener_start, opener) = opening_line(source, leaf.source.start);
                // A newline must already have established the opener in the projection.
                if opener_start < line_start {
                    cache.fence_ctx = fence_ancestor_prefix(
                        source,
                        parents
                            .iter()
                            .map(|parent| (&parent.kind, parent.source.start)),
                        opener_start,
                    )
                    .and_then(|(mut prefix, containers)| {
                        prefix.line = opener;
                        let context = prefix.fence(&containers)?;
                        if context.marker != *marker || context.length != *length {
                            return None;
                        }
                        let (mut prefix, matched) = continue_containers(&containers, line);
                        let could_start_marker = prefix.starts_with_marker(*marker);
                        let container_prefix_satisfied = matched == containers.len()
                            && prefix.spaces(context.fence_indent_within_container)
                                == context.fence_indent_within_container;
                        let mut fence = CachedOpenFence {
                            context,
                            line_has_content: false,
                            container_prefix_satisfied,
                        };
                        fence.line_has_content = !could_start_marker
                            && if fence.unindented() {
                                fence_line_has_content(line)
                            } else {
                                !is_commonmark_blank_line(prefix.rest())
                            };
                        Some(fence)
                    });
                }
            }
            _ => {}
        }
        cache
    }

    pub(crate) fn advance(&mut self, suffix: &str) {
        if let Some(lf) = suffix.rfind('\n') {
            self.line_start = self.cursor + lf + 1;
            if let Some(fence) = &mut self.fence_ctx {
                fence.line_has_content = fence_line_has_content(&suffix[lf + 1..]);
            }
        } else if let Some(fence) = &mut self.fence_ctx {
            fence.line_has_content |= self.cursor - self.line_start + suffix.len() >= 4
                || suffix.bytes().any(|byte| byte != b' ');
        }
        self.cursor += suffix.len();
    }
}

fn fence_line_has_content(line: &str) -> bool {
    line.len() >= 4 || line.bytes().any(|byte| byte != b' ')
}

fn right_edge(doc: &Document, cursor: usize) -> Option<(&Node, Vec<&Node>)> {
    let mut leaf = doc.node(*doc.roots().last()?)?;
    let mut parents = Vec::new();
    loop {
        if leaf.source.end != cursor {
            return None;
        }
        let Some(&child_id) = leaf.children.last() else {
            return Some((leaf, parents));
        };
        parents.push(leaf);
        leaf = doc.node(child_id)?;
    }
}

/// Try a fast path using the rightmost node chain and the cached physical line prefix.
pub(crate) fn try_fast_path(
    doc: &Document,
    frontier: &FrontierState,
    prev_cursor: usize,
    suffix: &str,
) -> Option<FastPathPlan> {
    if suffix.is_empty() || suffix.as_bytes().contains(&0) {
        return None;
    }
    let cache = &frontier.fast_path;
    if cache.cursor != prev_cursor
        || doc.projection_cursor() != prev_cursor
        || doc.roots().len() <= frontier.frozen_root_count
    {
        return None;
    }
    let (leaf, parents) = right_edge(doc, prev_cursor)?;
    let ancestors = || parents.iter().rev().map(|node| node.id).collect();
    let source = doc.source();
    let appended_range = prev_cursor..source.len();
    match &leaf.kind {
        NodeKind::Text {
            text: SemanticText::Source,
        } if leaf.body.end == prev_cursor => {
            let previous = source[..prev_cursor].chars().next_back()?;
            (cache.text_line_safe && !cache.in_entity_tail && safe_text_append(previous, suffix))
                .then(|| FastPathPlan::ExtendTextLeaf {
                    leaf_id: leaf.id,
                    ancestors: ancestors(),
                    appended_range,
                })
        }
        NodeKind::CodeBlock { text, .. } if !leaf.closed => {
            let fence = cache.fence_ctx?;
            let starts_with_marker =
                |line| LinePrefix::new(line).starts_with_marker(fence.context.marker);
            if fence.unindented() {
                if (!fence.line_has_content && starts_with_marker(&source[cache.line_start..]))
                    || suffix.split('\n').skip(1).any(starts_with_marker)
                {
                    return None;
                }
            } else if !fence.container_prefix_satisfied
                || !fence.line_has_content
                || suffix.contains('\n')
            {
                return None;
            }
            Some(FastPathPlan::ExtendOpenCodeFence {
                code_node_id: leaf.id,
                ancestors: ancestors(),
                appended_range,
                normalized_delta: matches!(text, SemanticText::Normalized(_))
                    .then(|| suffix.to_owned()),
            })
        }
        _ => None,
    }
}

fn fence_ancestor_prefix<'a, 'b>(
    source: &'a str,
    parents: impl IntoIterator<Item = (&'b NodeKind, usize)>,
    opener_start: usize,
) -> Option<(LinePrefix<'a>, Vec<Container>)> {
    let mut containers = Vec::new();
    let opener = &source[opener_start..];
    let mut active_line = None;
    let mut prefix = LinePrefix::new(opener);
    for (kind, offset) in parents {
        if !matches!(
            kind,
            NodeKind::BlockQuote { .. }
                | NodeKind::ListItem { .. }
                | NodeKind::FootnoteDefinition { .. }
        ) {
            continue;
        }
        let start = physical_line_start(source, offset);
        if active_line != Some(start) {
            let (continued, matched) = continue_containers(&containers, &source[start..]);
            if matched != containers.len() {
                return None;
            }
            active_line = Some(start);
            prefix = continued;
        }
        let (container, content) = match kind {
            NodeKind::BlockQuote { .. } => (Container::Quote, prefix.quote()?),
            NodeKind::ListItem { .. } => {
                let list = prefix.list_prefix(true)?;
                (Container::Indent(list.indent), list.content)
            }
            NodeKind::FootnoteDefinition { .. } => (Container::Footnote, prefix.footnote()?),
            _ => unreachable!(),
        };
        containers.push(container);
        prefix = content;
    }
    if active_line != Some(opener_start) {
        let (continued, matched) = continue_containers(&containers, opener);
        if matched != containers.len() {
            return None;
        }
        prefix = continued;
    }
    Some((prefix, containers))
}

fn safe_text_line(parent: &NodeKind, line: &str, custom_blocks: &[CustomBlockSpec]) -> bool {
    match parent {
        NodeKind::Heading { .. } => LinePrefix::new(line)
            .indented()
            .and_then(|prefix| atx_heading_content(prefix.rest()))
            .is_some_and(|heading| {
                !heading.contains(['#', '&', '\\', '_', '*', '~', '`', '[', '<'])
            }),
        NodeKind::Paragraph => {
            let content = line.trim_start_matches([' ', '\t']);
            !matches!(
                content.as_bytes().first(),
                Some(b'<' | b'[' | b'|' | b'>' | b'#' | b'-' | b'=' | b'*' | b'+' | b'0'..=b'9')
            ) && !(content.starts_with(":::")
                && custom_blocks
                    .iter()
                    .any(|spec| spec.kind == crate::CustomBlockKind::Directive))
        }
        _ => false,
    }
}

fn safe_text_append(previous: char, suffix: &str) -> bool {
    const TRIGGERS: &[u8] = b"*_`[]()<>\\&!~$#|:\"'-=+.;/@^";
    (previous.is_alphanumeric()
        || (!previous.is_ascii() && !previous.is_whitespace())
        || matches!(previous, ',' | '?'))
        && !suffix.ends_with(' ')
        && !suffix
            .bytes()
            .any(|byte| byte.is_ascii_control() || TRIGGERS.contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MdStream;
    use crate::{CodeBlockSyntax, Node, NodeKind, SemanticText, Stability};

    #[test]
    fn nested_fences_are_closed_even_if_the_range_omits_the_newline() {
        for source in [
            "- one:\n\n  ```cpp\n  x\n  ```\n",
            "10. one:\n\n    ```cpp\n    x\n    ```\n",
            "- one:\n\n\t```cpp\n\tx\n\t```\n",
            "> - one:\n>\n>   ```cpp\n>   x\n>   ```\n",
            "- > ```cpp\n  > x\n  > ```\n",
            ">\t```cpp\n>\tx\n>\t```  \t\n",
        ] {
            let mut stream = MdStream::new();
            stream.push(source).unwrap();
            assert!(code_closed(&stream), "{source:?}");
        }
    }

    fn code_closed(stream: &MdStream) -> bool {
        stream
            .document()
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::CodeBlock { .. }))
            .expect("a fenced code block")
            .is_closed()
    }

    #[test]
    fn fence_closer_needs_its_container_and_a_complete_line() {
        for (source, closed) in [
            ("> 10. ~~~\n>     code\n>     ~~~~", true),
            ("> 10. ~~~\n> code\n> x\n", false),
            ("> 10. ~~~\n>     code\n> ~~~\n", false),
            ("- ~~~\n\tfoo\n  ~~~bad\n", false),
            ("- ~~~\n\tfoo\n  ~~~\u{00a0}\n", false),
            ("- ~~~\n\tfoo\n  ~~\n", false),
        ] {
            let mut stream = MdStream::new();
            stream.push(source).unwrap();
            assert!(!code_closed(&stream), "{source:?}");
            stream.finish().unwrap();
            assert_eq!(code_closed(&stream), closed, "{source:?}");
        }
    }

    fn root(source: Range<usize>) -> RootSummary {
        RootSummary {
            source,
            closed: true,
            is_container_or_list: false,
            is_footnote_def: false,
            is_table: false,
            is_paragraph: false,
            is_fenced_code: false,
            is_html_block: false,
            is_custom: false,
        }
    }

    #[test]
    fn freeze_requires_a_later_completed_line_that_proves_container_exit() {
        let list = RootSummary {
            is_container_or_list: true,
            ..root(0..5)
        };
        let footnote = RootSummary {
            is_footnote_def: true,
            ..root(0..8)
        };
        let paragraph = RootSummary {
            is_paragraph: true,
            ..root(0..2)
        };
        for (source, roots) in [
            ("1. a\n\n10", vec![list.clone(), root(6..8)]),
            (
                "1. a\n\n10. b\n",
                vec![
                    list,
                    RootSummary {
                        is_container_or_list: true,
                        ..root(6..12)
                    },
                ],
            ),
            ("[^a]: a\n\n    b\n", vec![footnote, root(13..15)]),
            ("[^a]: [^b]: x\n", vec![root(0..6), root(6..14)]),
            ("a\n\u{00a0}\nb\n", vec![paragraph, root(5..7)]),
            (
                "> a\n #x",
                vec![
                    RootSummary {
                        is_container_or_list: true,
                        ..root(0..4)
                    },
                    root(5..7),
                ],
            ),
        ] {
            assert_eq!(
                analyze_freeze(
                    source,
                    0,
                    &roots,
                    None,
                    None,
                    CustomStartContext::DocumentStart,
                    false,
                )
                .stable_draft_roots,
                0,
                "{source:?}"
            );
        }
    }

    #[test]
    fn freeze_uses_absolute_barriers_and_preserves_the_line_context() {
        let initial = CustomStartContext::AfterBlankLine;
        let base = 25;
        let source = "a\n\nb\n\nc\n";
        let roots = [0, 3, 6].map(|offset| RootSummary {
            is_paragraph: true,
            ..root(base + offset..base + offset + 2)
        });
        assert_eq!(
            analyze_freeze(source, base, &roots, None, None, initial, false),
            FreezeDecision {
                stable_draft_roots: 2,
                next_frozen_offset: base + 6,
                next_custom_context: CustomStartContext::AfterBlankLine,
            }
        );
        assert_eq!(
            analyze_freeze(
                source,
                base,
                &roots,
                Some(base + 6),
                Some(base + 4),
                initial,
                false
            ),
            FreezeDecision {
                stable_draft_roots: 1,
                next_frozen_offset: base + 3,
                next_custom_context: CustomStartContext::AfterBlankLine,
            }
        );
        assert_eq!(
            analyze_freeze(source, base, &roots, Some(base), Some(base), initial, true),
            FreezeDecision {
                stable_draft_roots: 3,
                next_frozen_offset: base + source.len(),
                next_custom_context: CustomStartContext::AfterNonBlankLine,
            }
        );
        for (gap, context) in [
            ("", CustomStartContext::AfterNonBlankLine),
            ("\n", CustomStartContext::AfterBlankLine),
        ] {
            let source = format!("```text\nbody\n```\n{gap}<thinking>\n");
            let next_line = source.find('<').unwrap();
            let roots = [
                RootSummary {
                    is_fenced_code: true,
                    ..root(0..17)
                },
                root(next_line..source.len()),
            ];
            assert_eq!(
                analyze_freeze(&source, 0, &roots, None, None, initial, false),
                FreezeDecision {
                    stable_draft_roots: 1,
                    next_frozen_offset: next_line,
                    next_custom_context: context,
                }
            );
        }
    }

    #[test]
    fn structural_boundaries_trigger_compiles_between_checkpoints() {
        let limits = Limits {
            immediate_compile_bytes: 16,
            ..Limits::default()
        };
        let state = FrontierState {
            next_checkpoint_bytes: 4096,
            ..FrontierState::new(&limits)
        };
        let specs = [
            CustomBlockSpec::tag("thinking"),
            CustomBlockSpec::directive("note"),
        ];
        let prefix = "continuation ".repeat(100);
        for (before, suffix, expected) in [
            ("\n", "| a | b |\n", false),
            ("\n", "let a = 1;\n", false),
            ("\n", "a continuation\n", false),
            ("\n", "\u{00a0}\n", false),
            ("\n \t", "\n", false),
            ("\n~~", "~\n", true),
            ("\n", "    > > ~~~\n", true),
            ("\n", "# Heading\n", true),
            ("\n", "# Heading", false),
            ("\n", "- - -\n", true),
            ("\n", "[^a]: body\n", true),
            ("\n", "[label]: /url\n", true),
            ("\n", "<thinking>\n", true),
            ("\n", "</thinking>\n", true),
            ("\n", ":::note color=blue\n", true),
            ("\n", ":::other\n", false),
            ("\n", "::::\n", true),
        ] {
            let source = format!("{prefix}{before}{suffix}");
            assert_eq!(
                should_compile_now(&source, suffix, &state, &specs, &limits),
                expected,
                "{before:?} + {suffix:?}"
            );
        }
        assert!(should_compile_now("small", "all", &state, &specs, &limits));
        let checkpoint = "a".repeat(state.next_checkpoint_bytes);
        assert!(should_compile_now(
            &checkpoint,
            "a",
            &state,
            &specs,
            &limits
        ));
    }

    fn fast_path(
        doc: &Document,
        cursor: usize,
        suffix: &str,
        custom: &[CustomBlockSpec],
    ) -> Option<FastPathPlan> {
        let frontier = FrontierState {
            fast_path: FastPathCache::from_projection(doc, custom),
            ..FrontierState::default()
        };
        try_fast_path(doc, &frontier, cursor, suffix)
    }

    // The stream compiler is separate. Build exactly the already-projected right edge that this
    // function receives after new source bytes have been appended.
    fn projected(source: &str, suffix: &str, nodes: Vec<(NodeKind, Range<usize>)>) -> Document {
        let mut doc = Document::new(0);
        doc.source = format!("{source}{suffix}");
        doc.projection_cursor = source.len();
        doc.roots.push(NodeId::new(0));
        let node_count = nodes.len();
        for (index, (kind, range)) in nodes.into_iter().enumerate() {
            let id = NodeId::new(index as u64);
            let children = if index + 1 < node_count {
                vec![NodeId::new(index as u64 + 1)]
            } else {
                vec![]
            };
            doc.nodes.insert(
                id,
                Node {
                    id,
                    version: Default::default(),
                    children_version: 0,
                    input_revision: 0,
                    stability: Stability::Provisional,
                    closed: false,
                    source: range.clone(),
                    body: range,
                    kind,
                    children,
                },
            );
        }
        doc
    }

    #[test]
    fn fast_text_append_preserves_the_source_leaf_and_strict_ancestors() {
        let text = NodeKind::Text {
            text: SemanticText::Source,
        };
        let source = "你好";
        let suffix = " 世界";
        let doc = projected(
            source,
            suffix,
            vec![
                (NodeKind::Paragraph, 0..source.len()),
                (text.clone(), 0..source.len()),
            ],
        );
        assert_eq!(
            fast_path(&doc, source.len(), suffix, &[]),
            Some(FastPathPlan::ExtendTextLeaf {
                leaf_id: NodeId::new(1),
                ancestors: vec![NodeId::new(0)],
                appended_range: source.len()..doc.source().len(),
            })
        );
        for (source, suffix) in [
            ("plain", " "),
            ("plain ", "next"),
            ("A &amp", ";"),
            ("A &am", "p"),
            ("[label", "x"),
            (":::no", "te"),
        ] {
            let doc = projected(
                source,
                suffix,
                vec![
                    (NodeKind::Paragraph, 0..source.len()),
                    (text.clone(), 0..source.len()),
                ],
            );
            assert_eq!(
                fast_path(
                    &doc,
                    source.len(),
                    suffix,
                    &[CustomBlockSpec::directive("note")]
                ),
                None,
                "{source:?} + {suffix:?}"
            );
        }
        let doc = projected(
            "x _a_",
            "b",
            vec![
                (NodeKind::Paragraph, 0..5),
                (NodeKind::Emphasis, 2..5),
                (text.clone(), 3..4),
            ],
        );
        assert_eq!(fast_path(&doc, 5, "b", &[]), None);
        let doc = projected(
            "# cap ###",
            "x",
            vec![(NodeKind::Heading { level: 1 }, 0..9), (text, 2..5)],
        );
        assert_eq!(fast_path(&doc, 9, "x", &[]), None);
    }

    #[test]
    fn fast_fence_append_needs_an_established_opener_and_a_safe_body_line() {
        let code = |text| NodeKind::CodeBlock {
            syntax: CodeBlockSyntax::Fenced {
                marker: CodeFenceMarker::Backtick,
                length: 3,
            },
            info: None,
            text,
        };
        for (source, suffix, allowed) in [
            ("```\n", "let a = 1;\n", true),
            ("```\nbody", "\n", true),
            ("```\nbody", "`\n", true),
            ("```\n", "```", false),
            ("```\n  ", "`", false),
            ("```\nbody", "\n ```\n", false),
            ("```lang", "uage\n", false),
        ] {
            let doc = projected(
                source,
                suffix,
                vec![(code(SemanticText::Source), 0..source.len())],
            );
            let expected = allowed.then(|| FastPathPlan::ExtendOpenCodeFence {
                code_node_id: NodeId::new(0),
                ancestors: vec![],
                appended_range: source.len()..doc.source().len(),
                normalized_delta: None,
            });
            assert_eq!(
                fast_path(&doc, source.len(), suffix, &[]),
                expected,
                "{source:?} + {suffix:?}"
            );
        }
        let source = "> - item\n>   ```\n>   text";
        for suffix in [" more", "\n", "\n>   ```"] {
            let end = source.len();
            let open = source.find('`').unwrap();
            let doc = projected(
                source,
                suffix,
                vec![
                    (
                        NodeKind::BlockQuote {
                            style: Default::default(),
                        },
                        0..end,
                    ),
                    (
                        NodeKind::List {
                            ordered: false,
                            start: None,
                            tight: true,
                        },
                        2..end,
                    ),
                    (NodeKind::ListItem { checked: None }, 2..end),
                    (code(SemanticText::Normalized("text".into())), open..end),
                ],
            );
            let expected = (suffix == " more").then(|| FastPathPlan::ExtendOpenCodeFence {
                code_node_id: NodeId::new(3),
                ancestors: vec![NodeId::new(2), NodeId::new(1), NodeId::new(0)],
                appended_range: end..doc.source().len(),
                normalized_delta: Some(suffix.into()),
            });
            assert_eq!(fast_path(&doc, end, suffix, &[]), expected);
        }
    }
}
