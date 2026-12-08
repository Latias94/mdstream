use std::{collections::BTreeMap, ops::Range};

use crate::{Limits, StreamError};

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
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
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
    _source: &str,
    _specs: &[CustomBlockSpec],
    _start_context: CustomStartContext,
    _limits: &Limits,
    _finishing: bool,
) -> Result<CustomScan, StreamError> {
    Ok(CustomScan::default())
}

pub(crate) fn custom_start_context_at(
    _source: &str,
    _initial: CustomStartContext,
    _offset: usize,
) -> CustomStartContext {
    CustomStartContext::AfterNonBlankLine
}
