use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt,
    ops::Range,
};

/// Stable node identifier within a [`crate::MdStream`] session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct NodeId(pub u64);

impl NodeId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "n{}", self.0)
    }
}

/// Monotonic per-node projection revision (zero heap allocation, zero cryptographic hashing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct NodeVersion(pub u64);

impl NodeVersion {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

/// Stable identifier for a shared semantic resource (link target, footnote, or citation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct ResourceId(pub u64);

impl ResourceId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ResourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.0)
    }
}

/// Structural settlement state of a node relative to the mutable streaming frontier.
///
/// Note that [`Stability`] is orthogonal to [`Node::closed`]: an indented fenced code block
/// inside a still-open list reports `closed == true` as soon as its closing fence arrives, even
/// while its enclosing list remains `Stability::Provisional`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Stability {
    /// Still inside the mutable streaming frontier; structure or ranges may change as input arrives.
    Provisional,
    /// Structurally settled past the streaming frontier; may still receive targeted semantic
    /// correction when a late reference/footnote/citation definition arrives.
    Stable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CodeFenceMarker {
    Backtick,
    Tilde,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case", tag = "kind"))]
pub enum CodeBlockSyntax {
    Indented,
    Fenced {
        marker: CodeFenceMarker,
        length: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum TableAlignment {
    None,
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum BlockQuoteKind {
    #[default]
    Plain,
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum LinkStyle {
    Inline,
    Reference,
    Collapsed,
    Shortcut,
    Autolink,
    Email,
}

/// How semantic display text is obtained for a leaf node.
///
/// - `Source`: the canonical `Document::source()[node.body.clone()]` slice is already exact.
/// - `Normalized(String)`: carries decoded entities, unescaped characters, or container-stripped
///   code lines that cannot be sliced directly from source.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(rename_all = "snake_case", tag = "kind", content = "value")
)]
pub enum SemanticText {
    Source,
    Normalized(String),
}

impl SemanticText {
    pub fn resolve<'a>(&'a self, source: &'a str, body: Range<usize>) -> Cow<'a, str> {
        match self {
            Self::Source => Cow::Borrowed(source.get(body).unwrap_or("")),
            Self::Normalized(value) => Cow::Borrowed(value.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case", tag = "kind"))]
pub enum ResourceKind {
    Link {
        destination: String,
        title: Option<String>,
    },
    Footnote {
        label: String,
    },
    Citation {
        key: String,
        destination: String,
        title: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Resource {
    pub id: ResourceId,
    pub version: u64,
    pub kind: ResourceKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case", tag = "kind"))]
pub enum NodeKind {
    Paragraph,
    Heading {
        level: u8,
    },
    Text {
        text: SemanticText,
    },
    Emphasis,
    Strong,
    Strikethrough,
    Link {
        destination: Option<String>,
        title: Option<String>,
        resource: Option<ResourceId>,
        reference_label: Option<String>,
        style: LinkStyle,
        /// True when produced by optional [`crate::TailRepairOptions`] for an unclosed link whose
        /// URL has not finished streaming; hosts must not activate a pending link.
        pending: bool,
    },
    Image {
        destination: Option<String>,
        title: Option<String>,
        resource: Option<ResourceId>,
        reference_label: Option<String>,
        style: LinkStyle,
        alt: SemanticText,
        pending: bool,
    },
    InlineCode {
        text: SemanticText,
    },
    CodeBlock {
        syntax: CodeBlockSyntax,
        info: Option<String>,
        text: SemanticText,
    },
    List {
        ordered: bool,
        start: Option<u64>,
        tight: bool,
    },
    ListItem {
        checked: Option<bool>,
    },
    BlockQuote {
        style: BlockQuoteKind,
    },
    ThematicBreak,
    Table {
        alignments: Vec<TableAlignment>,
    },
    TableHead,
    TableBody,
    TableRow,
    TableCell {
        column: u32,
    },
    Html {
        block: bool,
        text: SemanticText,
    },
    Math {
        display: bool,
        text: SemanticText,
    },
    FootnoteDefinition {
        label: String,
        resource: ResourceId,
    },
    FootnoteReference {
        label: String,
        resource: Option<ResourceId>,
    },
    CitationDefinition {
        key: String,
        resource: ResourceId,
    },
    CitationReference {
        key: String,
        resource: Option<ResourceId>,
    },
    SoftBreak,
    HardBreak,
    Custom {
        name: String,
        opaque: bool,
        attributes: BTreeMap<String, String>,
    },
}

impl NodeKind {
    pub fn code_language(&self) -> Option<&str> {
        let Self::CodeBlock {
            info: Some(info), ..
        } = self
        else {
            return None;
        };
        info.split_whitespace().next()
    }

    pub fn is_mermaid_code_block(&self) -> bool {
        self.code_language()
            .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
    }

    pub fn referenced_resource(&self) -> Option<ResourceId> {
        match self {
            Self::Link { resource, .. }
            | Self::Image { resource, .. }
            | Self::FootnoteReference { resource, .. }
            | Self::CitationReference { resource, .. } => *resource,
            Self::FootnoteDefinition { resource, .. }
            | Self::CitationDefinition { resource, .. } => Some(*resource),
            _ => None,
        }
    }

    pub fn semantic_text(&self) -> Option<&SemanticText> {
        match self {
            Self::Text { text }
            | Self::InlineCode { text }
            | Self::CodeBlock { text, .. }
            | Self::Html { text, .. }
            | Self::Math { text, .. }
            | Self::Image { alt: text, .. } => Some(text),
            _ => None,
        }
    }
}

/// One typed node in the canonical [`Document`] tree.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Node {
    pub id: NodeId,
    pub version: NodeVersion,
    pub children_version: u64,
    pub input_revision: u64,
    pub stability: Stability,
    /// Node-local structural closure (e.g. a fenced code block inside an open list flips to
    /// `closed = true` immediately when its closing fence line completes).
    pub closed: bool,
    pub source: Range<usize>,
    pub body: Range<usize>,
    pub kind: NodeKind,
    pub children: Vec<NodeId>,
}

impl Node {
    pub const fn id(&self) -> NodeId {
        self.id
    }

    pub const fn version(&self) -> NodeVersion {
        self.version
    }

    pub const fn stability(&self) -> Stability {
        self.stability
    }

    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn code_language(&self) -> Option<&str> {
        self.kind.code_language()
    }

    pub fn is_mermaid(&self) -> bool {
        self.kind.is_mermaid_code_block()
    }
}

/// Freshness token for async derived-artifact processors (syntax highlighting, Mermaid, KaTeX).
///
/// Captures session generation, node identity, complete node-local input revision (node content,
/// body text, referenced resource, and child topology), processor configuration version, and
/// caller-issued request generation so late results after `A -> B -> A` or `reset()` are rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FreshnessKey {
    pub session_generation: u64,
    pub node_id: NodeId,
    pub input_revision: u64,
    pub processor_config_version: u64,
    pub request_generation: u64,
}

impl FreshnessKey {
    /// Returns `true` if this key still matches the current live document state and processor config.
    pub fn is_current(&self, document: &Document, processor_config_version: u64) -> bool {
        if self.session_generation != document.session_generation()
            || self.processor_config_version != processor_config_version
        {
            return false;
        }
        document
            .node(self.node_id)
            .is_some_and(|node| node.input_revision == self.input_revision)
    }
}

/// Lightweight record of a source-backed text append on a node during one update.
///
/// Hosts that render smooth reveal/fade animations can read the exact appended byte range without
/// diffing old node trees or maintaining a separate transition protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TextAppend {
    pub node_id: NodeId,
    pub range: Range<usize>,
}

/// Owned, compact change summary returned by [`crate::MdStream::push`], [`crate::MdStream::flush`],
/// [`crate::MdStream::finish`], and [`crate::MdStream::reset`].
///
/// Because `Update` owns its small ID vectors rather than borrowing the stream, callers can freely
/// inspect `update` and `stream.document()` side by side.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Update {
    pub changed_nodes: Vec<NodeId>,
    pub removed_nodes: Vec<NodeId>,
    pub changed_roots: Vec<NodeId>,
    /// Top-level root IDs that transitioned into [`Stability::Stable`] during this update,
    /// either at creation or by promotion from [`Stability::Provisional`].
    ///
    /// CLI and TUI hosts can use these IDs to append blocks to scrollback once and redraw the
    /// provisional tail. A single stream update reports these IDs in document order.
    #[cfg_attr(feature = "serde", serde(default))]
    pub newly_stabilized_roots: Vec<NodeId>,
    pub roots_changed: bool,
    pub resources_changed: bool,
    pub text_appends: Vec<TextAppend>,
    pub pending_range: Range<usize>,
    pub is_finished: bool,
    pub full_reset: bool,
}

impl Update {
    pub fn is_empty(&self) -> bool {
        self.changed_nodes.is_empty()
            && self.removed_nodes.is_empty()
            && self.newly_stabilized_roots.is_empty()
            && !self.roots_changed
            && !self.resources_changed
            && !self.is_finished
            && !self.full_reset
    }

    /// Merge a subsequent `Update` from the same batch into `self`, preserving cumulative flags
    /// (`roots_changed`, `resources_changed`, `full_reset`) and deduplicating node IDs.
    /// A later removal or full reprojection supersedes earlier text appends for that node.
    /// Newly stabilized roots are sorted by ID. Removals discard those IDs and a reset starts a
    /// new batch.
    pub fn merge(&mut self, next: Update) {
        if next.full_reset {
            *self = next;
            return;
        }
        self.roots_changed |= next.roots_changed;
        self.resources_changed |= next.resources_changed;
        self.is_finished |= next.is_finished;
        self.pending_range = next.pending_range;

        let mut removed: BTreeSet<NodeId> = self.removed_nodes.iter().copied().collect();
        let mut changed: BTreeSet<NodeId> = self.changed_nodes.iter().copied().collect();
        let mut roots: BTreeSet<NodeId> = self.changed_roots.iter().copied().collect();
        let next_changed: BTreeSet<_> = next.changed_nodes.into_iter().collect();

        for &id in &next_changed {
            removed.remove(&id);
            changed.insert(id);
        }
        for id in next.removed_nodes {
            changed.remove(&id);
            roots.remove(&id);
            removed.insert(id);
        }
        for id in next.changed_roots {
            if !removed.contains(&id) {
                roots.insert(id);
            }
        }
        let stabilized: BTreeSet<_> = self
            .newly_stabilized_roots
            .drain(..)
            .chain(next.newly_stabilized_roots)
            .filter(|id| !removed.contains(id))
            .collect();
        self.newly_stabilized_roots.extend(stabilized);

        if !self.text_appends.is_empty() {
            let next_appended: BTreeSet<_> = next.text_appends.iter().map(|a| a.node_id).collect();
            self.text_appends.retain(|append| {
                let id = &append.node_id;
                !removed.contains(id) && (!next_changed.contains(id) || next_appended.contains(id))
            });
        }
        self.text_appends.extend(
            next.text_appends
                .into_iter()
                .filter(|append| !removed.contains(&append.node_id)),
        );

        self.changed_nodes = changed.into_iter().collect();
        self.removed_nodes = removed.into_iter().collect();
        self.changed_roots = roots.into_iter().collect();
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;
    use crate::MdStream;

    #[test]
    fn merge_tracks_unique_stabilized_roots_until_removal_or_reset() {
        let [small, removed, large] = [2, 10, u64::MAX].map(NodeId::new);
        let mut batch = Update {
            newly_stabilized_roots: vec![large, removed],
            ..Update::default()
        };
        assert!(!batch.is_empty());

        batch.merge(Update {
            removed_nodes: vec![removed],
            newly_stabilized_roots: vec![large, small, removed],
            ..Update::default()
        });
        assert_eq!(batch.newly_stabilized_roots, [small, large]);

        let reset = Update {
            full_reset: true,
            ..Update::default()
        };
        batch.merge(reset.clone());
        assert!(batch.newly_stabilized_roots.is_empty());

        let mut next_session = reset;
        next_session.merge(Update {
            newly_stabilized_roots: vec![small],
            ..Update::default()
        });
        batch.merge(next_session);
        assert_eq!(batch.newly_stabilized_roots, [small]);
    }

    #[test]
    fn merge_drops_append_to_removed_text_leaf() {
        let mut stream = MdStream::new();
        stream.push("a").unwrap();
        let mut merged = stream.push("b").unwrap();
        let [append] = merged.text_appends.as_slice() else {
            panic!("expected one text append");
        };
        let leaf = append.node_id;

        merged.merge(stream.push("\n---\n").unwrap());

        assert!(merged.removed_nodes.contains(&leaf));
        assert!(merged.text_appends.is_empty());
    }

    #[test]
    fn merge_keeps_consecutive_appends_until_reprojection() {
        let mut stream = MdStream::new();
        stream.push("a").unwrap();
        let mut merged = stream.push("b").unwrap();
        let [append] = merged.text_appends.as_slice() else {
            panic!("expected one text append");
        };
        let leaf = append.node_id;
        merged.merge(stream.push("c").unwrap());
        assert_eq!(
            merged.text_appends,
            [
                TextAppend {
                    node_id: leaf,
                    range: 1..2,
                },
                TextAppend {
                    node_id: leaf,
                    range: 2..3,
                },
            ]
        );

        let reprojected = stream.push(".").unwrap();
        assert!(reprojected.changed_nodes.contains(&leaf));
        assert!(reprojected.text_appends.is_empty());
        merged.merge(reprojected);

        assert!(merged.changed_nodes.contains(&leaf));
        assert!(merged.text_appends.is_empty());
    }
}

/// Deterministic work and memory counters exposed by [`crate::MdStream::metrics`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StreamMetrics {
    pub push_calls: u64,
    pub flush_calls: u64,
    pub fast_path_hits: u64,
    pub parse_passes: u64,
    pub parsed_source_bytes: u64,
    pub custom_scan_bytes: u64,
    pub semantic_correction_passes: u64,
    pub frontier_bytes: usize,
    pub pending_bytes: usize,
    pub stable_root_count: usize,
    pub live_node_count: usize,
}

/// Canonical in-memory Markdown document owned by [`crate::MdStream`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Document {
    pub(crate) source: String,
    pub(crate) projection_cursor: usize,
    pub(crate) finished: bool,
    pub(crate) session_generation: u64,
    pub(crate) roots: Vec<NodeId>,
    pub(crate) nodes: BTreeMap<NodeId, Node>,
    pub(crate) resources: BTreeMap<ResourceId, Resource>,
}

impl Document {
    pub(crate) fn new(session_generation: u64) -> Self {
        Self {
            session_generation,
            ..Self::default()
        }
    }

    /// Full canonical UTF-8 source accumulated so far (newline-normalized to `\n`).
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Byte offset up to which canonical source is currently projected into typed [`Node`]s.
    pub const fn projection_cursor(&self) -> usize {
        self.projection_cursor
    }

    /// Byte range of canonical source not yet projected into typed nodes (`projection_cursor..source.len()`).
    pub fn pending_range(&self) -> Range<usize> {
        self.projection_cursor..self.source.len()
    }

    /// Unprojected raw tail slice (empty whenever projection is caught up).
    pub fn pending_source(&self) -> &str {
        &self.source[self.projection_cursor..]
    }

    pub const fn is_finished(&self) -> bool {
        self.finished
    }

    /// Monotonic session generation incremented on every [`crate::MdStream::reset`].
    pub const fn session_generation(&self) -> u64 {
        self.session_generation
    }

    /// Ordered top-level block root IDs.
    pub fn roots(&self) -> &[NodeId] {
        &self.roots
    }

    /// Convenience iterator over top-level block [`Node`]s in document order.
    pub fn blocks(&self) -> impl Iterator<Item = &Node> {
        self.roots.iter().filter_map(|id| self.nodes.get(id))
    }

    /// Top-level blocks whose structure has settled ([`Stability::Stable`]) in document order.
    pub fn stable_blocks(&self) -> impl Iterator<Item = &Node> {
        self.blocks()
            .filter(|node| node.stability == Stability::Stable)
    }

    /// Top-level blocks still inside the mutable streaming frontier ([`Stability::Provisional`]).
    pub fn provisional_blocks(&self) -> impl Iterator<Item = &Node> {
        self.blocks()
            .filter(|node| node.stability == Stability::Provisional)
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values()
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn resource(&self, id: ResourceId) -> Option<&Resource> {
        self.resources.get(&id)
    }

    pub fn resources(&self) -> impl Iterator<Item = &Resource> {
        self.resources.values()
    }

    /// Exact raw canonical source slice for a node.
    pub fn raw_source(&self, id: NodeId) -> Option<&str> {
        let node = self.nodes.get(&id)?;
        self.source.get(node.source.clone())
    }

    /// First-class semantic display text for a node.
    ///
    /// For leaf nodes (`Text`, `InlineCode`, `CodeBlock`, `Html`, `Math`, `Image`), resolves
    /// [`SemanticText`] (handling decoded entities, escapes, and container-stripped code lines).
    /// For container nodes (e.g. `Heading`, `Paragraph`), returns the body slice if direct text
    /// is requested; renderers presenting formatted inline children should walk `node.children`.
    pub fn display_text(&self, id: NodeId) -> Option<Cow<'_, str>> {
        let node = self.nodes.get(&id)?;
        if let Some(semantic) = node.kind.semantic_text() {
            return Some(semantic.resolve(&self.source, node.body.clone()));
        }
        self.source.get(node.body.clone()).map(Cow::Borrowed)
    }

    /// Collect concatenated plain semantic text across a node and its descendants.
    pub fn collect_plain_text(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.collect_plain_text_into(id, &mut out);
        out
    }

    fn collect_plain_text_into(&self, id: NodeId, out: &mut String) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        match &node.kind {
            NodeKind::SoftBreak => out.push(' '),
            NodeKind::HardBreak => out.push('\n'),
            _ if node.kind.semantic_text().is_some() && node.children.is_empty() => {
                if let Some(text) = self.display_text(id) {
                    out.push_str(&text);
                }
            }
            _ => {
                for &child in &node.children {
                    self.collect_plain_text_into(child, out);
                }
            }
        }
    }

    /// Build a [`FreshnessKey`] for dispatching async processing (Mermaid, KaTeX, highlighting)
    /// against `id`.
    pub fn freshness_key(
        &self,
        id: NodeId,
        processor_config_version: u64,
        request_generation: u64,
    ) -> Option<FreshnessKey> {
        let node = self.nodes.get(&id)?;
        Some(FreshnessKey {
            session_generation: self.session_generation,
            node_id: id,
            input_revision: node.input_revision,
            processor_config_version,
            request_generation,
        })
    }
}
