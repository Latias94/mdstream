mod index;
mod lower;
mod reconcile;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use pulldown_cmark::Options;

use crate::{
    Document, LimitKind, Limits, NodeId, NodeKind, SemanticText, Stability, StreamError,
    StreamMetrics, TextAppend, Update,
    custom::{CustomBlockSpec, CustomStartContext, custom_start_context_at},
    frontier::{
        FastPathCache, FastPathPlan, FrontierState, analyze_freeze, is_commonmark_blank_line,
        next_checkpoint_after, should_compile_now, try_fast_path,
    },
    repair::TailRepairOptions,
};

use self::{
    index::{
        DefinitionIndex, Definitions, Dependency, DependencyIndex, LinkDefinition, ResourceIndex,
    },
    lower::{Compilation, CompilationResult, DraftRoot, Projection},
    reconcile::{Reconciler, compatible},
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
        let mut freeze = analyze_freeze(
            &doc.source[draft.base..],
            draft.base,
            &summaries,
            draft.unclosed_custom_start,
            draft.earliest_unclaimed_def_start,
            draft.context,
            finishing,
        );
        let previous_cut = self.frontier.frozen_offset;
        if full_projection && freeze.next_frozen_offset < previous_cut {
            // A full reparse can hide the successor that originally proved a cut, for example
            // when that successor becomes a link definition. Retain the established boundary
            // if the new projection still splits there.
            let stable_roots = summaries.partition_point(|root| root.source.end <= previous_cut);
            if summaries
                .get(stable_roots)
                .is_none_or(|root| root.source.start >= previous_cut)
            {
                freeze.stable_draft_roots = stable_roots;
                freeze.next_frozen_offset = previous_cut;
                freeze.next_custom_context = self.frontier.custom_start_context;
            }
        }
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
        let old_roots = &doc.roots[replace_start..];
        let patch = Reconciler::new(doc, resources.updates(), self).roots(
            old_roots,
            draft.roots,
            corrections,
            freeze.stable_draft_roots,
        )?;
        let roots_changed = patch.roots != old_roots;
        let node_count = doc.nodes.len() - patch.removed.len() + patch.created;
        check_limit(LimitKind::Nodes, self.limits.max_nodes, node_count)?;
        check_limit(
            LimitKind::Definitions,
            self.limits.max_definitions,
            frozen_definition_count + definitions.len(),
        )?;
        let edge_count = self.dependencies.count_after(&patch.dependencies);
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
            doc.roots.extend(patch.roots);
        }
        let resources_changed = resource_patch.apply(doc, &mut self.resources);
        self.dependencies.apply(patch.dependencies, edge_count);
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
            changed_roots: patch.changed_roots,
            newly_stabilized_roots: patch.newly_stabilized_roots,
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
