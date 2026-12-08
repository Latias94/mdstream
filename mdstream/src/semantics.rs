use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
    ops::Range,
};

use pulldown_cmark::{Alignment, BrokenLink, CodeBlockKind, Event, LinkType, Options, Parser, Tag};
use unicase::UniCase;

use crate::{
    BlockQuoteKind, CodeBlockSyntax, CodeFenceMarker, Document, LimitKind, Limits, LinkStyle, Node,
    NodeId, NodeKind, NodeVersion, Resource, ResourceId, ResourceKind, SemanticText, Stability,
    StreamError, StreamMetrics, TableAlignment, TextAppend, Update,
    custom::{
        CustomBlockSpec, CustomScan, CustomStartContext, custom_start_context_at,
        scan_custom_blocks,
    },
    frontier::{
        FastPathCache, FastPathPlan, FrontierState, RootSummary, analyze_freeze,
        fenced_code_is_explicitly_closed, is_commonmark_blank_line, next_checkpoint_after,
        should_compile_now, try_fast_path,
    },
    repair::{
        PENDING_IMAGE_SENTINEL, PENDING_LINK_SENTINEL, RepairedTail, TailRepairOptions,
        repair_markdown_tail,
    },
};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CompilerEngine {
    custom_blocks: Vec<CustomBlockSpec>,
    pub(crate) limits: Limits,
    tail_repair: Option<TailRepairOptions>,
    frontier: FrontierState,
    pub(crate) metrics: StreamMetrics,
    frozen_definitions: DefinitionIndex,
    frozen_definition_bytes: usize,
    definitions: DefinitionIndex,
    last_compile_repaired: bool,
    // The next full-source input length that can admit another reference after saturation.
    next_ref_budget: Option<usize>,
    dependencies: DependencyIndex,
    resources: ResourceIndex,
    next_node_id: u64,
    next_input_revision: u64,
    metadata_bytes: usize,
}

impl CompilerEngine {
    pub(crate) fn new(
        custom_blocks: Vec<CustomBlockSpec>,
        limits: Limits,
        tail_repair: Option<TailRepairOptions>,
    ) -> Self {
        Self {
            custom_blocks,
            frontier: FrontierState::new(&limits),
            limits,
            tail_repair,
            ..Self::default()
        }
    }

    pub(crate) fn reset(&mut self) {
        self.frontier.reset(&self.limits);
        self.metrics = StreamMetrics::default();
        self.frozen_definitions = DefinitionIndex::default();
        self.frozen_definition_bytes = 0;
        self.definitions = DefinitionIndex::default();
        self.last_compile_repaired = false;
        self.next_ref_budget = None;
        self.dependencies = DependencyIndex::default();
        self.resources = ResourceIndex::default();
        self.next_node_id = 0;
        self.next_input_revision = 0;
        self.metadata_bytes = 0;
    }

    pub(crate) fn compile_push(
        &mut self,
        doc: &mut Document,
        prev_len: usize,
        suffix: &str,
    ) -> Result<Update, StreamError> {
        if self.ref_budget_grew(doc) {
            return self.compile_frontier(doc, false);
        }
        if !self.last_compile_repaired && doc.projection_cursor == prev_len {
            let plan = try_fast_path(doc, &self.frontier, prev_len, suffix);
            if let Some(plan) = plan.filter(|plan| {
                self.tail_repair.is_none()
                    || matches!(plan, FastPathPlan::ExtendOpenCodeFence { .. })
            }) {
                return self.apply_append(doc, prev_len, plan);
            }
        }

        let base = self.frontier.frozen_offset.min(doc.source.len());
        if should_compile_now(
            &doc.source[base..],
            suffix,
            &self.frontier,
            &self.custom_blocks,
            &self.limits,
        ) {
            self.compile_frontier(doc, false)
        } else {
            self.metrics.frontier_bytes = doc.source.len() - base;
            self.metrics.pending_bytes = doc.pending_range().len();
            Ok(Update {
                pending_range: doc.pending_range(),
                ..Update::default()
            })
        }
    }

    pub(crate) fn compile_flush(&mut self, doc: &mut Document) -> Result<Update, StreamError> {
        if doc.projection_cursor == doc.source.len() {
            return Ok(Update {
                pending_range: doc.pending_range(),
                ..Update::default()
            });
        }
        self.compile_frontier(doc, false)
    }

    pub(crate) fn compile_finish(&mut self, doc: &mut Document) -> Result<Update, StreamError> {
        self.compile_frontier(doc, true)
    }

    fn ref_budget_grew(&self, doc: &Document) -> bool {
        self.next_ref_budget
            .is_some_and(|next| doc.source.len() >= next)
    }

    fn apply_append(
        &mut self,
        doc: &mut Document,
        prev_len: usize,
        plan: FastPathPlan,
    ) -> Result<Update, StreamError> {
        let (id, ancestors, range, delta) = match plan {
            FastPathPlan::ExtendTextLeaf {
                leaf_id,
                ancestors,
                appended_range,
            } => (leaf_id, ancestors, appended_range, None),
            FastPathPlan::ExtendOpenCodeFence {
                code_node_id,
                ancestors,
                appended_range,
                normalized_delta,
            } => (code_node_id, ancestors, appended_range, normalized_delta),
        };
        let metadata_bytes = self
            .metadata_bytes
            .saturating_add(delta.as_ref().map_or(0, String::len));
        check_limit(
            LimitKind::MetadataBytes,
            self.limits.max_metadata_bytes,
            metadata_bytes,
        )?;

        let leaf = doc.nodes.get_mut(&id).expect("fast path leaf");
        leaf.source.end = range.end;
        match &mut leaf.kind {
            NodeKind::CodeBlock {
                text: SemanticText::Normalized(text),
                ..
            } => {
                text.push_str(delta.as_deref().expect("normalized code append"));
                if leaf.body.end == prev_len {
                    leaf.body.end = range.end;
                }
            }
            _ => leaf.body.end = range.end,
        }
        leaf.version = leaf.version.next();
        leaf.input_revision = advance(&mut self.next_input_revision);

        let mut changed_nodes = Vec::with_capacity(1 + ancestors.len());
        changed_nodes.push(id);
        for ancestor in ancestors.into_iter().filter(|&ancestor| ancestor != id) {
            let node = doc.nodes.get_mut(&ancestor).expect("fast path ancestor");
            node.source.end = range.end;
            if node.body.end == prev_len {
                node.body.end = range.end;
            }
            node.version = node.version.next();
            node.input_revision = advance(&mut self.next_input_revision);
            changed_nodes.push(ancestor);
        }
        self.frontier.fast_path.advance(&doc.source[range.clone()]);
        doc.projection_cursor = doc.source.len();
        self.metadata_bytes = metadata_bytes;
        self.metrics.fast_path_hits += 1;
        self.update_projection_metrics(doc);

        Ok(Update {
            changed_nodes,
            changed_roots: vec![*doc.roots.last().expect("fast path root")],
            text_appends: vec![TextAppend { node_id: id, range }],
            pending_range: doc.pending_range(),
            ..Update::default()
        })
    }

    fn update_projection_metrics(&mut self, doc: &Document) {
        self.metrics.frontier_bytes = doc.source.len().saturating_sub(self.frontier.frozen_offset);
        self.metrics.pending_bytes = doc.pending_range().len();
        self.metrics.stable_root_count = self.frontier.frozen_root_count;
        self.metrics.live_node_count = doc.nodes.len();
    }

