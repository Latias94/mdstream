use std::ops::Range;

use crate::{
    CodeFenceMarker, Document, Limits, NodeId,
    custom::{CustomBlockSpec, CustomStartContext},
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
}

impl FrontierState {
    pub(crate) fn new(limits: &Limits) -> Self {
        Self {
            frozen_offset: 0,
            frozen_root_count: 0,
            custom_start_context: CustomStartContext::DocumentStart,
            next_checkpoint_bytes: limits.immediate_compile_bytes.max(256),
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
    /// Extend a proven-safe plain `Text` leaf and its ancestor chain `[leaf..=root]`.
    ExtendTextLeaf {
        leaf_id: NodeId,
        ancestors: Vec<NodeId>,
        appended_range: Range<usize>,
    },
    /// Extend an open fenced `CodeBlock` (at any nesting depth) with container-stripped lines.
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
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    line.bytes().all(|b| b == b' ' || b == b'\t')
}

/// Determine whether a fenced code block spanning `node_source` (absolute range in `full_source`)
/// has an explicit closing fence line. Checks past `node_source.end` for a line terminator `\n`
/// when `finishing == false` (so a partial trailing ```` ``` ```` without `\n` is NOT falsely
/// treated as closed mid-stream); when `finishing == true`, EOF also terminates the closing line.
pub(crate) fn fenced_code_is_explicitly_closed(
    _full_source: &str,
    _node_source: Range<usize>,
    _marker: CodeFenceMarker,
    _length: u32,
    _finishing: bool,
) -> bool {
    false
}

/// Single authoritative freeze analyzer (Wave 1 Worker A implements full CommonMark rules).
pub(crate) fn analyze_freeze(
    _frontier_source: &str,
    frontier_base: usize,
    roots: &[RootSummary],
    _unclosed_custom_start: Option<usize>,
    _earliest_unclaimed_def_start: Option<usize>,
    current_custom_context: CustomStartContext,
    finishing: bool,
) -> FreezeDecision {
    if finishing {
        return FreezeDecision {
            stable_draft_roots: roots.len(),
            next_frozen_offset: frontier_base + _frontier_source.len(),
            next_custom_context: CustomStartContext::AfterNonBlankLine,
        };
    }
    FreezeDecision {
        stable_draft_roots: 0,
        next_frozen_offset: frontier_base,
        next_custom_context: current_custom_context,
    }
}

/// Decide whether a `push` should compile the mutable frontier immediately or defer until
/// `flush()` / next checkpoint / `finish()`.
pub(crate) fn should_compile_now(
    _frontier_source: &str,
    _suffix: &str,
    _frontier_state: &FrontierState,
    _custom_blocks: &[CustomBlockSpec],
    _limits: &Limits,
) -> bool {
    true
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

/// Try an O(chunk) proven-safe fast path on `doc` given newly appended `suffix` starting at
/// `prev_cursor` (`prev_cursor + suffix.len() == doc.source().len()`).
pub(crate) fn try_fast_path(
    _doc: &Document,
    _frozen_root_count: usize,
    _prev_cursor: usize,
    _suffix: &str,
    _custom_blocks: &[CustomBlockSpec],
) -> Option<FastPathPlan> {
    None
}
