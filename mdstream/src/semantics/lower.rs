use std::{collections::BTreeSet, ops::Range};

use pulldown_cmark::{Event, Parser, Tag};

use crate::{
    CodeBlockSyntax, Document, LimitKind, LinkStyle, NodeKind, ResourceId, ResourceKind,
    SemanticText, StreamError, StreamMetrics,
    custom::{CustomBlockSpec, CustomScan, CustomStartContext, scan_custom_blocks},
    frontier::RootSummary,
    repair::{PENDING_IMAGE_SENTINEL, PENDING_LINK_SENTINEL, RepairedTail, repair_markdown_tail},
};

use super::{
    CompilerEngine, check_limit,
    index::{
        Definitions, Dependency, LinkDefinition, ResourceDrafts, ResourceKey,
        earliest_unclaimed_definition, extract_links, link_style, non_empty, normalize_label,
        parse_citation_key, reference_label,
    },
    parser_options,
};

pub(super) struct Projection {
    pub(super) roots: Vec<DraftRoot>,
    pub(super) base: usize,
    pub(super) context: CustomStartContext,
    pub(super) unclosed_custom_start: Option<usize>,
    pub(super) earliest_unclaimed_def_start: Option<usize>,
}

pub(super) struct DraftRoot {
    pub(super) node: DraftNode,
    pub(super) dependencies: BTreeSet<Dependency>,
}

pub(super) struct DraftNode {
    pub(super) kind: NodeKind,
    pub(super) source: Range<usize>,
    pub(super) body: Range<usize>,
    pub(super) closed: bool,
    pub(super) children: Vec<Self>,
}

impl DraftNode {
    fn subtree_size(&self) -> usize {
        1 + self.children.iter().map(Self::subtree_size).sum::<usize>()
    }

    fn new(kind: NodeKind, source: Range<usize>) -> Self {
        Self {
            kind,
            body: source.clone(),
            source,
            closed: true,
            children: Vec::new(),
        }
    }

    fn container(kind: NodeKind, source: Range<usize>, children: Vec<Self>) -> Self {
        Self {
            children,
            ..Self::new(kind, source)
        }
    }

    pub(super) fn summary(&self) -> RootSummary {
        RootSummary {
            source: self.source.clone(),
            closed: self.closed,
            is_container_or_list: matches!(
                self.kind,
                NodeKind::BlockQuote { .. } | NodeKind::List { .. }
            ),
            is_footnote_def: matches!(self.kind, NodeKind::FootnoteDefinition { .. }),
            is_table: matches!(self.kind, NodeKind::Table { .. }),
            is_paragraph: matches!(self.kind, NodeKind::Paragraph),
            is_fenced_code: matches!(
                self.kind,
                NodeKind::CodeBlock {
                    syntax: CodeBlockSyntax::Fenced { .. },
                    ..
                }
            ),
            is_html_block: matches!(self.kind, NodeKind::Html { block: true, .. }),
            is_custom: matches!(self.kind, NodeKind::Custom { .. }),
        }
    }
}

enum Part {
    Markdown(Range<usize>),
    Custom { index: usize, body: Vec<Part> },
}

fn partition(
    range: Range<usize>,
    children: &[usize],
    scan: &CustomScan,
    specs: &[CustomBlockSpec],
) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut cursor = range.start;
    for &index in children {
        let block = &scan.blocks[index];
        if cursor < block.source.start {
            parts.push(Part::Markdown(cursor..block.source.start));
        }
        let body = if specs[block.spec_index].opaque {
            Vec::new()
        } else {
            partition(block.body.clone(), &block.children, scan, specs)
        };
        parts.push(Part::Custom { index, body });
        cursor = block.source.end;
    }
    if cursor < range.end {
        parts.push(Part::Markdown(cursor..range.end));
    }
    parts
}

pub(super) struct Compilation<'a> {
    engine: &'a CompilerEngine,
    doc: &'a Document,
    finishing: bool,
    repaired: bool,
    pub(super) next_ref_budget: Option<usize>,
    draft_nodes: usize,
    pub(super) resources: ResourceDrafts,
    pub(super) metrics: StreamMetrics,
}

pub(super) struct CompilationResult {
    pub(super) resources: ResourceDrafts,
    pub(super) metrics: StreamMetrics,
    pub(super) finishing: bool,
    pub(super) repaired: bool,
    pub(super) next_ref_budget: Option<usize>,
}

impl<'a> Compilation<'a> {
    pub(super) fn new(engine: &'a CompilerEngine, doc: &'a Document, finishing: bool) -> Self {
        Self {
            engine,
            doc,
            finishing,
            repaired: false,
            next_ref_budget: None,
            draft_nodes: 0,
            metrics: engine.metrics,
            resources: engine.resources.drafts(),
        }
    }

    pub(super) fn into_parts(self) -> CompilationResult {
        CompilationResult {
            resources: self.resources,
            metrics: self.metrics,
            finishing: self.finishing,
            repaired: self.repaired,
            next_ref_budget: self.next_ref_budget,
        }
    }

    fn record_parse(&mut self, bytes: usize) {
        self.metrics.parse_passes += 1;
        self.metrics.parsed_source_bytes += bytes as u64;
    }

