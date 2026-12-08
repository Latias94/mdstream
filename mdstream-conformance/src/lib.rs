use std::collections::BTreeMap;

use mdstream::{
    CustomBlockSpec, Document, Limits, MdStream, NodeId, NodeKind, ResourceKind, TailRepairOptions,
};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct SpecCase {
    pub example: usize,
    pub markdown: String,
}

pub fn load_commonmark_spec() -> Vec<SpecCase> {
    let raw = include_str!("../fixtures/commonmark_spec.json");
    serde_json::from_str(raw).expect("valid embedded commonmark_spec.json")
}

/// Normalized structural + semantic projection of a [`Document`] independent of session-local
/// `NodeId` / `NodeVersion` numbering, used to assert chunking invariance and oracle equivalence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedNode {
    pub kind_tag: String,
    pub text: Option<String>,
    pub destination: Option<String>,
    pub title: Option<String>,
    pub info: Option<String>,
    pub code_syntax: Option<String>,
    pub resource_summary: Option<String>,
    pub level: Option<u8>,
    pub ordered: Option<bool>,
    pub start: Option<u64>,
    pub tight: Option<bool>,
    pub checked: Option<bool>,
    pub attributes: BTreeMap<String, String>,
    pub source: (usize, usize),
    pub body: (usize, usize),
    pub closed: bool,
    pub children: Vec<NormalizedNode>,
}

pub fn normalize_document(doc: &Document) -> Vec<NormalizedNode> {
    doc.roots()
        .iter()
        .map(|&id| normalize_node(doc, id))
        .collect()
}

fn normalize_node(doc: &Document, id: NodeId) -> NormalizedNode {
    let node = doc.node(id).expect("root/child id must exist in document");
    let mut destination = None;
    let mut title = None;
    let mut info = None;
    let mut code_syntax = None;
    let mut level = None;
    let mut ordered = None;
    let mut start = None;
    let mut tight = None;
    let mut checked = None;
    let mut attributes = BTreeMap::new();
    let mut text = None;

    let kind_tag = match &node.kind {
        NodeKind::Paragraph => "paragraph".to_string(),
        NodeKind::Heading { level: l } => {
            level = Some(*l);
            "heading".to_string()
        }
        NodeKind::Text { .. } => {
            text = doc.display_text(id).map(|c| c.into_owned());
            "text".to_string()
        }
        NodeKind::Emphasis => "emphasis".to_string(),
        NodeKind::Strong => "strong".to_string(),
        NodeKind::Strikethrough => "strikethrough".to_string(),
        NodeKind::Link {
            destination: d,
            title: t,
            pending,
            ..
        } => {
            destination = d.clone();
            title = t.clone();
            if *pending {
                "link_pending".to_string()
            } else {
                "link".to_string()
            }
        }
        NodeKind::Image {
            destination: d,
            title: t,
            pending,
            ..
        } => {
            destination = d.clone();
            title = t.clone();
            text = doc.display_text(id).map(|c| c.into_owned());
            if *pending {
                "image_pending".to_string()
            } else {
                "image".to_string()
            }
        }
        NodeKind::InlineCode { .. } => {
            text = doc.display_text(id).map(|c| c.into_owned());
            "inline_code".to_string()
        }
        NodeKind::CodeBlock {
            info: i, syntax, ..
        } => {
            info = i.clone();
            code_syntax = Some(format!("{syntax:?}"));
            text = doc.display_text(id).map(|c| c.into_owned());
            "code_block".to_string()
        }
        NodeKind::List {
            ordered: o,
            start: s,
            tight: tg,
        } => {
            ordered = Some(*o);
            start = *s;
            tight = Some(*tg);
            "list".to_string()
        }
        NodeKind::ListItem { checked: c } => {
            checked = *c;
            "list_item".to_string()
        }
        NodeKind::BlockQuote { style } => format!("blockquote:{style:?}"),
        NodeKind::ThematicBreak => "thematic_break".to_string(),
        NodeKind::Table { alignments } => format!("table:{alignments:?}"),
        NodeKind::TableHead => "table_head".to_string(),
        NodeKind::TableBody => "table_body".to_string(),
        NodeKind::TableRow => "table_row".to_string(),
        NodeKind::TableCell { column } => format!("table_cell:{column}"),
        NodeKind::Html { block, .. } => {
            text = doc.display_text(id).map(|c| c.into_owned());
            format!("html:{block}")
        }
        NodeKind::Math { display, .. } => {
            text = doc.display_text(id).map(|c| c.into_owned());
            format!("math:{display}")
        }
        NodeKind::FootnoteDefinition { label, .. } => format!("footnote_def:{label}"),
        NodeKind::FootnoteReference { label, resource } => {
            format!("footnote_ref:{label}:{}", resource.is_some())
        }
        NodeKind::CitationDefinition { key, .. } => format!("citation_def:{key}"),
        NodeKind::CitationReference { key, resource } => {
            format!("citation_ref:{key}:{}", resource.is_some())
        }
        NodeKind::SoftBreak => "soft_break".to_string(),
        NodeKind::HardBreak => "hard_break".to_string(),
        NodeKind::Custom {
            name,
            opaque,
            attributes: attrs,
        } => {
            attributes = attrs.clone();
            format!("custom:{name}:{opaque}")
        }
    };

    NormalizedNode {
        kind_tag,
        text,
        destination,
        title,
        info,
        code_syntax,
        resource_summary: node.kind.referenced_resource().map(|id| {
            let resource = doc
                .resource(id)
                .expect("node resource must exist in document");
            format!("{:?}", resource.kind)
        }),
        level,
        ordered,
        start,
        tight,
        checked,
        attributes,
        source: (node.source.start, node.source.end),
        body: (node.body.start, node.body.end),
        closed: node.is_closed(),
        children: node
            .children
            .iter()
            .map(|&child| normalize_node(doc, child))
            .collect(),
    }
}

