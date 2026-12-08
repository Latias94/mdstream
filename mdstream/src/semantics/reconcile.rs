use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
};

use crate::{
    Document, LimitKind, Node, NodeId, NodeKind, NodeVersion, Resource, ResourceId, Stability,
    StreamError,
};

use super::{
    CompilerEngine, advance, check_limit,
    index::{Dependency, node_metadata},
    lower::{DraftNode, DraftRoot},
};

fn validate_depth(root: &DraftNode, limit: usize) -> Result<(), StreamError> {
    let mut pending = vec![(root, 1)];
    while let Some((node, depth)) = pending.pop() {
        check_limit(LimitKind::Depth, limit, depth)?;
        pending.extend(node.children.iter().map(|child| (child, depth + 1)));
    }
    Ok(())
}

pub(super) fn compatible(old: &NodeKind, draft: &NodeKind) -> bool {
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
pub(super) struct ReconcilePatch {
    pub(super) writes: BTreeMap<NodeId, Node>,
    pub(super) removed: Vec<NodeId>,
    pub(super) created: usize,
    pub(super) next_node_id: u64,
    pub(super) next_input_revision: u64,
    pub(super) resource_deltas: BTreeMap<ResourceId, isize>,
    pub(super) metadata_removed: usize,
    pub(super) metadata_added: usize,
    pub(super) roots: Vec<NodeId>,
    pub(super) changed_roots: Vec<NodeId>,
    pub(super) newly_stabilized_roots: Vec<NodeId>,
    pub(super) dependencies: BTreeMap<NodeId, BTreeSet<Dependency>>,
}

impl ReconcilePatch {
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

pub(super) struct Reconciler<'a> {
    doc: &'a Document,
    resource_updates: &'a BTreeMap<ResourceId, Resource>,
    max_depth: usize,
    patch: ReconcilePatch,
}

impl<'a> Reconciler<'a> {
    pub(super) fn new(
        doc: &'a Document,
        resource_updates: &'a BTreeMap<ResourceId, Resource>,
        engine: &CompilerEngine,
    ) -> Self {
        Self {
            doc,
            resource_updates,
            max_depth: engine.limits.max_depth,
            patch: ReconcilePatch {
                next_node_id: engine.next_node_id,
                next_input_revision: engine.next_input_revision,
                ..ReconcilePatch::default()
            },
        }
    }

    pub(super) fn roots(
        mut self,
        previous: &[NodeId],
        drafts: Vec<DraftRoot>,
        corrections: BTreeMap<NodeId, DraftRoot>,
        stable_count: usize,
    ) -> Result<ReconcilePatch, StreamError> {
        for (id, root) in corrections {
            self.root(Some(id), root, Stability::Stable)?;
        }
        let (matches, unused) =
            match_nodes(self.doc, previous, drafts.iter().map(|root| &root.node));
        for id in unused {
            self.patch.dependencies.insert(id, BTreeSet::new());
            self.remove(id);
        }
        self.patch.roots.reserve(drafts.len());
        for (index, (root, matched)) in drafts.into_iter().zip(matches).enumerate() {
            let stability = if index < stable_count {
                Stability::Stable
            } else {
                Stability::Provisional
            };
            let id = self.root(matched, root, stability)?;
            self.patch.roots.push(id);
        }
        Ok(self.patch)
    }

    fn root(
        &mut self,
        existing: Option<NodeId>,
        draft: DraftRoot,
        stability: Stability,
    ) -> Result<NodeId, StreamError> {
        validate_depth(&draft.node, self.max_depth)?;
        let id = self.node(existing, draft.node, stability);
        self.patch.dependencies.insert(id, draft.dependencies);
        if self.patch.writes.contains_key(&id) {
            self.patch.changed_roots.push(id);
        }
        // Compare against the committed document, including for targeted corrections.
        if stability == Stability::Stable
            && existing.is_none_or(|id| self.doc.nodes[&id].stability != Stability::Stable)
        {
            self.patch.newly_stabilized_roots.push(id);
        }
        Ok(id)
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