    fn count_draft_nodes(&mut self, count: usize) -> Result<(), StreamError> {
        self.draft_nodes = self.draft_nodes.saturating_add(count);
        check_limit(
            LimitKind::Nodes,
            self.engine.limits.max_nodes,
            self.draft_nodes,
        )
    }

    fn resource(&mut self, key: ResourceKey, kind: ResourceKind) -> ResourceId {
        self.resources
            .intern(key, kind, self.doc, &self.engine.resources)
    }

    fn footnote_resource(&mut self, label: &str) -> ResourceId {
        self.resource(
            ResourceKey::Definition(Dependency::Footnote(label.to_owned())),
            ResourceKind::Footnote {
                label: label.to_owned(),
            },
        )
    }

    pub(super) fn project(
        &mut self,
        range: Range<usize>,
        context: CustomStartContext,
        definitions: &mut Definitions<'_>,
        primary: bool,
    ) -> Result<Projection, StreamError> {
        self.draft_nodes = 0;
        let source = &self.doc.source;
        let mut scan = scan_custom_blocks(
            &source[range.clone()],
            &self.engine.custom_blocks,
            context,
            &self.engine.limits,
            self.finishing,
        )?;
        self.metrics.custom_scan_bytes += scan.scanned_bytes as u64;
        for block in &mut scan.blocks {
            block.source = shift(block.source.clone(), range.start);
            block.body = shift(block.body.clone(), range.start);
        }
        let parts = partition(
            range.clone(),
            &scan.roots,
            &scan,
            &self.engine.custom_blocks,
        );
        if primary && !scan.roots.is_empty() {
            // Cross-segment definitions must be visible in both directions before inline parsing.
            self.discover_parts(&parts, definitions);
        }
        let tail = match parts.last() {
            Some(Part::Markdown(tail)) if !self.finishing && primary => Some(tail.clone()),
            _ => None,
        };
        let repair = tail.as_ref().and_then(|tail| {
            self.engine.tail_repair.as_ref().map(|options| {
                (
                    tail.start,
                    repair_markdown_tail(&source[tail.clone()], options),
                )
            })
        });
        let mut hits = Vec::new();
        let nodes = self.lower_parts(
            parts,
            &scan,
            definitions,
            repair.as_ref(),
            &mut hits,
            primary,
        )?;
        hits.sort_unstable_by_key(|(offset, _)| *offset);
        let roots = nodes
            .into_iter()
            .map(|node| {
                let first = hits.partition_point(|(offset, _)| *offset < node.source.start);
                let last = hits.partition_point(|(offset, _)| *offset < node.source.end);
                let dependencies = hits[first..last]
                    .iter()
                    .map(|(_, label)| label.clone())
                    .collect();
                DraftRoot { node, dependencies }
            })
            .collect();
        let earliest_unclaimed_def_start = tail
            .and_then(|tail| earliest_unclaimed_definition(source, tail, &definitions.frontier));
        Ok(Projection {
            roots,
            base: range.start,
            context,
            unclosed_custom_start: scan.unclosed_start.map(|start| start + range.start),
            earliest_unclaimed_def_start,
        })
    }

    fn discover_parts(&mut self, parts: &[Part], definitions: &mut Definitions<'_>) {
        for part in parts {
            match part {
                Part::Markdown(range) => {
                    for (label, definition) in self.discover_markdown(range.clone(), definitions) {
                        definitions.insert_link(label, definition);
                    }
                }
                Part::Custom { body, .. } => self.discover_parts(body, definitions),
            }
        }
    }

    fn discover_markdown(
        &mut self,
        range: Range<usize>,
        definitions: &mut Definitions<'_>,
    ) -> Vec<(String, LinkDefinition)> {
        let raw = &self.doc.source[range.clone()];
        self.record_parse(raw.len());
        let parser = Parser::new_ext(raw, parser_options());
        let links = extract_links(parser.reference_definitions(), |span| {
            shift(span, range.start)
        });
        if raw.contains("[^") {
            for (event, span) in parser.into_offset_iter() {
                if let Event::Start(Tag::FootnoteDefinition(label)) = event {
                    definitions.insert_footnote(normalize_label(&label), shift(span, range.start));
                }
            }
        }
        links
    }

    fn lower_parts(
        &mut self,
        parts: Vec<Part>,
        scan: &CustomScan,
        definitions: &mut Definitions<'_>,
        repair: Option<&(usize, RepairedTail)>,
        hits: &mut Vec<(usize, Dependency)>,
        primary: bool,
    ) -> Result<Vec<DraftNode>, StreamError> {
        let mut nodes = Vec::new();
        for part in parts {
            match part {
                Part::Markdown(range) => {
                    let repaired = repair
                        .filter(|(base, _)| *base == range.start)
                        .map(|(_, tail)| tail);
                    nodes.extend(self.lower_markdown(
                        range,
                        repaired,
                        definitions,
                        hits,
                        primary,
                    )?);
                }
                Part::Custom { index, body } => {
                    let block = &scan.blocks[index];
                    let spec = &self.engine.custom_blocks[block.spec_index];
                    self.count_draft_nodes(1)?;
                    let children = if spec.opaque && !block.body.is_empty() {
                        self.count_draft_nodes(1)?;
                        vec![DraftNode::new(
                            NodeKind::Text {
                                text: SemanticText::Source,
                            },
                            block.body.clone(),
                        )]
                    } else {
                        self.lower_parts(body, scan, definitions, None, hits, primary)?
                    };
                    nodes.push(DraftNode {
                        kind: NodeKind::Custom {
                            name: spec.name.clone(),
                            opaque: spec.opaque,
                            attributes: block.attributes.clone(),
                        },
                        source: block.source.clone(),
                        body: block.body.clone(),
                        closed: block.closed,
                        children,
                    });
                }
            }
        }
        Ok(nodes)
    }