    fn compile_frontier(
        &mut self,
        doc: &mut Document,
        finishing: bool,
    ) -> Result<Update, StreamError> {
        if finishing || self.ref_budget_grew(doc) {
            return self.compile_full(doc, finishing, self.metrics);
        }
        let base = self.frontier.frozen_offset.min(doc.source.len());
        let replace_start = self.frontier.frozen_root_count;
        let context = self.frontier.custom_start_context;
        let mut definitions = Definitions::new(&self.frozen_definitions);
        let mut work = Compilation::new(self, doc, false);
        let draft = work.project(base..doc.source.len(), context, &mut definitions, true)?;
        if base > 0
            && work
                .next_ref_budget
                .is_some_and(|next| doc.source.len() >= next)
        {
            return self.compile_full(doc, false, work.metrics);
        }
        let mut corrections = BTreeMap::new();
        for id in self.affected_roots(doc, &definitions.frontier) {
            let mut range = doc.nodes[&id].source.clone();
            let preceding = &doc.source[..range.start];
            let line_start = preceding.rfind('\n').map_or(0, |lf| lf + 1);
            if is_commonmark_blank_line(&preceding[line_start..]) {
                range.start = line_start;
            }
            let start = custom_start_context_at(
                &doc.source,
                CustomStartContext::DocumentStart,
                range.start,
            );
            let mut correction = work.project(range, start, &mut definitions, false)?;
            if correction.roots.len() != 1
                || !compatible(&doc.nodes[&id].kind, &correction.roots[0].node.kind)
                || correction.roots[0].node.source != doc.nodes[&id].source
            {
                // An isolated root may need invisible definitions or surrounding block context.
                return self.compile_full(doc, false, work.metrics);
            }
            corrections.insert(id, correction.roots.pop().expect("one corrected root"));
        }
        if !corrections.is_empty() {
            work.metrics.semantic_correction_passes += 1;
        }
        self.commit_projection(
            doc,
            work.into_parts(),
            definitions.frontier,
            draft,
            corrections,
            replace_start,
        )
    }

    fn compile_full(
        &mut self,
        doc: &mut Document,
        finishing: bool,
        metrics: StreamMetrics,
    ) -> Result<Update, StreamError> {
        let empty = DefinitionIndex::default();
        let mut definitions = Definitions::new(&empty);
        let mut work = Compilation::new(self, doc, finishing);
        work.metrics = metrics;
        if !finishing {
            work.metrics.semantic_correction_passes += 1;
        }
        let draft = work.project(
            0..doc.source.len(),
            CustomStartContext::DocumentStart,
            &mut definitions,
            true,
        )?;
        self.commit_projection(
            doc,
            work.into_parts(),
            definitions.frontier,
            draft,
            BTreeMap::new(),
            0,
        )
    }

    fn affected_roots(&self, doc: &Document, definitions: &DefinitionIndex) -> BTreeSet<NodeId> {
        let mut affected = BTreeSet::new();
        let mut add_roots = |label| {
            if let Some(roots) = self.dependencies.reverse.get(&label) {
                affected.extend(
                    roots
                        .iter()
                        .copied()
                        .filter(|id| doc.nodes[id].stability == Stability::Stable),
                );
            }
        };
        for label in self
            .definitions
            .links
            .keys()
            .chain(definitions.links.keys())
        {
            if self
                .definitions
                .links
                .get(label)
                .map(LinkDefinition::target)
                != definitions.links.get(label).map(LinkDefinition::target)
            {
                add_roots(Dependency::Link(label.clone()));
            }
        }
        for label in self
            .definitions
            .footnotes
            .keys()
            .chain(definitions.footnotes.keys())
        {
            if self.definitions.footnotes.contains_key(label)
                != definitions.footnotes.contains_key(label)
            {
                add_roots(Dependency::Footnote(label.clone()));
            }
        }
        affected
    }

    fn commit_projection(
        &mut self,
        doc: &mut Document,
        compilation: CompilationResult,
        mut definitions: DefinitionIndex,
        draft: Projection,
        corrections: BTreeMap<NodeId, DraftRoot>,
        replace_start: usize,
    ) -> Result<Update, StreamError> {
        let CompilationResult {
            resources,
            metrics,
            finishing,
            repaired,
            next_ref_budget,
        } = compilation;
        let full_projection = draft.base == 0;
        let frozen_definition_bytes = if full_projection {
            0
        } else {
            self.frozen_definition_bytes
        };
        let frozen_definition_count = if full_projection {
            0
        } else {
            self.frozen_definitions.len()
        };
        let summaries: Vec<_> = draft.roots.iter().map(|root| root.node.summary()).collect();
        let freeze = analyze_freeze(
            &doc.source[draft.base..],
            draft.base,
            &summaries,
            draft.unclosed_custom_start,
            draft.earliest_unclaimed_def_start,
            draft.context,
            finishing,
        );
        let frontier = FrontierState {
            frozen_root_count: replace_start + freeze.stable_draft_roots,
            frozen_offset: freeze.next_frozen_offset,
            custom_start_context: freeze.next_custom_context,
            fast_path: FastPathCache::default(),
            next_checkpoint_bytes: next_checkpoint_after(
                doc.source.len() - freeze.next_frozen_offset,
                &self.limits,
            ),
        };
        let mut reconcile = Reconciler::new(doc, &resources.updated, self);
        let mut dependencies = BTreeMap::new();
        let mut changed_roots = Vec::new();
        for (id, root) in corrections {
            validate_depth(&root.node, self.limits.max_depth)?;
            dependencies.insert(id, root.dependencies);
            reconcile.node(Some(id), root.node, Stability::Stable);
            if reconcile.patch.writes.contains_key(&id) {
                changed_roots.push(id);
            }
        }
        let old_roots = &doc.roots[replace_start..];
        let (matches, unused) =
            match_nodes(doc, old_roots, draft.roots.iter().map(|root| &root.node));
        for id in unused {
            dependencies.insert(id, BTreeSet::new());
            reconcile.remove(id);
        }
        let mut new_roots = Vec::with_capacity(draft.roots.len());
        for (index, (root, matched)) in draft.roots.into_iter().zip(matches).enumerate() {
            let stability = if index < freeze.stable_draft_roots {
                Stability::Stable
            } else {
                Stability::Provisional
            };
            validate_depth(&root.node, self.limits.max_depth)?;
            let id = reconcile.node(matched, root.node, stability);
            dependencies.insert(id, root.dependencies);
            new_roots.push(id);
            if reconcile.patch.writes.contains_key(&id) {
                changed_roots.push(id);
            }
        }
        let roots_changed = new_roots != old_roots;
        let patch = reconcile.patch;
        let node_count = doc.nodes.len() - patch.removed.len() + patch.created;
        check_limit(LimitKind::Nodes, self.limits.max_nodes, node_count)?;
        check_limit(
            LimitKind::Definitions,
            self.limits.max_definitions,
            frozen_definition_count + definitions.len(),
        )?;
        let edge_count = self.dependencies.count_after(&dependencies);
        check_limit(
            LimitKind::DefinitionEdges,
            self.limits.max_definition_edges,
            edge_count,
        )?;
        let resource_patch = resources.reconcile(doc, &self.resources, patch.resource_deltas);
        let metadata_bytes = self.metadata_bytes
            - self.frozen_definition_bytes
            - self.definitions.metadata_bytes()
            - patch.metadata_removed
            - resource_patch.metadata_removed;
        let metadata_bytes = metadata_bytes
            .saturating_add(frozen_definition_bytes)
            .saturating_add(definitions.metadata_bytes())
            .saturating_add(patch.metadata_added)
            .saturating_add(resource_patch.metadata_added);
        check_limit(
            LimitKind::MetadataBytes,
            self.limits.max_metadata_bytes,
            metadata_bytes,
        )?;

        let changed_nodes = patch.writes.keys().copied().collect();
        for id in &patch.removed {
            doc.nodes.remove(id);
        }
        doc.nodes.extend(patch.writes);
        if roots_changed {
            doc.roots.truncate(replace_start);
            doc.roots.extend(new_roots);
        }
        let resources_changed = resource_patch.apply(doc, &mut self.resources);
        self.dependencies.apply(dependencies, edge_count);
        if full_projection {
            self.frozen_definitions = DefinitionIndex::default();
            self.frozen_definition_bytes = 0;
        }
        self.frozen_definition_bytes +=
            definitions.freeze_before(freeze.next_frozen_offset, &mut self.frozen_definitions);
        self.definitions = definitions;
        self.last_compile_repaired = repaired;
        self.next_ref_budget = if full_projection {
            next_ref_budget
        } else {
            self.next_ref_budget
                .into_iter()
                .chain(next_ref_budget)
                .min()
        };
        self.metadata_bytes = metadata_bytes;
        self.next_node_id = patch.next_node_id;
        self.next_input_revision = patch.next_input_revision;
        self.metrics = metrics;
        self.frontier = frontier;
        doc.projection_cursor = doc.source.len();
        if !finishing {
            self.frontier.fast_path = FastPathCache::from_projection(doc, &self.custom_blocks);
        }
        doc.finished = finishing;
        self.update_projection_metrics(doc);

        Ok(Update {
            changed_nodes,
            removed_nodes: patch.removed,
            changed_roots,
            roots_changed,
            resources_changed,
            pending_range: doc.pending_range(),
            is_finished: finishing,
            ..Update::default()
        })
    }
}

