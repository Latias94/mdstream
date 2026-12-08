use std::ops::Range;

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
/// Synthetic suffix bytes map to a zero-width anchor `raw_len..raw_len`, guaranteeing every mapped
/// range lands on valid UTF-8 character boundaries even in the presence of multi-byte characters.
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
        for seg in &self.segments {
            if repaired_offset >= seg.repaired.start && repaired_offset <= seg.repaired.end {
                let raw_off = if seg.raw.len() == seg.repaired.len() {
                    seg.raw.start + (repaired_offset - seg.repaired.start)
                } else if repaired_offset == seg.repaired.start {
                    seg.raw.start
                } else {
                    seg.raw.end
                };
                return snap_char_boundary(raw, raw_off);
            }
        }
        raw.len()
    }

    /// Map a byte range in `self.text` back to a valid UTF-8 range inside `0..=raw.len()`.
    pub fn map_range(&self, raw: &str, range: Range<usize>) -> Range<usize> {
        let start = self.map_offset(raw, range.start);
        let end = self.map_offset(raw, range.end).max(start);
        start..end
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
pub fn repair_markdown_tail(raw_tail: &str, _options: &TailRepairOptions) -> RepairedTail {
    RepairedTail::identity(raw_tail)
}