fn build_stream(
    custom_blocks: &[CustomBlockSpec],
    limits: Limits,
    tail_repair: Option<TailRepairOptions>,
) -> MdStream {
    let mut builder = MdStream::builder().limits(limits);
    for spec in custom_blocks {
        builder = builder.custom_block(spec.clone());
    }
    if let Some(repair) = tail_repair {
        builder = builder.tail_repair(repair);
    }
    builder.build().expect("valid stream builder")
}

/// Compare a fully projected live prefix with a fresh one-shot stream in the same configuration.
pub fn assert_live_prefix_matches(
    stream: &MdStream,
    custom: &[CustomBlockSpec],
    limits: Limits,
    tail_repair: Option<TailRepairOptions>,
) {
    let doc = stream.document();
    assert!(!doc.is_finished(), "expected a live stream");
    if !doc.pending_source().is_empty() {
        return;
    }

    let mut one_shot = build_stream(custom, limits, tail_repair);
    one_shot
        .push(doc.source())
        .expect("one-shot push must succeed");
    if !one_shot.document().pending_source().is_empty() {
        one_shot.flush().expect("one-shot flush must succeed");
    }
    assert!(one_shot.document().pending_source().is_empty());
    assert_document_invariants(doc);
    assert_document_invariants(one_shot.document());
    assert_eq!(
        normalize_document(doc),
        normalize_document(one_shot.document()),
        "live projection diverged for prefix {:?}",
        doc.source(),
    );
}

/// Run `chunks` through a fresh [`MdStream`] and verify structural invariants at every step.
pub fn run_schedule(
    chunks: &[&str],
    custom_blocks: &[CustomBlockSpec],
    limits: Limits,
    tail_repair: Option<TailRepairOptions>,
    flush_every: Option<usize>,
) -> Document {
    let mut stream = build_stream(custom_blocks, limits, tail_repair);

    for (idx, chunk) in chunks.iter().enumerate() {
        stream.push(chunk).expect("push must succeed");
        assert_document_invariants(stream.document());
        if let Some(every) = flush_every {
            if every > 0 && (idx + 1) % every == 0 {
                stream.flush().expect("flush must succeed");
                assert_document_invariants(stream.document());
            }
        }
    }
    stream.finish().expect("finish must succeed");
    assert_document_invariants(stream.document());
    assert!(stream.document().is_finished());
    assert!(stream.document().pending_source().is_empty());
    stream.document().clone()
}

pub fn assert_document_invariants(doc: &Document) {
    let src = doc.source();
    assert!(
        doc.projection_cursor() <= src.len(),
        "projection_cursor {} exceeds source len {}",
        doc.projection_cursor(),
        src.len()
    );
    assert!(src.is_char_boundary(doc.projection_cursor()));
    for node in doc.nodes() {
        assert!(
            node.source.start <= node.source.end && node.source.end <= src.len(),
            "invalid node.source {:?} for source len {}",
            node.source,
            src.len()
        );
        assert!(
            src.is_char_boundary(node.source.start) && src.is_char_boundary(node.source.end),
            "node.source {:?} not on UTF-8 char boundary",
            node.source
        );
        assert!(
            node.body.start <= node.body.end && node.body.end <= src.len(),
            "invalid node.body {:?} for source len {}",
            node.body,
            src.len()
        );
        assert!(
            src.is_char_boundary(node.body.start) && src.is_char_boundary(node.body.end),
            "node.body {:?} not on UTF-8 char boundary",
            node.body
        );
        for &child in &node.children {
            assert!(
                doc.node(child).is_some(),
                "dangling child {child} in parent {}",
                node.id
            );
        }
    }
}

/// Independent oracle rendering a `Document`'s final tree directly via `pulldown-cmark` to verify
/// that `mdstream` does not merely agree with itself on wrong semantics (e.g. `[read [draft]](/url)`).
pub fn pulldown_oracle_links(markdown: &str) -> Vec<(String, String)> {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_GFM;
    let mut links = Vec::new();
    for ev in Parser::new_ext(markdown, opts) {
        if let Event::Start(Tag::Link {
            dest_url, title, ..
        }) = ev
        {
            links.push((dest_url.into_string(), title.into_string()));
        }
    }
    links
}

pub fn document_links(doc: &Document) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for &root in doc.roots() {
        collect_links(doc, root, &mut out);
    }
    out
}

fn collect_links(doc: &Document, id: NodeId, out: &mut Vec<(String, String)>) {
    let Some(node) = doc.node(id) else { return };
    match &node.kind {
        NodeKind::Link {
            destination: Some(dest),
            title,
            pending: false,
            ..
        } => {
            out.push((dest.clone(), title.clone().unwrap_or_default()));
        }
        NodeKind::CitationReference {
            resource: Some(rid),
            ..
        } => {
            if let Some(res) = doc.resource(*rid) {
                if let ResourceKind::Citation {
                    destination, title, ..
                } = &res.kind
                {
                    out.push((destination.clone(), title.clone().unwrap_or_default()));
                }
            }
        }
        _ => {}
    }
    for &child in &node.children {
        collect_links(doc, child, out);
    }
}