    fn lower_link(
        &mut self,
        tag: Tag<'_>,
        span: &Range<usize>,
        mapped: &Range<usize>,
        input: &MarkdownInput<'_>,
        known: &Definitions<'_>,
    ) -> NodeKind {
        let image = matches!(tag, Tag::Image { .. });
        let (link_type, url, title, label) = match tag {
            Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }
            | Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            } => (link_type, dest_url, title, id),
            _ => unreachable!("link or image tag"),
        };
        let mut style = link_style(link_type);
        let mut reference_label = reference_label(link_type, &label);
        let sentinel = if image {
            PENDING_IMAGE_SENTINEL
        } else {
            PENDING_LINK_SENTINEL
        };
        let pending = url.as_ref() == sentinel
            && input.repaired.is_some()
            && self.doc.source.get(mapped.clone()) != input.text.get(span.clone());
        let (destination, title, resource) = if pending {
            style = LinkStyle::Inline;
            reference_label = None;
            (None, None, None)
        } else {
            let earlier = reference_label
                .as_ref()
                .and_then(|label| known.link(label))
                .filter(|def| def.source.start < input.base);
            let (destination, title) = earlier.map_or_else(
                || (url.into_string(), non_empty(title.as_ref())),
                |def| (def.destination.clone(), def.title.clone()),
            );
            let key = reference_label
                .as_ref()
                .map_or(ResourceKey::Inline(mapped.start), |label| {
                    ResourceKey::Definition(Dependency::Link(label.clone()))
                });
            if let Some(citation) = reference_label.as_deref().and_then(parse_citation_key) {
                let resource = self.resource(
                    key,
                    ResourceKind::Citation {
                        key: citation.to_owned(),
                        destination: destination.clone(),
                        title: title.clone(),
                    },
                );
                if !image {
                    return NodeKind::CitationReference {
                        key: citation.to_owned(),
                        resource: Some(resource),
                    };
                }
                return NodeKind::Image {
                    destination: Some(destination),
                    title,
                    resource: Some(resource),
                    reference_label,
                    style,
                    alt: SemanticText::Source,
                    pending: false,
                };
            }
            let resource = self.resource(
                key,
                ResourceKind::Link {
                    destination: destination.clone(),
                    title: title.clone(),
                },
            );
            (Some(destination), title, Some(resource))
        };
        if image {
            NodeKind::Image {
                destination,
                title,
                resource,
                reference_label,
                style,
                alt: SemanticText::Source,
                pending,
            }
        } else {
            NodeKind::Link {
                destination,
                title,
                resource,
                reference_label,
                style,
                pending,
            }
        }
    }
}
fn shift(range: Range<usize>, base: usize) -> Range<usize> {
    range.start + base..range.end + base
}

struct MarkdownInput<'a> {
    text: &'a str,
    raw: &'a str,
    base: usize,
    prefix_len: usize,
    repaired: Option<&'a RepairedTail>,
}

impl MarkdownInput<'_> {
    fn map(&self, range: Range<usize>) -> Range<usize> {
        let range = range.start - self.prefix_len..range.end - self.prefix_len;
        let range = match self.repaired {
            Some(tail) => tail.map_range(self.raw, range),
            None => range,
        };
        shift(range, self.base)
    }

    fn has_synthetic_suffix(&self, span: &Range<usize>) -> bool {
        self.repaired.is_some_and(|tail| {
            let end = span.end - self.prefix_len;
            tail.segments.iter().any(|segment| {
                segment.raw.is_empty()
                    && segment.repaired.start < end
                    && end <= segment.repaired.end
            })
        })
    }
}

mod markdown {
    use std::{mem, ops::Range};

    use pulldown_cmark::{Alignment, BrokenLink, CodeBlockKind, Event, Parser, Tag};

    use crate::{
        BlockQuoteKind, CodeBlockSyntax, CodeFenceMarker, LimitKind, LinkStyle, NodeKind,
        ResourceKind, SemanticText, StreamError, TableAlignment,
        frontier::{fenced_code_is_explicitly_closed, is_commonmark_blank_line},
        repair::RepairedTail,
    };

    use super::{
        super::index::{
            Definitions, Dependency, ResourceKey, event_dependency, extract_links,
            footnote_mentions, footnote_preamble, is_reference_link, link_style, non_empty,
            normalize_label, normalize_table_footnote, parse_citation_key,
        },
        Compilation, DraftNode, MarkdownInput, check_limit, parser_options,
    };