fn parser_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_GFM
}

fn normalize_label(label: &str) -> String {
    let label = label
        .split([' ', '\t', '\n', '\r'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    UniCase::new(label).to_folded_case()
}

fn parse_citation_key(normalized_label: &str) -> Option<&str> {
    let key = normalized_label.strip_prefix('@')?;
    if key.is_empty() || key.starts_with('@') || key.chars().any(char::is_whitespace) {
        return None;
    }
    Some(key)
}

fn advance(counter: &mut u64) -> u64 {
    *counter += 1;
    *counter
}

fn check_limit(kind: LimitKind, limit: usize, actual: usize) -> Result<(), StreamError> {
    if actual > limit {
        Err(StreamError::LimitExceeded {
            kind,
            limit,
            actual,
        })
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkDefinition {
    source: Range<usize>,
    destination: String,
    title: Option<String>,
}

impl LinkDefinition {
    fn target(&self) -> (&str, Option<&str>) {
        (&self.destination, self.title.as_deref())
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DefinitionIndex {
    links: BTreeMap<String, LinkDefinition>,
    footnotes: BTreeMap<String, Range<usize>>,
}

impl DefinitionIndex {
    fn freeze_before(&mut self, base: usize, frozen: &mut Self) -> usize {
        let mut bytes = 0;
        self.links.retain(|label, def| {
            if def.source.start >= base {
                return true;
            }
            bytes += label.len() + def.destination.len() + string_bytes(&def.title);
            frozen.links.insert(label.clone(), def.clone());
            false
        });
        self.footnotes.retain(|label, range| {
            if range.start >= base {
                return true;
            }
            bytes += label.len();
            frozen.footnotes.insert(label.clone(), range.clone());
            false
        });
        bytes
    }

    fn insert_link(&mut self, label: String, definition: LinkDefinition) {
        let entry = self
            .links
            .entry(label)
            .or_insert_with(|| definition.clone());
        if definition.source.start < entry.source.start {
            *entry = definition;
        }
    }

    fn insert_footnote(&mut self, label: String, definition: Range<usize>) {
        let entry = self
            .footnotes
            .entry(label)
            .or_insert_with(|| definition.clone());
        if definition.start < entry.start {
            *entry = definition;
        }
    }

    fn len(&self) -> usize {
        self.links.len() + self.footnotes.len()
    }

    fn metadata_bytes(&self) -> usize {
        self.links
            .iter()
            .map(|(label, def)| label.len() + def.destination.len() + string_bytes(&def.title))
            .chain(self.footnotes.keys().map(String::len))
            .sum()
    }
}

struct Definitions<'a> {
    frozen: &'a DefinitionIndex,
    frontier: DefinitionIndex,
}

impl<'a> Definitions<'a> {
    fn new(frozen: &'a DefinitionIndex) -> Self {
        Self {
            frozen,
            frontier: DefinitionIndex::default(),
        }
    }

    fn link(&self, label: &str) -> Option<&LinkDefinition> {
        self.frozen
            .links
            .get(label)
            .or_else(|| self.frontier.links.get(label))
    }

    fn footnote(&self, label: &str) -> Option<&Range<usize>> {
        self.frozen
            .footnotes
            .get(label)
            .or_else(|| self.frontier.footnotes.get(label))
    }

    fn insert_link(&mut self, label: String, definition: LinkDefinition) {
        if !self.frozen.links.contains_key(&label) {
            self.frontier.insert_link(label, definition);
        }
    }

    fn insert_footnote(&mut self, label: String, definition: Range<usize>) {
        if !self.frozen.footnotes.contains_key(&label) {
            self.frontier.insert_footnote(label, definition);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Dependency {
    Link(String),
    Footnote(String),
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DependencyIndex {
    by_root: BTreeMap<NodeId, BTreeSet<Dependency>>,
    reverse: BTreeMap<Dependency, BTreeSet<NodeId>>,
    count: usize,
}

impl DependencyIndex {
    fn count_after(&self, changes: &BTreeMap<NodeId, BTreeSet<Dependency>>) -> usize {
        changes.iter().fold(self.count, |count, (id, labels)| {
            count - self.by_root.get(id).map_or(0, BTreeSet::len) + labels.len()
        })
    }

    fn apply(&mut self, changes: BTreeMap<NodeId, BTreeSet<Dependency>>, count: usize) {
        for (id, labels) in changes {
            if let Some(old) = self.by_root.remove(&id) {
                for label in old.difference(&labels) {
                    let roots = self.reverse.get_mut(label).expect("reverse dependency");
                    roots.remove(&id);
                    if roots.is_empty() {
                        self.reverse.remove(label);
                    }
                }
            }
            for label in &labels {
                self.reverse.entry(label.clone()).or_default().insert(id);
            }
            if !labels.is_empty() {
                self.by_root.insert(id, labels);
            }
        }
        self.count = count;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ResourceKey {
    Definition(Dependency),
    Inline(usize),
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ResourceIndex {
    ids: BTreeMap<ResourceKey, ResourceId>,
    users: BTreeMap<ResourceId, (ResourceKey, usize)>,
    next_id: u64,
}

#[derive(Default)]
struct ResourceDrafts {
    ids: BTreeMap<ResourceKey, ResourceId>,
    updated: BTreeMap<ResourceId, Resource>,
    next_id: u64,
}

impl ResourceDrafts {
    fn intern(
        &mut self,
        key: ResourceKey,
        kind: ResourceKind,
        doc: &Document,
        index: &ResourceIndex,
    ) -> ResourceId {
        let id = index
            .ids
            .get(&key)
            .or_else(|| self.ids.get(&key))
            .copied()
            .unwrap_or_else(|| {
                let id = ResourceId::new(advance(&mut self.next_id));
                self.ids.insert(key, id);
                id
            });
        let old = doc.resources.get(&id);
        if old.is_some_and(|resource| resource.kind == kind) {
            self.updated.remove(&id);
        } else if self
            .updated
            .get(&id)
            .is_none_or(|resource| resource.kind != kind)
        {
            let version = old.map_or(1, |resource| resource.version + 1);
            self.updated.insert(id, Resource { id, version, kind });
        }
        id
    }

    fn reconcile(
        self,
        doc: &Document,
        index: &ResourceIndex,
        deltas: BTreeMap<ResourceId, isize>,
    ) -> ResourcePatch {
        let Self {
            mut updated,
            ids,
            next_id,
        } = self;
        let mut users = BTreeMap::new();
        let mut removed = Vec::new();
        let mut metadata_removed = 0;
        for (id, delta) in deltas {
            let previous = index.users.get(&id).map_or(0, |(_, count)| *count);
            let count = previous
                .checked_add_signed(delta)
                .expect("resource user count");
            users.insert(id, count);
            if count == 0 {
                updated.remove(&id);
                if let Some(old) = doc.resources.get(&id) {
                    metadata_removed += resource_metadata(&old.kind);
                    removed.push(id);
                }
            }
        }
        // A draft can be superseded during reconciliation. Keep resources with live users.
        updated.retain(|id, _| {
            users
                .get(id)
                .copied()
                .unwrap_or_else(|| index.users.get(id).map_or(0, |(_, count)| *count))
                > 0
        });
        let mut metadata_added = 0;
        for (id, resource) in &updated {
            metadata_removed += doc
                .resources
                .get(id)
                .map_or(0, |old| resource_metadata(&old.kind));
            metadata_added += resource_metadata(&resource.kind);
        }
        ResourcePatch {
            updated,
            removed,
            ids,
            users,
            next_id,
            metadata_removed,
            metadata_added,
        }
    }
}

struct ResourcePatch {
    updated: BTreeMap<ResourceId, Resource>,
    removed: Vec<ResourceId>,
    ids: BTreeMap<ResourceKey, ResourceId>,
    users: BTreeMap<ResourceId, usize>,
    next_id: u64,
    metadata_removed: usize,
    metadata_added: usize,
}

impl ResourcePatch {
    fn apply(mut self, doc: &mut Document, index: &mut ResourceIndex) -> bool {
        let changed = !self.updated.is_empty() || !self.removed.is_empty();
        for id in self.removed {
            doc.resources.remove(&id);
            let (key, _) = index.users.remove(&id).expect("registered resource");
            index.ids.remove(&key);
        }
        for (key, id) in self.ids {
            if let Some(count) = self.users.remove(&id).filter(|&count| count != 0) {
                index.ids.insert(key.clone(), id);
                index.users.insert(id, (key, count));
            }
        }
        for (id, count) in self.users {
            if let Some((_, current)) = index.users.get_mut(&id) {
                *current = count;
            }
        }
        index.next_id = self.next_id;
        doc.resources.extend(self.updated);
        changed
    }
}

fn string_bytes(value: &Option<String>) -> usize {
    value.as_ref().map_or(0, String::len)
}

fn resource_metadata(kind: &ResourceKind) -> usize {
    match kind {
        ResourceKind::Link { destination, title } => destination.len() + string_bytes(title),
        ResourceKind::Footnote { label } => label.len(),
        ResourceKind::Citation {
            key,
            destination,
            title,
        } => key.len() + destination.len() + string_bytes(title),
    }
}

fn node_metadata(kind: &NodeKind) -> usize {
    let text = match kind.semantic_text() {
        Some(SemanticText::Normalized(text)) => text.len(),
        _ => 0,
    };
    text + match kind {
        NodeKind::CodeBlock { info, .. } => string_bytes(info),
        NodeKind::Link {
            destination,
            title,
            reference_label,
            ..
        }
        | NodeKind::Image {
            destination,
            title,
            reference_label,
            ..
        } => string_bytes(destination) + string_bytes(title) + string_bytes(reference_label),
        NodeKind::FootnoteDefinition { label, .. } | NodeKind::FootnoteReference { label, .. } => {
            label.len()
        }
        NodeKind::CitationDefinition { key, .. } | NodeKind::CitationReference { key, .. } => {
            key.len()
        }
        NodeKind::Custom {
            name, attributes, ..
        } => {
            name.len()
                + attributes
                    .iter()
                    .map(|(key, value)| key.len() + value.len())
                    .sum::<usize>()
        }
        _ => 0,
    }
}

struct Projection {
    roots: Vec<DraftRoot>,
    base: usize,
    context: CustomStartContext,
    unclosed_custom_start: Option<usize>,
    earliest_unclaimed_def_start: Option<usize>,
}

struct DraftRoot {
    node: DraftNode,
    dependencies: BTreeSet<Dependency>,
}

struct DraftNode {
    kind: NodeKind,
    source: Range<usize>,
    body: Range<usize>,
    closed: bool,
    children: Vec<Self>,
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

    fn summary(&self) -> RootSummary {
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

struct Compilation<'a> {
    engine: &'a CompilerEngine,
    doc: &'a Document,
    finishing: bool,
    repaired: bool,
    next_ref_budget: Option<usize>,
    draft_nodes: usize,
    resources: ResourceDrafts,
    metrics: StreamMetrics,
}

struct CompilationResult {
    resources: ResourceDrafts,
    metrics: StreamMetrics,
    finishing: bool,
    repaired: bool,
    next_ref_budget: Option<usize>,
}

impl<'a> Compilation<'a> {
    fn new(engine: &'a CompilerEngine, doc: &'a Document, finishing: bool) -> Self {
        Self {
            engine,
            doc,
            finishing,
            repaired: false,
            next_ref_budget: None,
            draft_nodes: 0,
            metrics: engine.metrics,
            resources: ResourceDrafts {
                next_id: engine.resources.next_id,
                ..ResourceDrafts::default()
            },
        }
    }

    fn into_parts(self) -> CompilationResult {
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

    fn project(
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

    fn lower_markdown(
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
        let canonical_links = repaired.map(|_| self.discover_markdown(range.clone(), definitions));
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
        let parser = Parser::new_with_broken_link_callback(text, parser_options(), Some(callback));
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
                    expanded_bytes = expanded_bytes.saturating_add(dest_url.len() + title.len());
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
                    NodeKind::Link { pending: true, .. } | NodeKind::Image { pending: true, .. }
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

fn non_empty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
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

fn extract_links(
    definitions: &pulldown_cmark::RefDefs<'_>,
    map: impl Fn(Range<usize>) -> Range<usize>,
) -> Vec<(String, LinkDefinition)> {
    definitions
        .iter()
        .map(|(label, def)| {
            (
                normalize_label(label),
                LinkDefinition {
                    source: map(def.span.clone()),
                    destination: def.dest.to_string(),
                    title: def
                        .title
                        .as_ref()
                        .and_then(|title| non_empty(title.as_ref())),
                },
            )
        })
        .collect()
}

fn earliest_unclaimed_definition(
    source: &str,
    tail: Range<usize>,
    definitions: &DefinitionIndex,
) -> Option<usize> {
    let mut trailing_run = tail.end;
    for line in source[tail.clone()].split_inclusive('\n').rev() {
        if line.ends_with('\n') && is_commonmark_blank_line(line) {
            break;
        }
        trailing_run -= line.len();
    }
    // An unfinished destination or title may not have an entry in RefDefs yet.
    let mut offset = trailing_run;
    let potential = source[trailing_run..tail.end]
        .split_inclusive("]:")
        .find_map(|candidate| {
            let start = offset;
            offset += candidate.len();
            candidate
                .strip_suffix("]:")?
                .rfind('[')
                .map(|bracket| start + bracket)
        });
    definitions
        .links
        .values()
        .filter(|def| def.source.start >= tail.start && def.source.end >= trailing_run)
        .map(|def| def.source.start)
        .chain(potential)
        .min()
}

fn footnote_mentions(raw: &str) -> impl Iterator<Item = (usize, &str)> {
    raw.match_indices("[^").filter_map(|(start, _)| {
        let escaped = raw.as_bytes()[..start]
            .iter()
            .rev()
            .take_while(|&&byte| byte == b'\\')
            .count()
            % 2
            != 0;
        if escaped {
            return None;
        }
        let rest = &raw[start + 2..];
        let mut bytes = rest.bytes().enumerate().peekable();
        while let Some((index, byte)) = bytes.next() {
            // Pulldown's reference label limit is 999 code points, at most four bytes each.
            if index >= 4 * 1000 {
                break;
            }
            match byte {
                b'\\'
                    if bytes
                        .peek()
                        .is_some_and(|(_, next)| next.is_ascii_punctuation()) =>
                {
                    bytes.next();
                }
                b'[' | b'\n' | b'\r' => break,
                b']' if index != 0 => return Some((start, &rest[..index])),
                b']' => break,
                _ => {}
            }
        }
        None
    })
}

fn normalize_table_footnote(label: &str) -> String {
    if label.contains("\\|") {
        normalize_label(&label.replace("\\|", "|"))
    } else {
        normalize_label(label)
    }
}

fn footnote_preamble(
    markdown: &str,
    range: &Range<usize>,
    definitions: &Definitions<'_>,
) -> String {
    let mut prefix = String::new();
    let mut included = BTreeSet::new();
    if !definitions.frozen.footnotes.is_empty() || !definitions.frontier.footnotes.is_empty() {
        for (_, raw_label) in footnote_mentions(markdown) {
            let label = normalize_label(raw_label);
            let pipe_label = raw_label
                .contains("\\|")
                .then(|| normalize_table_footnote(raw_label));
            // Before parsing, a mention may belong to prose or to a table cell. Make either
            // matching definition available and let pulldown choose using the inline context.
            let ordinary = std::iter::once((label.as_str(), raw_label));
            let table = pipe_label.as_deref().map(|label| (label, label));
            for (key, spelling) in ordinary.chain(table) {
                if definitions
                    .footnote(key)
                    .is_some_and(|def| !range.contains(&def.start))
                    && included.insert(key.to_owned())
                {
                    prefix.push_str("[^");
                    prefix.push_str(spelling);
                    prefix.push_str("]:\n\n");
                }
            }
        }
    }
    if !prefix.is_empty() {
        // A block boundary keeps an indented first line from joining the synthetic footnote.
        prefix.push_str("---\n\n");
    } else if range.start > 0 && markdown.starts_with('\u{feff}') {
        prefix.push('\n');
    }
    prefix
}

fn event_dependency(event: &Event<'_>) -> Option<Dependency> {
    match event {
        Event::Start(Tag::Link { link_type, id, .. } | Tag::Image { link_type, id, .. }) => {
            reference_label(*link_type, id).map(Dependency::Link)
        }
        Event::FootnoteReference(label) => Some(Dependency::Footnote(normalize_label(label))),
        _ => None,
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

fn is_reference_link(link_type: LinkType) -> bool {
    matches!(
        link_style(link_type),
        LinkStyle::Reference | LinkStyle::Collapsed | LinkStyle::Shortcut
    )
}

fn reference_label(link_type: LinkType, label: &str) -> Option<String> {
    is_reference_link(link_type).then(|| normalize_label(label))
}

fn link_style(link_type: LinkType) -> LinkStyle {
    match link_type {
        LinkType::Inline | LinkType::WikiLink { .. } => LinkStyle::Inline,
        LinkType::Reference | LinkType::ReferenceUnknown => LinkStyle::Reference,
        LinkType::Collapsed | LinkType::CollapsedUnknown => LinkStyle::Collapsed,
        LinkType::Shortcut | LinkType::ShortcutUnknown => LinkStyle::Shortcut,
        LinkType::Autolink => LinkStyle::Autolink,
        LinkType::Email => LinkStyle::Email,
    }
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
            NodeKind::CodeBlock { text: semantic, .. } | NodeKind::Html { text: semantic, .. } => {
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
        while let Some(definition) =
            definitions.next_if(|def| def.source.start < node.source.start && def.source.end <= end)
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

fn validate_depth(root: &DraftNode, limit: usize) -> Result<(), StreamError> {
    let mut pending = vec![(root, 1)];
    while let Some((node, depth)) = pending.pop() {
        check_limit(LimitKind::Depth, limit, depth)?;
        pending.extend(node.children.iter().map(|child| (child, depth + 1)));
    }
    Ok(())
}

fn compatible(old: &NodeKind, draft: &NodeKind) -> bool {
    mem::discriminant(old) == mem::discriminant(draft)
}

fn match_nodes<'a>(
    doc: &Document,
    previous: &[NodeId],
    drafts: impl ExactSizeIterator<Item = &'a DraftNode> + Clone,
) -> (Vec<Option<NodeId>>, Vec<NodeId>) {
    let mut by_start = BTreeMap::<usize, Vec<usize>>::new();
    for (index, &id) in previous.iter().enumerate() {
        by_start
            .entry(doc.nodes[&id].source.start)
            .or_default()
            .push(index);
    }
    let mut unused = vec![true; previous.len()];
    // Reserve source-anchored matches before using positions so an inserted sibling cannot
    // take an unchanged sibling's ID.
    let mut matched: Vec<_> = drafts
        .clone()
        .map(|draft| {
            let index = by_start.get_mut(&draft.source.start)?;
            let slot = index
                .iter()
                .position(|&index| compatible(&doc.nodes[&previous[index]].kind, &draft.kind))?;
            let index = index.remove(slot);
            unused[index] = false;
            Some(previous[index])
        })
        .collect();
    for (index, (matched, draft)) in matched.iter_mut().zip(drafts).enumerate() {
        if matched.is_none()
            && unused.get(index) == Some(&true)
            && compatible(&doc.nodes[&previous[index]].kind, &draft.kind)
        {
            *matched = Some(previous[index]);
            unused[index] = false;
        }
    }
    let removed = previous
        .iter()
        .copied()
        .zip(unused)
        .filter_map(|(id, unused)| unused.then_some(id))
        .collect();
    (matched, removed)
}

#[derive(Default)]
struct NodePatch {
    writes: BTreeMap<NodeId, Node>,
    removed: Vec<NodeId>,
    created: usize,
    next_node_id: u64,
    next_input_revision: u64,
    resource_deltas: BTreeMap<ResourceId, isize>,
    metadata_removed: usize,
    metadata_added: usize,
}

impl NodePatch {
    fn update_payload(&mut self, old: Option<&NodeKind>, new: Option<&NodeKind>) {
        self.metadata_removed += old.map_or(0, node_metadata);
        self.metadata_added += new.map_or(0, node_metadata);
        let before = old.and_then(NodeKind::referenced_resource);
        let after = new.and_then(NodeKind::referenced_resource);
        if before != after {
            if let Some(id) = before {
                *self.resource_deltas.entry(id).or_default() -= 1;
            }
            if let Some(id) = after {
                *self.resource_deltas.entry(id).or_default() += 1;
            }
        }
    }
}

struct Reconciler<'a> {
    doc: &'a Document,
    resource_updates: &'a BTreeMap<ResourceId, Resource>,
    patch: NodePatch,
}

impl<'a> Reconciler<'a> {
    fn new(
        doc: &'a Document,
        resource_updates: &'a BTreeMap<ResourceId, Resource>,
        engine: &CompilerEngine,
    ) -> Self {
        Self {
            doc,
            resource_updates,
            patch: NodePatch {
                next_node_id: engine.next_node_id,
                next_input_revision: engine.next_input_revision,
                ..NodePatch::default()
            },
        }
    }

    fn remove(&mut self, root: NodeId) {
        let mut pending = vec![root];
        while let Some(id) = pending.pop() {
            let old = &self.doc.nodes[&id];
            self.patch.removed.push(id);
            self.patch.update_payload(Some(&old.kind), None);
            pending.extend(old.children.iter().copied());
        }
    }

    fn node(&mut self, existing: Option<NodeId>, draft: DraftNode, stability: Stability) -> NodeId {
        let old = existing.map(|id| &self.doc.nodes[&id]);
        let id = existing.unwrap_or_else(|| {
            self.patch.created += 1;
            NodeId::new(advance(&mut self.patch.next_node_id))
        });
        let DraftNode {
            kind,
            source,
            body,
            closed,
            children,
        } = draft;
        let previous = old.map_or(&[][..], |node| node.children.as_slice());
        let mut ids = Vec::with_capacity(children.len());
        if previous.is_empty() {
            ids.extend(
                children
                    .into_iter()
                    .map(|child| self.node(None, child, stability)),
            );
        } else {
            let (matches, unused) = match_nodes(self.doc, previous, children.iter());
            for id in unused {
                self.remove(id);
            }
            ids.extend(
                children
                    .into_iter()
                    .zip(matches)
                    .map(|(child, existing)| self.node(existing, child, stability)),
            );
        }
        let children_changed = ids != previous;
        let version_changed = old.is_none_or(|node| {
            // Canonical input is append-only. An unchanged body range still refers to the same bytes.
            node.kind != kind
                || node.source != source
                || node.body != body
                || node.closed != closed
                || node.stability != stability
                || kind
                    .referenced_resource()
                    .is_some_and(|id| self.resource_updates.contains_key(&id))
        });
        let input_changed = version_changed
            || children_changed
            || ids.iter().any(|id| self.patch.writes.contains_key(id));
        if input_changed {
            self.patch
                .update_payload(old.map(|node| &node.kind), Some(&kind));
            self.patch.writes.insert(
                id,
                Node {
                    id,
                    version: NodeVersion::new(
                        old.map_or(0, |node| node.version.get()) + u64::from(version_changed),
                    ),
                    children_version: old.map_or(0, |node| node.children_version)
                        + u64::from(children_changed),
                    input_revision: advance(&mut self.patch.next_input_revision),
                    stability,
                    closed,
                    source,
                    body,
                    kind,
                    children: ids,
                },
            );
        }
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MdStream, SourceMapSegment};

    fn append(engine: &mut CompilerEngine, doc: &mut Document, chunk: &str) -> Update {
        let prev_len = doc.source.len();
        doc.source.push_str(chunk);
        engine.compile_push(doc, prev_len, chunk).unwrap()
    }

    // Exercise the compiler's settled-prefix contract even with the Wave 0 freeze stub.
    fn freeze_before(engine: &mut CompilerEngine, doc: &mut Document, offset: usize) {
        engine.frozen_definition_bytes += engine
            .definitions
            .freeze_before(offset, &mut engine.frozen_definitions);
        engine.frontier.frozen_offset = offset;
        engine.frontier.frozen_root_count = doc
            .blocks()
            .take_while(|node| node.source.end <= offset)
            .count();
        engine.frontier.custom_start_context =
            custom_start_context_at(&doc.source, CustomStartContext::DocumentStart, offset);
        for node in doc
            .nodes
            .values_mut()
            .filter(|node| node.source.end <= offset)
        {
            node.stability = Stability::Stable;
        }
    }

    #[test]
    fn indexes_parser_definition_spans_and_folded_citation_keys() {
        let mut doc = Document::new(1);
        let mut engine = CompilerEngine::default();
        let source = " [Maße\t  WORD]: </co&ouml;rd>\n 'two words'\n\n[@@a]: /ordinary\n[@ a]: /ordinary-too\n[@Maße]: /citation\n\n[MASSE word] [@@a] [@ a] [@MASSE]\n";
        append(&mut engine, &mut doc, source);
        let definition = engine
            .frozen_definitions
            .links
            .get("masse word")
            .or_else(|| engine.definitions.links.get("masse word"))
            .unwrap();
        assert_eq!(
            &source[definition.source.clone()],
            "[Maße\t  WORD]: </co&ouml;rd>\n 'two words'"
        );
        assert_eq!(definition.target(), ("/coörd", Some("two words")));
        assert_eq!(
            parse_citation_key(&normalize_label("  @Maße\t")),
            Some("masse")
        );
        for invalid in ["@@a", "@ a", "@", "@a\u{a0}b"] {
            assert_eq!(parse_citation_key(&normalize_label(invalid)), None);
        }
        let defined: Vec<_> = doc
            .nodes()
            .filter_map(|node| match &node.kind {
                NodeKind::CitationDefinition { key, resource } => Some((key.as_str(), *resource)),
                _ => None,
            })
            .collect();
        assert_eq!(defined.len(), 1);
        assert_eq!(defined[0].0, "masse");
        assert!(doc.nodes().any(|node| matches!(&node.kind, NodeKind::CitationReference { key, resource: Some(id) } if key == "masse" && *id == defined[0].1)));
    }

    #[test]
    fn known_links_override_local_shadows_without_hijacking_outer_links() {
        let mut doc = Document::new(1);
        let mut engine = CompilerEngine::default();
        let prefix = "[Maße\tA]: /first 'first title'\n\nPlain.\n\n";
        append(&mut engine, &mut doc, &format!("{prefix}# Tail\n"));
        freeze_before(&mut engine, &mut doc, prefix.len());
        append(
            &mut engine,
            &mut doc,
            "\n> [MASSE A]: /second\n\n[masse a] ![b][MASSE a]\n\n[read [draft]](/url)\n",
        );
        let targets: Vec<_> = doc
            .nodes()
            .filter_map(|node| match &node.kind {
                NodeKind::Link {
                    destination: Some(dest),
                    title,
                    ..
                }
                | NodeKind::Image {
                    destination: Some(dest),
                    title,
                    ..
                } => Some((dest.as_str(), title.as_deref())),
                _ => None,
            })
            .collect();
        assert_eq!(
            targets,
            [
                ("/first", Some("first title")),
                ("/first", Some("first title")),
                ("/url", None)
            ]
        );
        assert!(
            engine
                .dependencies
                .reverse
                .contains_key(&Dependency::Link("draft".to_owned()))
        );
        assert_eq!(
            engine.frozen_definitions.links.len() + engine.definitions.links.len(),
            1
        );
    }

    #[test]
    fn late_definitions_update_only_dependent_frozen_roots() {
        let mut doc = Document::new(1);
        let mut engine = CompilerEngine::default();
        let prefix = "[read][target] and [@later]\n\n[[^a]]()\n\nIndependent.\n\n";
        append(&mut engine, &mut doc, &format!("{prefix}# Witness\n"));
        freeze_before(&mut engine, &mut doc, prefix.len());
        let (links, footnote, independent) =
            (doc.roots[0], doc.roots[1], doc.nodes[&doc.roots[2]].clone());
        let update = append(
            &mut engine,
            &mut doc,
            "\n[target]: /resolved\n[@later]: /citation\n[^a]: note\n",
        );
        assert_eq!(&doc.roots[..2], &[links, footnote]);
        assert_eq!(doc.node(independent.id), Some(&independent));
        assert!(update.changed_roots.contains(&links) && update.changed_roots.contains(&footnote));
        assert!(!update.changed_roots.contains(&independent.id));
        assert_eq!(engine.metrics.semantic_correction_passes, 1);
        assert!(doc.nodes().any(|node| matches!(&node.kind, NodeKind::Link { destination: Some(dest), .. } if dest == "/resolved")));
        assert!(doc.nodes().any(|node| matches!(&node.kind, NodeKind::CitationReference { key, resource: Some(_) } if key == "later")));
        let child_kinds: Vec<_> = doc
            .node(footnote)
            .unwrap()
            .children
            .iter()
            .map(|id| &doc.nodes[id].kind)
            .collect();
        assert!(
            matches!(child_kinds.as_slice(), [NodeKind::Text { .. }, NodeKind::FootnoteReference { label, resource: Some(_) }, NodeKind::Text { .. }] if label == "a")
        );
    }

    #[test]
    fn lowers_semantic_body_ranges_and_coalesces_adjacent_text() {
        let mut stream = MdStream::new();
        stream.push("plain **bold** A \\* &amp; é ` code ` $x$ ![**alt** &amp; text](/img)\n\n- ~~~\n\tfoo\n  ~~~\n").unwrap();
        stream.finish().unwrap();
        let doc = stream.document();
        let leaves: Vec<_> = doc
            .nodes()
            .filter_map(|node| {
                node.kind
                    .semantic_text()
                    .map(|text| (text, doc.display_text(node.id).unwrap()))
            })
            .collect();
        assert!(leaves.contains(&(&SemanticText::Source, "plain ".into())));
        assert!(leaves.contains(&(&SemanticText::Source, "code".into())));
        assert!(leaves.contains(&(&SemanticText::Source, "x".into())));
        assert!(leaves.contains(&(
            &SemanticText::Normalized(" A * & é ".to_owned()),
            " A * & é ".into()
        )));
        assert!(leaves.contains(&(
            &SemanticText::Normalized("  foo\n".to_owned()),
            "  foo\n".into()
        )));
        let image = doc
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::Image { .. }))
            .unwrap();
        assert!(image.children.is_empty());
        assert_eq!(doc.collect_plain_text(image.id), "alt & text");
        assert!(
            doc.nodes()
                .all(|node| doc.source().get(node.source.clone()).is_some()
                    && doc.source().get(node.body.clone()).is_some())
        );
    }

    #[test]
    fn lowers_mapped_pending_nodes_and_synthetic_code() {
        let raw = "é `raw` ![图](broken";
        let head = raw.find("(broken").unwrap();
        let mut repaired = RepairedTail::identity(&raw[..head]);
        repaired.raw_len = raw.len();
        repaired.text.push_str("(mdstream:pending-image)");
        repaired.segments.push(SourceMapSegment {
            repaired: head..repaired.text.len(),
            raw: head..raw.len(),
        });
        let mut doc = Document::new(1);
        doc.source.push_str(raw);
        let engine = CompilerEngine::default();
        let mut compilation = Compilation::new(&engine, &doc, false);
        let nodes = compilation
            .lower_markdown(
                0..raw.len(),
                Some(&repaired),
                &mut Definitions::new(&DefinitionIndex::default()),
                &mut Vec::new(),
                true,
            )
            .unwrap();
        let image = nodes[0].children.last().unwrap();
        assert!(
            matches!(image.kind, NodeKind::Image { pending: true, destination: None, title: None, resource: None, reference_label: None, ref alt, .. } if alt.resolve(raw, image.body.clone()) == "图")
        );
        assert_eq!(&raw[image.source.clone()], "![图](broken");
        assert!(!image.closed);
        assert!(compilation.resources.updated.is_empty());

        let mut raw = "é `a".to_owned();
        let mut repaired = RepairedTail::identity(&raw);
        repaired.text.push_str(" b`");
        repaired.segments.push(SourceMapSegment {
            repaired: raw.len()..repaired.text.len(),
            raw: raw.len()..raw.len(),
        });
        mem::swap(&mut doc.source, &mut raw);
        let mut compilation = Compilation::new(&engine, &doc, false);
        let nodes = compilation
            .lower_markdown(
                0..doc.source.len(),
                Some(&repaired),
                &mut Definitions::new(&DefinitionIndex::default()),
                &mut Vec::new(),
                true,
            )
            .unwrap();
        let code = nodes[0].children.last().unwrap();
        assert!(
            matches!(&code.kind, NodeKind::InlineCode { text: SemanticText::Normalized(text) } if text == "a b")
        );
        assert_eq!(&doc.source[code.body.clone()], "a");
        assert!(!code.closed);
    }

    #[test]
    fn resource_reversion_invalidates_freshness_in_unchanged_parents() {
        let mut doc = Document::new(1);
        let mut engine = CompilerEngine::default();
        append(&mut engine, &mut doc, "[@ref]\n\n[@ref]: /a\n");
        let root = doc.nodes[&doc.roots[0]].clone();
        let reference = doc.nodes[&root.children[0]].clone();
        let resource = doc.resources[&reference.kind.referenced_resource().unwrap()].clone();
        let first_key = doc.freshness_key(root.id, 1, 1).unwrap();
        let change = append(&mut engine, &mut doc, "'title'");
        assert!(change.resources_changed);
        assert!(!first_key.is_current(&doc, 1));
        assert!(
            matches!(&doc.resources[&resource.id].kind, ResourceKind::Citation { title: Some(title), .. } if title == "title")
        );
        let second_key = doc.freshness_key(root.id, 1, 2).unwrap();
        let revert = append(&mut engine, &mut doc, "x");
        assert!(revert.resources_changed);
        assert!(!first_key.is_current(&doc, 1) && !second_key.is_current(&doc, 1));
        assert_eq!(
            doc.node(root.id).unwrap().children_version,
            root.children_version
        );
        assert_eq!(doc.node(root.id).unwrap().version, root.version);
        let current = doc.node(reference.id).unwrap();
        assert_eq!(current.kind, reference.kind);
        assert_eq!(current.version.get(), reference.version.get() + 2);
        assert_eq!(doc.resources[&resource.id].kind, resource.kind);
        assert_eq!(doc.resources[&resource.id].version, resource.version + 2);
    }

    #[test]
    fn frozen_definitions_leave_only_mutable_keys_in_the_frontier_index() {
        let mut doc = Document::new(1);
        let mut engine = CompilerEngine::default();
        let mut prefix = String::new();
        for i in 0..1_000 {
            use std::fmt::Write;
            writeln!(prefix, "[label-{i}]: /first").unwrap();
        }
        prefix.push_str("\n[^note]: original\n\n# Witness\n");
        append(&mut engine, &mut doc, &prefix);
        assert_eq!(engine.frozen_definitions.links.len(), 1_000);
        assert_eq!(engine.frozen_definitions.footnotes.len(), 1);
        assert_eq!(engine.definitions.len(), 0);
        let frozen_bytes = engine.frozen_definition_bytes;
        append(
            &mut engine,
            &mut doc,
            "\n[label-1] [^note]\n\n[label-1]: /shadow\n[late]: /late\n",
        );
        assert_eq!(engine.frozen_definition_bytes, frozen_bytes);
        assert_eq!(engine.definitions.len(), 1);
        assert!(engine.definitions.links.contains_key("late"));
        assert!(doc.nodes().any(|node| matches!(&node.kind,
            NodeKind::Link { destination: Some(dest), .. } if dest == "/first"
        )));
        assert!(doc.nodes().any(|node| matches!(&node.kind,
            NodeKind::FootnoteReference { label, .. } if label == "note"
        )));
    }

    #[test]
    fn draft_node_limit_stops_at_the_first_excess_node() {
        let mut stream = MdStream::builder()
            .limits(Limits {
                max_nodes: 4,
                ..Limits::default()
            })
            .build()
            .unwrap();
        let before = stream.document().clone();
        assert_eq!(
            stream.push(&"# heading\n".repeat(1_000)),
            Err(StreamError::LimitExceeded {
                kind: LimitKind::Nodes,
                limit: 4,
                actual: 5
            })
        );
        assert_eq!(stream.document(), &before);
        assert_eq!(stream.metrics().parse_passes, 0);

        stream.push("![alt **with emphasis**](/image)").unwrap();
        stream.finish().unwrap();
        assert_eq!(stream.document().nodes().count(), 2);
    }

    #[test]
    fn projection_limits_roll_back_nodes_indexes_and_metrics() {
        let cases = [
            (
                Limits {
                    max_nodes: 3,
                    ..Limits::default()
                },
                "\n\nsecond",
                LimitKind::Nodes,
            ),
            (
                Limits {
                    max_depth: 2,
                    ..Limits::default()
                },
                " **deep**",
                LimitKind::Depth,
            ),
            (
                Limits {
                    max_definitions: 1,
                    ..Limits::default()
                },
                "\n\n[a]: /a\n[b]: /b\n",
                LimitKind::Definitions,
            ),
            (
                Limits {
                    max_definition_edges: 1,
                    ..Limits::default()
                },
                " [read][a] [b]",
                LimitKind::DefinitionEdges,
            ),
            (
                Limits {
                    max_metadata_bytes: 8,
                    ..Limits::default()
                },
                " [link](/too-long)",
                LimitKind::MetadataBytes,
            ),
        ];
        for (limits, chunk, expected) in cases {
            let mut doc = Document::new(1);
            let mut engine = CompilerEngine::new(Vec::new(), limits, None);
            append(&mut engine, &mut doc, "start");
            let prev_len = doc.source.len();
            doc.source.push_str(chunk);
            let before = doc.clone();
            let before_engine = format!("{engine:?}");
            assert!(
                matches!(engine.compile_push(&mut doc, prev_len, chunk), Err(StreamError::LimitExceeded { kind, .. }) if kind == expected)
            );
            assert_eq!(doc, before);
            assert_eq!(format!("{engine:?}"), before_engine);
        }
    }

    #[test]
    fn public_push_keeps_pending_cr_and_metrics_after_limit_error() {
        let mut stream = MdStream::builder()
            .limits(Limits {
                max_depth: 2,
                ..Limits::default()
            })
            .build()
            .unwrap();
        stream.push("start\r").unwrap();
        let before = stream.document().clone();
        let metrics = stream.metrics();
        assert!(matches!(
            stream.push("**deep**\r"),
            Err(StreamError::LimitExceeded {
                kind: LimitKind::Depth,
                ..
            })
        ));
        assert_eq!(stream.document(), &before);
        assert_eq!(stream.metrics(), metrics);
        stream.push("").unwrap();
        assert_eq!(stream.document(), &before);
        stream.push("b").unwrap();
        assert_eq!(stream.document().source(), "start\nb");
    }

    #[test]
    fn final_reconcile_is_atomic_and_preserves_existing_ids() {
        let mut doc = Document::new(1);
        let mut engine = CompilerEngine::default();
        let prefix = "old\n\n";
        append(&mut engine, &mut doc, &format!("{prefix}# Next\n"));
        freeze_before(&mut engine, &mut doc, prefix.len());
        engine.limits.max_nodes = 3;
        let before = doc.clone();
        let before_engine = format!("{engine:?}");
        assert!(matches!(
            engine.compile_finish(&mut doc),
            Err(StreamError::LimitExceeded {
                kind: LimitKind::Nodes,
                ..
            })
        ));
        assert_eq!(doc, before);
        assert_eq!(format!("{engine:?}"), before_engine);
        engine.limits = Limits::default();
        let update = engine.compile_finish(&mut doc).unwrap();
        assert!(update.is_finished && !update.roots_changed);
        assert_eq!(doc.roots(), before.roots());
        assert_eq!(doc.nodes[&doc.roots[0]], before.nodes[&doc.roots[0]]);
        assert!(doc.nodes().all(|node| node.stability == Stability::Stable));
        assert_eq!(update.changed_roots, [doc.roots[1]]);
    }

    #[test]
    fn code_append_checks_limits_and_text_append_updates_each_ancestor_once() {
        let mut doc = Document::new(1);
        let mut engine = CompilerEngine::default();
        append(&mut engine, &mut doc, "Hello");
        let root = doc.nodes[&doc.roots[0]].clone();
        let leaf = doc.nodes[&root.children[0]].clone();
        doc.source.push_str(" world");
        let update = engine
            .apply_append(
                &mut doc,
                5,
                FastPathPlan::ExtendTextLeaf {
                    leaf_id: leaf.id,
                    ancestors: vec![leaf.id, root.id],
                    appended_range: 5..11,
                },
            )
            .unwrap();
        assert_eq!(update.changed_nodes, [leaf.id, root.id]);
        assert_eq!(update.changed_roots, [root.id]);
        assert_eq!(
            update.text_appends,
            [TextAppend {
                node_id: leaf.id,
                range: 5..11
            }]
        );
        assert_eq!(doc.nodes[&leaf.id].version, leaf.version.next());
        assert_eq!(doc.nodes[&root.id].version, root.version.next());
        assert_eq!(doc.collect_plain_text(root.id), "Hello world");

        let mut doc = Document::new(1);
        let mut engine = CompilerEngine::default();
        append(&mut engine, &mut doc, "- ~~~\n\tfoo");
        let code = doc
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::CodeBlock { .. }))
            .unwrap()
            .id;
        let prev_len = doc.source.len();
        doc.source.push('x');
        engine.limits.max_metadata_bytes = engine.metadata_bytes;
        let before = doc.clone();
        let before_engine = format!("{engine:?}");
        let list = doc.roots[0];
        let plan = FastPathPlan::ExtendOpenCodeFence {
            code_node_id: code,
            ancestors: vec![doc.nodes[&list].children[0], list],
            appended_range: prev_len..doc.source.len(),
            normalized_delta: Some("x".to_owned()),
        };
        assert!(matches!(
            engine.apply_append(&mut doc, prev_len, plan.clone()),
            Err(StreamError::LimitExceeded {
                kind: LimitKind::MetadataBytes,
                ..
            })
        ));
        assert_eq!(doc, before);
        assert_eq!(format!("{engine:?}"), before_engine);
        engine.limits = Limits::default();
        let update = engine.apply_append(&mut doc, prev_len, plan).unwrap();
        assert_eq!(update.changed_roots, [list]);
        assert_eq!(doc.display_text(code).as_deref(), Some("  foox"));
    }

    #[test]
    fn definition_barrier_retains_a_possible_multiline_title() {
        let mut engine = CompilerEngine::default();
        let mut doc = Document::new(1);
        let prefix = "# Witness\n\n";
        let raw = format!("{prefix} [x]: /\n'partial");
        append(&mut engine, &mut doc, &raw);
        assert_eq!(
            earliest_unclaimed_definition(&raw, 0..raw.len(), &engine.definitions),
            Some(prefix.len() + 1)
        );
        let raw = format!("{prefix} [x]: ");
        assert_eq!(
            earliest_unclaimed_definition(&raw, 0..raw.len(), &DefinitionIndex::default()),
            Some(prefix.len() + 1)
        );
    }
}
