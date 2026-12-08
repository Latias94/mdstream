use std::{borrow::Cow, collections::BTreeMap, ops::Range};

use mdstream::{
    BlockQuoteKind, CodeBlockSyntax, Document, FreshnessKey, LinkStyle, Node, NodeId, NodeKind,
    ResourceId, ResourceKind, SemanticText, Stability, StreamMetrics, TableAlignment, Update,
};
use serde::{Deserialize, Serialize, Serializer};

pub(super) fn decimal_ids(ids: &[NodeId]) -> Vec<String> {
    ids.iter().map(|id| id.get().to_string()).collect()
}

fn optional_resource<S: Serializer>(
    id: &Option<ResourceId>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    id.map(|id| id.get().to_string()).serialize(serializer)
}

fn resource_id<S: Serializer>(id: &ResourceId, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&id.get())
}

// SemanticText is resolved once into NodeViewDto::display_text for all leaf variants.
#[derive(Serialize)]
#[serde(
    remote = "NodeKind",
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum NodeKindDto {
    Paragraph,
    Heading {
        level: u8,
    },
    Text {
        #[serde(skip)]
        text: SemanticText,
    },
    Emphasis,
    Strong,
    Strikethrough,
    Link {
        destination: Option<String>,
        title: Option<String>,
        #[serde(serialize_with = "optional_resource")]
        resource: Option<ResourceId>,
        reference_label: Option<String>,
        style: LinkStyle,
        pending: bool,
    },
    Image {
        destination: Option<String>,
        title: Option<String>,
        #[serde(serialize_with = "optional_resource")]
        resource: Option<ResourceId>,
        reference_label: Option<String>,
        style: LinkStyle,
        #[serde(skip)]
        alt: SemanticText,
        pending: bool,
    },
    InlineCode {
        #[serde(skip)]
        text: SemanticText,
    },
    CodeBlock {
        syntax: CodeBlockSyntax,
        info: Option<String>,
        #[serde(skip)]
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
        #[serde(skip)]
        text: SemanticText,
    },
    Math {
        display: bool,
        #[serde(skip)]
        text: SemanticText,
    },
    FootnoteDefinition {
        label: String,
        #[serde(serialize_with = "resource_id")]
        resource: ResourceId,
    },
    FootnoteReference {
        label: String,
        #[serde(serialize_with = "optional_resource")]
        resource: Option<ResourceId>,
    },
    CitationDefinition {
        key: String,
        #[serde(serialize_with = "resource_id")]
        resource: ResourceId,
    },
    CitationReference {
        key: String,
        #[serde(serialize_with = "optional_resource")]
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NodeViewDto<'a> {
    pub(super) id: String,
    version: String,
    children_version: String,
    input_revision: String,
    stability: Stability,
    closed: bool,
    source: &'a Range<usize>,
    body: &'a Range<usize>,
    #[serde(with = "NodeKindDto")]
    kind: &'a NodeKind,
    children: Vec<String>,
    pub(super) display_text: Cow<'a, str>,
    code_language: Option<&'a str>,
    is_mermaid: bool,
}

impl<'a> NodeViewDto<'a> {
    pub(super) fn new(doc: &'a Document, node: &'a Node) -> Self {
        Self {
            id: node.id.get().to_string(),
            version: node.version.get().to_string(),
            children_version: node.children_version.to_string(),
            input_revision: node.input_revision.to_string(),
            stability: node.stability,
            closed: node.closed,
            source: &node.source,
            body: &node.body,
            kind: &node.kind,
            children: decimal_ids(&node.children),
            display_text: doc.display_text(node.id).unwrap_or_default(),
            code_language: node.code_language(),
            is_mermaid: node.is_mermaid(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct ResourceViewDto<'a> {
    pub(super) id: String,
    pub(super) version: String,
    pub(super) kind: &'a ResourceKind,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpdateDto {
    pub(super) changed_nodes: Vec<String>,
    removed_nodes: Vec<String>,
    changed_roots: Vec<String>,
    pub(super) newly_stabilized_roots: Vec<String>,
    roots_changed: bool,
    resources_changed: bool,
    pub(super) text_appends: Vec<TextAppendDto>,
    pending_range: Range<usize>,
    is_finished: bool,
    full_reset: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TextAppendDto {
    pub(super) node_id: String,
    pub(super) range: Range<usize>,
}

impl From<Update> for UpdateDto {
    fn from(update: Update) -> Self {
        Self {
            changed_nodes: decimal_ids(&update.changed_nodes),
            removed_nodes: decimal_ids(&update.removed_nodes),
            changed_roots: decimal_ids(&update.changed_roots),
            newly_stabilized_roots: decimal_ids(&update.newly_stabilized_roots),
            roots_changed: update.roots_changed,
            resources_changed: update.resources_changed,
            text_appends: update
                .text_appends
                .into_iter()
                .map(|append| TextAppendDto {
                    node_id: append.node_id.get().to_string(),
                    range: append.range,
                })
                .collect(),
            pending_range: update.pending_range,
            is_finished: update.is_finished,
            full_reset: update.full_reset,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "FreshnessKey", rename_all = "camelCase", deny_unknown_fields)]
struct FreshnessKeyDto {
    #[serde(with = "decimal")]
    session_generation: u64,
    #[serde(with = "decimal_node_id")]
    node_id: NodeId,
    #[serde(with = "decimal")]
    input_revision: u64,
    #[serde(with = "decimal")]
    processor_config_version: u64,
    #[serde(with = "decimal")]
    request_generation: u64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Key(#[serde(with = "FreshnessKeyDto")] pub(super) FreshnessKey);

pub(super) mod decimal {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub(crate) fn parse(value: &str) -> Result<u64, &'static str> {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("expected an unsigned decimal u64 string");
        }
        value.parse().map_err(|_| "decimal value exceeds u64")
    }

    pub(super) fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        parse(&String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

mod decimal_node_id {
    use mdstream::NodeId;
    use serde::{Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(id: &NodeId, serializer: S) -> Result<S::Ok, S::Error> {
        super::decimal::serialize(&id.get(), serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<NodeId, D::Error> {
        super::decimal::deserialize(deserializer).map(NodeId::new)
    }
}

#[derive(Serialize)]
#[serde(remote = "StreamMetrics", rename_all = "camelCase")]
struct MetricsDto {
    push_calls: u64,
    flush_calls: u64,
    fast_path_hits: u64,
    parse_passes: u64,
    parsed_source_bytes: u64,
    custom_scan_bytes: u64,
    semantic_correction_passes: u64,
    frontier_bytes: usize,
    pending_bytes: usize,
    stable_root_count: usize,
    live_node_count: usize,
}

#[derive(Serialize)]
pub(super) struct Metrics(#[serde(with = "MetricsDto")] pub(super) StreamMetrics);