    impl Compilation<'_> {
        pub(in crate::semantics) fn lower_markdown(
            &mut self,
            range: Range<usize>,
            repaired: Option<&RepairedTail>,
            definitions: &mut Definitions<'_>,
            hits: &mut Vec<(usize, Dependency)>,
            primary: bool,
        ) -> Result<Vec<DraftNode>, StreamError> {
            let source = &self.doc.source;
            let raw = &source[range.clone()];
            let repaired = repaired.filter(|tail| tail.text != raw);
            self.repaired |= repaired.is_some();
            let canonical_links =
                repaired.map(|_| self.discover_markdown(range.clone(), definitions));
            if let Some(links) = &canonical_links {
                for (label, definition) in links {
                    definitions.insert_link(label.clone(), definition.clone());
                }
            }
            let markdown = repaired.map_or(raw, |tail| tail.text.as_str());
            let mut prefixed = footnote_preamble(markdown, &range, definitions);
            let prefix_len = prefixed.len();
            let text = if prefixed.is_empty() {
                markdown
            } else {
                prefixed.push_str(markdown);
                &prefixed
            };
            let input = MarkdownInput {
                text,
                raw,
                base: range.start,
                prefix_len,
                repaired,
            };
            self.record_parse(raw.len());
            let mut callback_hits = Vec::new();
            let known = &*definitions;
            let callback = |broken: BrokenLink<'_>| {
                if broken.span.start < input.prefix_len {
                    return None;
                }
                let label = normalize_label(&broken.reference);
                let target = known.link(&label);
                let pair = target.map(|def| {
                    (
                        def.destination.clone().into(),
                        def.title.clone().unwrap_or_default().into(),
                    )
                });
                callback_hits.push((input.map(broken.span).start, Dependency::Link(label)));
                pair
            };
            let parser =
                Parser::new_with_broken_link_callback(text, parser_options(), Some(callback));
            let mut links = canonical_links.unwrap_or_else(|| {
                extract_links(parser.reference_definitions(), |span| input.map(span))
            });
            // RefDefs iterates a hash map. Assign citation IDs and emit nodes in source order.
            links.sort_unstable_by_key(|(_, definition)| definition.source.start);
            let mut lower = Lowering::default();
            let may_have_footnotes = raw.contains("[^");
            let mut expanded_bytes = 0usize;
            for (event, mut span) in parser.into_offset_iter() {
                if span.start < prefix_len {
                    continue;
                }
                if matches!(&event, Event::Start(Tag::Link { link_type, .. } | Tag::Image { link_type, .. }) if link_style(*link_type) == LinkStyle::Collapsed)
                    && text[span.end..].starts_with("[]")
                {
                    span.end += 2;
                }
                let mapped = input.map(span.clone());
                if let Event::Start(
                    Tag::Link {
                        link_type,
                        dest_url,
                        title,
                        ..
                    }
                    | Tag::Image {
                        link_type,
                        dest_url,
                        title,
                        ..
                    },
                ) = &event
                {
                    if is_reference_link(*link_type) {
                        expanded_bytes =
                            expanded_bytes.saturating_add(dest_url.len() + title.len());
                    }
                }
                if let Some(dep) = event_dependency(&event) {
                    hits.push((mapped.start, dep));
                }
                if may_have_footnotes && matches!(event, Event::Start(Tag::TableCell)) {
                    lower.table_cells.push(mapped.clone());
                }
                if may_have_footnotes && protected_footnote_context(&event) {
                    let end = if matches!(event, Event::Start(Tag::FootnoteDefinition(_))) {
                        (mapped.start + 2).min(mapped.end)
                    } else {
                        mapped.end
                    };
                    lower.footnote_literals.push(mapped.start..end);
                }
                if lower.collect(&event, &mapped) {
                    continue;
                }
                match event {
                    Event::Text(text) => lower.text(text.as_ref(), mapped),
                    event => {
                        self.count_draft_nodes(lower.flush_text(source))?;
                        self.lower_event(event, span, mapped, &input, known, &mut lower)?;
                    }
                }
            }
            self.count_draft_nodes(lower.flush_text(source))?;
            // Pulldown stops looking up references once expanded destinations/titles exhaust its
            // input-sized budget. The next reference can resolve only once that cost is covered.
            if expanded_bytes >= text.len().max(100_000) {
                let next = expanded_bytes.saturating_add(1);
                self.next_ref_budget = self.next_ref_budget.into_iter().chain(Some(next)).min();
            }
            hits.extend(callback_hits);
            lower
                .footnote_literals
                .sort_unstable_by_key(|span| span.start);
            for (offset, label) in footnote_mentions(raw) {
                let offset = range.start + offset;
                let index = lower
                    .footnote_literals
                    .partition_point(|span| span.start <= offset);
                if index == 0 || !lower.footnote_literals[index - 1].contains(&offset) {
                    let cell = lower
                        .table_cells
                        .partition_point(|span| span.start <= offset);
                    let label = if cell > 0 && lower.table_cells[cell - 1].contains(&offset) {
                        normalize_table_footnote(label)
                    } else {
                        normalize_label(label)
                    };
                    hits.push((offset, Dependency::Footnote(label)));
                }
            }
            if primary && repaired.is_none() {
                for (label, span) in lower.footnotes {
                    definitions.insert_footnote(label, span);
                }
            }
            let mut citations = Vec::new();
            for (label, definition) in links {
                let wins = definitions
                    .link(&label)
                    .is_none_or(|old| definition.source.start <= old.source.start);
                if wins {
                    if let Some(key) = parse_citation_key(&label) {
                        self.count_draft_nodes(1)?;
                        let resource = self.resource(
                            ResourceKey::Definition(Dependency::Link(label.clone())),
                            ResourceKind::Citation {
                                key: key.to_owned(),
                                destination: definition.destination.clone(),
                                title: definition.title.clone(),
                            },
                        );
                        citations.push(DraftNode::new(
                            NodeKind::CitationDefinition {
                                key: key.to_owned(),
                                resource,
                            },
                            definition.source.clone(),
                        ));
                    }
                    if primary {
                        definitions.insert_link(label, definition);
                    }
                }
            }
            merge_citations(
                &mut lower.roots,
                &mut citations.into_iter().peekable(),
                range.end,
            );
            Ok(lower.roots)
        }

        fn lower_event(
            &mut self,
            event: Event<'_>,
            span: Range<usize>,
            mapped: Range<usize>,
            input: &MarkdownInput<'_>,
            known: &Definitions<'_>,
            lower: &mut Lowering,
        ) -> Result<(), StreamError> {
            let source = &self.doc.source;
            let node = match event {
                Event::Start(tag) => {
                    if lower.image_depth == 0 {
                        self.count_draft_nodes(1)?;
                    }
                    if matches!(tag, Tag::Image { .. }) {
                        lower.image_depth += 1;
                    }
                    check_limit(
                        LimitKind::Depth,
                        self.engine.limits.max_depth,
                        lower.stack.len() + 1,
                    )?;
                    if let Tag::FootnoteDefinition(label) = &tag {
                        lower
                            .footnotes
                            .push((normalize_label(label), mapped.clone()));
                    }
                    let (kind, closed) = self.lower_tag(tag, &span, &mapped, input, known, lower);
                    if matches!(kind, NodeKind::BlockQuote { .. }) {
                        lower.quote_depth += 1;
                    }
                    lower.stack.push(Frame::new(DraftNode {
                        closed,
                        ..DraftNode::new(kind, mapped)
                    }));
                    return Ok(());
                }
                Event::End(_) => {
                    let frame = lower.stack.pop().expect("balanced Markdown events");
                    if matches!(frame.node.kind, NodeKind::BlockQuote { .. }) {
                        lower.quote_depth -= 1;
                    }
                    let image = matches!(frame.node.kind, NodeKind::Image { .. });
                    if image {
                        lower.image_depth -= 1;
                    }
                    if matches!(
                        frame.node.kind,
                        NodeKind::TableHead | NodeKind::Table { .. }
                    ) {
                        self.count_draft_nodes(1)?;
                    }
                    let node = frame.finish(source, lower.quote_depth);
                    if image && lower.image_depth == 0 {
                        // Alts without links discard their draft children. Charge only retained nodes.
                        self.count_draft_nodes(
                            node.children.iter().map(DraftNode::subtree_size).sum(),
                        )?;
                    }
                    lower.push(node);
                    return Ok(());
                }
                Event::Code(text) => {
                    let raw = &input.text[span.clone()];
                    let ticks = raw.bytes().take_while(|&byte| byte == b'`').count();
                    let mut body = span.start + ticks..span.end - ticks;
                    if let Some(inner) = input.text[body.clone()]
                        .strip_prefix(' ')
                        .and_then(|inner| inner.strip_suffix(' '))
                    {
                        if inner == text.as_ref() {
                            body.start += 1;
                            body.end -= 1;
                        }
                    }
                    let body = input.map(body);
                    let kind = NodeKind::InlineCode {
                        text: semantic_text(source, &body, text.as_ref()),
                    };
                    DraftNode {
                        body,
                        closed: !input.has_synthetic_suffix(&span),
                        ..DraftNode::new(kind, mapped)
                    }
                }
                Event::InlineMath(ref text) | Event::DisplayMath(ref text) => {
                    let display = matches!(event, Event::DisplayMath(_));
                    let delimiter = if display { 2 } else { 1 };
                    let body = input.map(span.start + delimiter..span.end - delimiter);
                    let kind = NodeKind::Math {
                        display,
                        text: semantic_text(source, &body, text.as_ref()),
                    };
                    DraftNode {
                        body,
                        closed: !input.has_synthetic_suffix(&span),
                        ..DraftNode::new(kind, mapped)
                    }
                }
                Event::Html(text) | Event::InlineHtml(text) => {
                    let kind = NodeKind::Html {
                        block: false,
                        text: semantic_text(source, &mapped, text.as_ref()),
                    };
                    DraftNode::new(kind, mapped)
                }
                Event::FootnoteReference(label) => {
                    // With GFM footnotes, pulldown emits this event only for a known definition.
                    let label = normalize_label(&label);
                    let resource = Some(self.footnote_resource(&label));
                    DraftNode::new(NodeKind::FootnoteReference { label, resource }, mapped)
                }
                Event::Rule => DraftNode::new(NodeKind::ThematicBreak, mapped),
                Event::SoftBreak => DraftNode::new(NodeKind::SoftBreak, mapped),
                Event::HardBreak => DraftNode::new(NodeKind::HardBreak, mapped),
                Event::TaskListMarker(checked) => {
                    for frame in lower.stack.iter_mut().rev() {
                        if let NodeKind::ListItem { checked: current } = &mut frame.node.kind {
                            *current = Some(checked);
                            break;
                        }
                    }
                    return Ok(());
                }
                Event::Text(_) => unreachable!("text runs are handled before lowering events"),
            };
            if lower.image_depth == 0 {
                self.count_draft_nodes(1)?;
            }
            lower.push(node);
            Ok(())
        }

        fn lower_tag(
            &mut self,
            tag: Tag<'_>,
            span: &Range<usize>,
            mapped: &Range<usize>,
            input: &MarkdownInput<'_>,
            known: &Definitions<'_>,
            lower: &Lowering,
        ) -> (NodeKind, bool) {
            let mut closed = !matches!(tag, Tag::Emphasis | Tag::Strong | Tag::Strikethrough)
                || !input.has_synthetic_suffix(span);
            let node = match tag {
                Tag::Heading { level, .. } => NodeKind::Heading { level: level as u8 },
                Tag::BlockQuote(style) => NodeKind::BlockQuote {
                    style: block_quote_kind(style),
                },
                Tag::CodeBlock(kind) => {
                    let (syntax, info) = match kind {
                        CodeBlockKind::Indented => {
                            closed = self.finishing || !is_trailing(&self.doc.source, mapped.end);
                            (CodeBlockSyntax::Indented, None)
                        }
                        CodeBlockKind::Fenced(info) => {
                            // The parser's fenced block starts at the marker, after container prefixes.
                            let bytes = self.doc.source[mapped.clone()].as_bytes();
                            let marker = if bytes.first() == Some(&b'~') {
                                CodeFenceMarker::Tilde
                            } else {
                                CodeFenceMarker::Backtick
                            };
                            let length = bytes
                                .iter()
                                .take_while(|byte| Some(**byte) == bytes.first().copied())
                                .count() as u32;
                            closed = fenced_code_is_explicitly_closed(
                                &self.doc.source,
                                mapped.clone(),
                                lower
                                    .stack
                                    .iter()
                                    .map(|frame| (&frame.node.kind, frame.node.source.start)),
                                marker,
                                length,
                                self.finishing,
                            );
                            (
                                CodeBlockSyntax::Fenced { marker, length },
                                non_empty(info.as_ref()),
                            )
                        }
                    };
                    NodeKind::CodeBlock {
                        syntax,
                        info,
                        text: SemanticText::Source,
                    }
                }
                Tag::List(start) => NodeKind::List {
                    ordered: start.is_some(),
                    start,
                    tight: true,
                },
                Tag::Item => NodeKind::ListItem { checked: None },
                Tag::FootnoteDefinition(label) => {
                    let label = normalize_label(&label);
                    let resource = self.footnote_resource(&label);
                    NodeKind::FootnoteDefinition { label, resource }
                }
                Tag::Table(alignments) => NodeKind::Table {
                    alignments: alignments.into_iter().map(table_alignment).collect(),
                },
                Tag::TableHead => NodeKind::TableHead,
                Tag::TableRow => NodeKind::TableRow,
                Tag::TableCell => NodeKind::TableCell {
                    column: lower
                        .stack
                        .last()
                        .map_or(0, |row| row.node.children.len() as u32),
                },
                Tag::Emphasis => NodeKind::Emphasis,
                Tag::Strong => NodeKind::Strong,
                Tag::Strikethrough => NodeKind::Strikethrough,
                Tag::HtmlBlock => NodeKind::Html {
                    block: true,
                    text: SemanticText::Source,
                },
                Tag::Link { .. } | Tag::Image { .. } => {
                    let kind = self.lower_link(tag, span, mapped, input, known);
                    closed = !matches!(
                        kind,
                        NodeKind::Link { pending: true, .. }
                            | NodeKind::Image { pending: true, .. }
                    );
                    kind
                }
                Tag::Paragraph
                | Tag::MetadataBlock(_)
                | Tag::DefinitionList
                | Tag::DefinitionListTitle
                | Tag::DefinitionListDefinition
                | Tag::Superscript
                | Tag::Subscript => NodeKind::Paragraph,
            };
            (node, closed)
        }
    }

    fn protected_footnote_context(event: &Event<'_>) -> bool {
        matches!(
            event,
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::FootnoteDefinition(_))
                | Event::Code(_)
                | Event::InlineHtml(_)
                | Event::InlineMath(_)
                | Event::DisplayMath(_)
        )
    }
    fn block_quote_kind(kind: Option<pulldown_cmark::BlockQuoteKind>) -> BlockQuoteKind {
        use pulldown_cmark::BlockQuoteKind as Kind;
        match kind {
            None => BlockQuoteKind::Plain,
            Some(Kind::Note) => BlockQuoteKind::Note,
            Some(Kind::Tip) => BlockQuoteKind::Tip,
            Some(Kind::Important) => BlockQuoteKind::Important,
            Some(Kind::Warning) => BlockQuoteKind::Warning,
            Some(Kind::Caution) => BlockQuoteKind::Caution,
        }
    }

    fn table_alignment(alignment: Alignment) -> TableAlignment {
        match alignment {
            Alignment::None => TableAlignment::None,
            Alignment::Left => TableAlignment::Left,
            Alignment::Center => TableAlignment::Center,
            Alignment::Right => TableAlignment::Right,
        }
    }

    fn is_trailing(source: &str, end: usize) -> bool {
        source[end..]
            .split_inclusive('\n')
            .all(is_commonmark_blank_line)
    }

    fn semantic_text(source: &str, body: &Range<usize>, text: &str) -> SemanticText {
        // Keep canonical offsets while applying CommonMark's NUL replacement to display text.
        if text.as_bytes().contains(&0) {
            SemanticText::Normalized(text.replace('\0', "\u{fffd}"))
        } else if source.get(body.clone()) == Some(text) {
            SemanticText::Source
        } else {
            SemanticText::Normalized(text.to_owned())
        }
    }

    #[derive(Default)]
    struct Lowering {
        roots: Vec<DraftNode>,
        stack: Vec<Frame>,
        text: Option<TextRun>,
        footnotes: Vec<(String, Range<usize>)>,
        footnote_literals: Vec<Range<usize>>,
        table_cells: Vec<Range<usize>>,
        quote_depth: usize,
        image_depth: usize,
    }

    impl Lowering {
        fn push(&mut self, node: DraftNode) {
            if let Some(frame) = self.stack.last_mut() {
                frame.node.children.push(node);
            } else {
                self.roots.push(node);
            }
        }

        fn text(&mut self, value: &str, range: Range<usize>) {
            TextRun::append(&mut self.text, value, range);
        }

        fn flush_text(&mut self, source: &str) -> usize {
            if let Some(TextRun { value, range }) = self.text.take() {
                let text = semantic_text(source, &range, &value);
                self.push(DraftNode::new(NodeKind::Text { text }, range));
                usize::from(self.image_depth == 0)
            } else {
                0
            }
        }

        fn collect(&mut self, event: &Event<'_>, range: &Range<usize>) -> bool {
            let Some(frame) = self.stack.last_mut() else {
                return false;
            };
            if !matches!(
                frame.node.kind,
                NodeKind::CodeBlock { .. } | NodeKind::Html { block: true, .. }
            ) {
                return false;
            }
            match event {
                Event::Text(text) | Event::Html(text) => {
                    TextRun::append(&mut frame.text, text, range.clone())
                }
                Event::End(_) => return false,
                _ => unreachable!("code and HTML blocks contain literal text"),
            }
            true
        }
    }

    struct TextRun {
        value: String,
        range: Range<usize>,
    }

    impl TextRun {
        fn append(run: &mut Option<Self>, value: &str, range: Range<usize>) {
            if let Some(run) = run {
                run.value.push_str(value);
                run.range.start = run.range.start.min(range.start);
                run.range.end = run.range.end.max(range.end);
            } else {
                *run = Some(Self {
                    value: value.to_owned(),
                    range,
                });
            }
        }
    }

    struct Frame {
        node: DraftNode,
        text: Option<TextRun>,
    }

    impl Frame {
        fn new(node: DraftNode) -> Self {
            Self { node, text: None }
        }

        fn finish(self, source: &str, quote_depth: usize) -> DraftNode {
            let Frame { mut node, text } = self;
            let empty_body_start = if matches!(
                node.kind,
                NodeKind::CodeBlock {
                    syntax: CodeBlockSyntax::Fenced { .. },
                    ..
                }
            ) {
                source[node.source.clone()]
                    .find('\n')
                    .map_or(node.source.end, |lf| node.source.start + lf + 1)
            } else {
                node.source.start
            };
            match &mut node.kind {
                NodeKind::CodeBlock { text: semantic, .. }
                | NodeKind::Html { text: semantic, .. } => {
                    let text = text.unwrap_or_else(|| TextRun {
                        value: String::new(),
                        range: empty_body_start..empty_body_start,
                    });
                    *semantic = semantic_text(source, &text.range, &text.value);
                    node.body = text.range;
                    return node;
                }
                NodeKind::Image { alt, .. } => {
                    let mut text = String::new();
                    let has_links = image_description(source, &node.children, &mut text);
                    node.body =
                        child_hull(&node.children).unwrap_or(node.source.start..node.source.start);
                    *alt = semantic_text(source, &node.body, &text);
                    // Retain links in image descriptions so the document exposes the complete link
                    // set emitted by the parser. Other descriptions need only the semantic alt text.
                    if !has_links {
                        node.children.clear();
                    }
                    return node;
                }
                NodeKind::List { tight, .. } => {
                    *tight = list_is_tight(source, &node.children, quote_depth)
                }
                NodeKind::FootnoteDefinition { .. } => {
                    let end = trim_blank_lines(source, node.source.clone());
                    trim_footnote_end(&mut node, end);
                }
                NodeKind::TableHead => {
                    let row = DraftNode::container(
                        NodeKind::TableRow,
                        node.source.clone(),
                        mem::take(&mut node.children),
                    );
                    node.children.push(row);
                }
                NodeKind::Table { .. } => {
                    let rows = node.children.split_off(1);
                    let range = child_hull(&rows).unwrap_or(node.source.end..node.source.end);
                    node.children
                        .push(DraftNode::container(NodeKind::TableBody, range, rows));
                }
                _ => {}
            }
            if let Some(body) = child_hull(&node.children) {
                node.body = body;
            }
            node
        }
    }

    fn image_description(source: &str, children: &[DraftNode], text: &mut String) -> bool {
        let mut has_links = false;
        for child in children {
            match &child.kind {
                NodeKind::SoftBreak | NodeKind::HardBreak => text.push(' '),
                NodeKind::FootnoteReference { .. } | NodeKind::Math { .. } => {
                    text.push_str(&source[child.source.clone()]);
                }
                kind => {
                    if let Some(semantic) = kind.semantic_text() {
                        text.push_str(&semantic.resolve(source, child.body.clone()));
                        // A nested image that retained its description also contains a link.
                        has_links |= !child.children.is_empty();
                    } else {
                        has_links |= matches!(
                            kind,
                            NodeKind::Link { .. } | NodeKind::CitationReference { .. }
                        );
                        has_links |= image_description(source, &child.children, text);
                    }
                }
            }
        }
        has_links
    }

    fn child_hull(children: &[DraftNode]) -> Option<Range<usize>> {
        Some(children.first()?.source.start..children.last()?.source.end)
    }

    fn trim_blank_lines(source: &str, range: Range<usize>) -> usize {
        range.end
            - source[range]
                .split_inclusive('\n')
                .rev()
                .take_while(|line| is_commonmark_blank_line(line))
                .map(str::len)
                .sum::<usize>()
    }

    fn trim_footnote_end(node: &mut DraftNode, end: usize) -> usize {
        if node.source.end <= end || node.kind.semantic_text().is_some() {
            return node.source.end;
        }
        let mut end = end.max(node.source.start);
        for child in node.children.iter_mut().rev() {
            if child.source.end <= end {
                break;
            }
            end = end.max(trim_footnote_end(child, end));
        }
        node.source.end = end;
        node.body.end = node.body.end.min(end);
        node.source.end
    }

    fn list_is_tight(source: &str, items: &[DraftNode], quote_depth: usize) -> bool {
        !has_blank_between(source, items, quote_depth)
            && items.iter().all(|item| {
                !item
                    .children
                    .iter()
                    .any(|node| matches!(node.kind, NodeKind::Paragraph))
                    && !has_blank_between(source, &item.children, quote_depth)
            })
    }

    fn has_blank_between(source: &str, siblings: &[DraftNode], quote_depth: usize) -> bool {
        let blank = |mut line: &str| {
            for _ in 0..quote_depth {
                if let Some(content) = line.trim_start_matches([' ', '\t']).strip_prefix('>') {
                    line = content;
                }
            }
            is_commonmark_blank_line(line)
        };
        siblings.windows(2).any(|siblings| {
            let left = &siblings[0].source;
            let right = &siblings[1].source;
            let left_end = left.end.min(right.start).max(left.start);
            let left_end = left_end
                - source[left.start..left_end]
                    .split_inclusive('\n')
                    .rev()
                    .take_while(|line| blank(line))
                    .map(str::len)
                    .sum::<usize>();
            let start = if left_end == 0 || source.as_bytes()[left_end - 1] == b'\n' {
                left_end
            } else {
                source[left_end..right.start]
                    .find('\n')
                    .map_or(right.start, |lf| left_end + lf + 1)
            };
            source[start..right.start]
                .split_inclusive('\n')
                .any(|line| line.ends_with('\n') && blank(line))
        })
    }

    fn merge_citations(
        nodes: &mut Vec<DraftNode>,
        definitions: &mut std::iter::Peekable<impl Iterator<Item = DraftNode>>,
        end: usize,
    ) {
        if definitions
            .peek()
            .is_none_or(|definition| definition.source.end > end)
        {
            return;
        }
        let mut merged = Vec::with_capacity(nodes.len());
        for mut node in mem::take(nodes) {
            while let Some(definition) = definitions
                .next_if(|def| def.source.start < node.source.start && def.source.end <= end)
            {
                merged.push(definition);
            }
            merge_citations(&mut node.children, definitions, node.source.end);
            if node.kind.semantic_text().is_none() {
                if let Some(body) = child_hull(&node.children) {
                    node.body = body;
                }
            }
            merged.push(node);
        }
        while let Some(definition) = definitions.next_if(|def| def.source.end <= end) {
            merged.push(definition);
        }
        *nodes = merged;
    }
}
