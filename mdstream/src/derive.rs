//! Runtime-agnostic derived artifact contract for streaming block extensions.
//!
//! Implement [`NodeRenderer`] for synchronous CPU renderers such as Mermaid ASCII/SVG/DrawList
//! (`merman`), syntax highlighters (`syntect`/`tree-sitter`), math engines, or custom AI blocks,
//! then drive it either synchronously ([`DerivedCache::sync_update`]) or off-thread
//! ([`DerivedCache::plan_update`] + [`DerivedCache::commit`]).

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use crate::{Document, FreshnessKey, Node, NodeId, NodeKind, Stability, Update};

/// When a [`NodeRenderer`] wants to run on a matching node while streaming.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum TriggerPolicy {
    /// Only run once the node is structurally closed (`node.is_closed() || doc.is_finished()`).
    OnClose,
    /// Run when the node closes, or whenever its body gains/changes completed lines (`\n`).
    ///
    /// Ideal for line-oriented DSLs such as Mermaid ASCII/SVG so half-typed edges do not thrash
    /// the parser on every token.
    #[default]
    OnLineOrClose,
    /// Run on every update while streaming (ideal for fast incremental highlighters).
    Live,
}

/// Result returned by [`NodeRenderer::render`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderOutcome<T, E> {
    /// Produced a usable artifact (provisional until the node closes or the document finishes).
    Ready(T),
    /// Input is still incomplete mid-stream; retain any previous `Ready` value (`last_good`)
    /// without treating this tick as an error.
    Pending,
    /// Authoritative failure (typically returned once `input.is_final_input()` is `true`).
    Failed(E),
}

/// Borrowed, zero-copy input snapshot passed to [`NodeRenderer::render`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInput<'a> {
    pub id: NodeId,
    pub key: FreshnessKey,
    pub kind: &'a NodeKind,
    /// Resolved semantic text via [`Document::display_text`] (already decoded and stripped of
    /// enclosing list/blockquote prefixes).
    pub text: Cow<'a, str>,
    /// Byte offset into `text` where newly appended bytes begin when `text` strictly extends the
    /// previously dispatched text for this node; `None` on first render or non-append edits.
    pub appended_from: Option<usize>,
    /// Whether this node is structurally closed (`Node::is_closed()`).
    pub closed: bool,
    /// Whether this node has settled past the mutable streaming frontier.
    pub stable: bool,
    /// Whether the owning [`Document`] has finished streaming.
    pub doc_finished: bool,
}

impl<'a> NodeInput<'a> {
    /// Returns `true` when no further streaming bytes can arrive for this node.
    pub const fn is_final_input(&self) -> bool {
        self.closed || self.doc_finished
    }

    /// Returns the prefix of `text` ending on the last completed line (`\n`) while streaming, or
    /// the full `text` once [`Self::is_final_input`] is `true`.
    ///
    /// Line-oriented DSL renderers (such as Mermaid ASCII) can pass `input.completed_lines()`
    /// directly to their parser to avoid syntax errors on a half-streamed trailing line.
    pub fn completed_lines(&self) -> &str {
        completed_lines_slice(&self.text, self.is_final_input())
    }

    pub fn code_language(&self) -> Option<&str> {
        self.kind.code_language()
    }

    pub fn is_mermaid(&self) -> bool {
        self.kind.is_mermaid_code_block()
    }
}

/// Owned, `Send + 'static` snapshot produced by [`DerivedCache::plan_update`] for off-thread or
/// async execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderJob {
    pub id: NodeId,
    pub key: FreshnessKey,
    pub kind: NodeKind,
    pub text: String,
    pub appended_from: Option<usize>,
    pub closed: bool,
    pub stable: bool,
    pub doc_finished: bool,
}

impl RenderJob {
    /// Borrow this job as a [`NodeInput`] so the exact same [`NodeRenderer::render`] method runs
    /// identically on background threads.
    pub fn as_input(&self) -> NodeInput<'_> {
        NodeInput {
            id: self.id,
            key: self.key,
            kind: &self.kind,
            text: Cow::Borrowed(&self.text),
            appended_from: self.appended_from,
            closed: self.closed,
            stable: self.stable,
            doc_finished: self.doc_finished,
        }
    }

    pub const fn is_final_input(&self) -> bool {
        self.closed || self.doc_finished
    }

    pub fn completed_lines(&self) -> &str {
        completed_lines_slice(&self.text, self.is_final_input())
    }

    pub fn code_language(&self) -> Option<&str> {
        self.kind.code_language()
    }

    pub fn is_mermaid(&self) -> bool {
        self.kind.is_mermaid_code_block()
    }
}

/// Runtime-agnostic contract for derived node renderers (Mermaid ASCII/SVG/DrawList, syntax
/// highlighting, math, custom AI blocks).
pub trait NodeRenderer {
    type Output: Send + 'static;
    type Error: Send + 'static;

    /// Configuration revision folded into [`FreshnessKey`].
    ///
    /// Increment this value whenever external rendering configuration changes (for example,
    /// terminal viewport width, color theme, or ASCII/Unicode charset) so cached artifacts
    /// invalidate automatically.
    fn config_version(&self) -> u64 {
        1
    }

    /// Streaming trigger policy. Defaults to [`TriggerPolicy::OnLineOrClose`].
    fn trigger_policy(&self) -> TriggerPolicy {
        TriggerPolicy::OnLineOrClose
    }

    /// Fast predicate selecting which nodes this renderer handles (e.g. `node.is_mermaid()`).
    fn matches(&self, node: &Node) -> bool;

    /// Derive output from a borrowed node snapshot.
    ///
    /// While `!input.is_final_input()`, return [`RenderOutcome::Pending`] on incomplete syntax so
    /// [`DerivedCache`] preserves the last valid artifact without flickering.
    fn render(&self, input: &NodeInput<'_>) -> RenderOutcome<Self::Output, Self::Error>;
}

/// Lifecycle state of one cached derived artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case", tag = "kind"))]
pub enum ArtifactStatus {
    /// Waiting for enough streaming input or background completion; no artifact exists yet.
    Pending,
    /// A usable artifact is stored in [`ArtifactEntry::value`].
    ///
    /// `finalized` is `true` only when [`ArtifactEntry::value_key`] matches the current live node
    /// revision and configuration and the node is closed (or the document is finished).
    Ready { finalized: bool },
    /// Rendering failed authoritatively; see [`ArtifactEntry::error`].
    Failed,
}

/// Cached derived artifact state for one matching [`NodeId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactEntry<T, E> {
    pub node_id: NodeId,
    pub status: ArtifactStatus,
    /// Latest usable artifact, retained across provisional `Pending` ticks to avoid UI flicker.
    pub value: Option<T>,
    /// Freshness key that produced [`Self::value`], if any.
    pub value_key: Option<FreshnessKey>,
    /// Terminal error if [`Self::status`] is [`ArtifactStatus::Failed`].
    pub error: Option<E>,
    /// Most recent dispatched job key that has not yet committed, if any.
    pub in_flight: Option<FreshnessKey>,
}

impl<T, E> ArtifactEntry<T, E> {
    fn new(node_id: NodeId) -> Self {
        Self {
            node_id,
            status: ArtifactStatus::Pending,
            value: None,
            value_key: None,
            error: None,
            in_flight: None,
        }
    }

    pub fn value(&self) -> Option<&T> {
        self.value.as_ref()
    }

    pub fn error(&self) -> Option<&E> {
        self.error.as_ref()
    }

    pub const fn is_finalized(&self) -> bool {
        matches!(self.status, ArtifactStatus::Ready { finalized: true })
    }

    pub const fn is_pending(&self) -> bool {
        matches!(self.status, ArtifactStatus::Pending)
    }
}

/// Work plan returned by [`DerivedCache::plan_update`] and [`DerivedCache::plan_all`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchPlan {
    /// New jobs to execute (each carries a strictly monotonic `FreshnessKey::request_generation`).
    pub jobs: Vec<RenderJob>,
    /// Previously in-flight keys superseded by a newer revision, configuration change, node
    /// removal, or stream reset. Hosts can wire these directly into cancellation tokens such as
    /// `merman::OperationControl`.
    pub cancelled: Vec<FreshnessKey>,
    /// Node IDs whose cache entries were removed.
    pub removed: Vec<NodeId>,
}

impl DispatchPlan {
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty() && self.cancelled.is_empty() && self.removed.is_empty()
    }
}

#[derive(Debug, Clone)]
struct Slot<T, E> {
    entry: ArtifactEntry<T, E>,
    last_dispatched_revision: Option<u64>,
    last_dispatched_final: bool,
    last_dispatched_text: Option<String>,
    last_dispatched_completed: Option<String>,
}

impl<T, E> Slot<T, E> {
    fn new(node_id: NodeId) -> Self {
        Self {
            entry: ArtifactEntry::new(node_id),
            last_dispatched_revision: None,
            last_dispatched_final: false,
            last_dispatched_text: None,
            last_dispatched_completed: None,
        }
    }
}

/// Stateful, flicker-free cache coordinating sync or async [`NodeRenderer`] execution against
/// [`Document`] and [`Update`].
#[derive(Debug, Clone)]
pub struct DerivedCache<T, E> {
    session_generation: Option<u64>,
    config_version: Option<u64>,
    next_request_generation: u64,
    slots: BTreeMap<NodeId, Slot<T, E>>,
}

impl<T, E> Default for DerivedCache<T, E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, E> DerivedCache<T, E> {
    pub fn new() -> Self {
        Self {
            session_generation: None,
            config_version: None,
            next_request_generation: 0,
            slots: BTreeMap::new(),
        }
    }

    pub fn get(&self, id: NodeId) -> Option<&ArtifactEntry<T, E>> {
        self.slots.get(&id).map(|slot| &slot.entry)
    }

    pub fn entries(&self) -> impl Iterator<Item = &ArtifactEntry<T, E>> {
        self.slots.values().map(|slot| &slot.entry)
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn clear(&mut self) {
        self.slots.clear();
        self.session_generation = None;
        self.config_version = None;
    }

    /// Synchronously evaluate all matching nodes affected by `update` (or all nodes when
    /// `renderer.config_version()` changed or the stream reset), returning changed `NodeId`s.
    pub fn sync_update<R>(&mut self, doc: &Document, update: &Update, renderer: &R) -> Vec<NodeId>
    where
        R: NodeRenderer<Output = T, Error = E>,
    {
        let plan = self.plan_update(doc, update, renderer);
        self.execute_plan_sync(doc, plan, renderer)
    }

    /// Synchronously reconcile all matching nodes currently in `doc`, returning changed `NodeId`s.
    pub fn sync_all<R>(&mut self, doc: &Document, renderer: &R) -> Vec<NodeId>
    where
        R: NodeRenderer<Output = T, Error = E>,
    {
        let plan = self.plan_all(doc, renderer);
        self.execute_plan_sync(doc, plan, renderer)
    }

    fn execute_plan_sync<R>(
        &mut self,
        doc: &Document,
        plan: DispatchPlan,
        renderer: &R,
    ) -> Vec<NodeId>
    where
        R: NodeRenderer<Output = T, Error = E>,
    {
        let cfg = renderer.config_version();
        let mut changed = BTreeSet::new();
        for id in plan.removed {
            changed.insert(id);
        }
        for job in plan.jobs {
            let outcome = renderer.render(&job.as_input());
            if self.commit(doc, job.key, outcome, cfg) {
                changed.insert(job.id);
            }
        }
        changed.into_iter().collect()
    }

    /// Plan off-thread jobs and cancellations for one [`Update`].
    ///
    /// Automatically detects stream resets (`update.full_reset` or changed `session_generation`)
    /// and renderer `config_version()` bumps (invalidating and re-planning all matching nodes).
    pub fn plan_update<R>(&mut self, doc: &Document, update: &Update, renderer: &R) -> DispatchPlan
    where
        R: NodeRenderer<Output = T, Error = E>,
    {
        let cfg = renderer.config_version();
        let session_changed = self.session_generation != Some(doc.session_generation());
        let config_changed = self.config_version.is_some_and(|prev| prev != cfg);
        if update.full_reset || session_changed || config_changed {
            return self.plan_all(doc, renderer);
        }
        self.config_version = Some(cfg);

        let mut plan = DispatchPlan::default();
        for &id in &update.removed_nodes {
            self.remove_slot(id, &mut plan);
        }

        let mut candidates: BTreeSet<NodeId> = update.changed_nodes.iter().copied().collect();
        if update.is_finished {
            // Finalizing the document may close matching nodes that had no further text edits.
            for node in doc.nodes() {
                if renderer.matches(node) {
                    candidates.insert(node.id);
                }
            }
        }

        for id in candidates {
            self.consider_node(doc, id, renderer, &mut plan);
        }
        plan
    }

    /// Plan jobs and cancellations across all matching nodes currently present in `doc`.
    pub fn plan_all<R>(&mut self, doc: &Document, renderer: &R) -> DispatchPlan
    where
        R: NodeRenderer<Output = T, Error = E>,
    {
        let cfg = renderer.config_version();
        let session_changed = self.session_generation != Some(doc.session_generation());
        let config_changed = self.config_version.is_some_and(|prev| prev != cfg);

        let mut plan = DispatchPlan::default();
        if session_changed {
            let existing: Vec<NodeId> = self.slots.keys().copied().collect();
            for id in existing {
                self.remove_slot(id, &mut plan);
            }
        } else {
            let stale_ids: Vec<NodeId> = self
                .slots
                .keys()
                .copied()
                .filter(|id| doc.node(*id).is_none_or(|node| !renderer.matches(node)))
                .collect();
            for id in stale_ids {
                self.remove_slot(id, &mut plan);
            }
            if config_changed {
                for slot in self.slots.values_mut() {
                    if let Some(in_flight) = slot.entry.in_flight.take() {
                        plan.cancelled.push(in_flight);
                    }
                    // Retain last_good value visually until the new config finishes, while clearing
                    // stale config errors and dispatch markers so every matching node reruns.
                    slot.entry.error = None;
                    if slot.entry.value.is_some() {
                        slot.entry.status = ArtifactStatus::Ready { finalized: false };
                    } else {
                        slot.entry.status = ArtifactStatus::Pending;
                    }
                    slot.last_dispatched_revision = None;
                    slot.last_dispatched_final = false;
                    slot.last_dispatched_completed = None;
                }
            }
        }

        self.session_generation = Some(doc.session_generation());
        self.config_version = Some(cfg);

        for node in doc.nodes() {
            if renderer.matches(node) {
                self.consider_node(doc, node.id, renderer, &mut plan);
            }
        }
        plan
    }

    /// Commit a completed [`RenderOutcome`] produced for `key`.
    ///
    /// Returns `true` if the entry changed:
    /// - Rejects stale results from earlier sessions (`session_generation`), earlier configs
    ///   (`config_version`), removed nodes, or out-of-order older `request_generation`s.
    /// - Accepts strictly newer progressive streaming previews even if additional tokens arrived
    ///   while the job was running, marking `Ready { finalized: true }` only when
    ///   `key.is_current(doc, current_config_version)` and the node is closed or the doc finished.
    /// - On [`RenderOutcome::Pending`], preserves any existing `value` (`last_good`) without error.
    pub fn commit(
        &mut self,
        doc: &Document,
        key: FreshnessKey,
        outcome: RenderOutcome<T, E>,
        current_config_version: u64,
    ) -> bool {
        if key.session_generation != doc.session_generation()
            || key.processor_config_version != current_config_version
            || self.session_generation != Some(doc.session_generation())
        {
            return false;
        }
        let Some(node) = doc.node(key.node_id) else {
            return false;
        };
        let Some(slot) = self.slots.get_mut(&key.node_id) else {
            return false;
        };
        if slot.entry.in_flight == Some(key) {
            slot.entry.in_flight = None;
        }
        if slot
            .entry
            .value_key
            .is_some_and(|prev| prev.request_generation > key.request_generation)
        {
            return false;
        }

        let is_exact_current = key.is_current(doc, current_config_version);
        let is_final = is_exact_current && (node.is_closed() || doc.is_finished());

        match outcome {
            RenderOutcome::Ready(value) => {
                slot.entry.value = Some(value);
                slot.entry.value_key = Some(key);
                slot.entry.error = None;
                slot.entry.status = ArtifactStatus::Ready {
                    finalized: is_final,
                };
                true
            }
            RenderOutcome::Pending => {
                // Keep any previous usable preview intact; mark non-finalized if still streaming.
                if slot.entry.value.is_some() {
                    let prev_status = slot.entry.status;
                    slot.entry.status = ArtifactStatus::Ready { finalized: false };
                    prev_status != slot.entry.status
                } else {
                    let prev_status = slot.entry.status;
                    slot.entry.status = ArtifactStatus::Pending;
                    prev_status != slot.entry.status
                }
            }
            RenderOutcome::Failed(error) => {
                // Only surface failures produced for the exact current node revision; failures from
                // already-superseded revisions are discarded so newer streaming state is never clobbered.
                if !is_exact_current {
                    return false;
                }
                slot.entry.error = Some(error);
                slot.entry.status = ArtifactStatus::Failed;
                true
            }
        }
    }

    fn remove_slot(&mut self, id: NodeId, plan: &mut DispatchPlan) {
        if let Some(slot) = self.slots.remove(&id) {
            if let Some(in_flight) = slot.entry.in_flight {
                plan.cancelled.push(in_flight);
            }
            plan.removed.push(id);
        }
    }

    fn consider_node<R>(
        &mut self,
        doc: &Document,
        id: NodeId,
        renderer: &R,
        plan: &mut DispatchPlan,
    ) where
        R: NodeRenderer<Output = T, Error = E>,
    {
        let Some(node) = doc.node(id) else {
            self.remove_slot(id, plan);
            return;
        };
        if !renderer.matches(node) {
            self.remove_slot(id, plan);
            return;
        }

        let cfg = renderer.config_version();
        let policy = renderer.trigger_policy();
        let closed = node.is_closed();
        let doc_finished = doc.is_finished();
        let is_final = closed || doc_finished;
        let text = doc.display_text(id).unwrap_or(Cow::Borrowed(""));

        let slot = self.slots.entry(id).or_insert_with(|| Slot::new(id));
        if slot.last_dispatched_revision == Some(node.input_revision)
            && slot.last_dispatched_final == is_final
        {
            return;
        }

        let should_dispatch = match policy {
            TriggerPolicy::OnClose => is_final,
            TriggerPolicy::Live => true,
            TriggerPolicy::OnLineOrClose => {
                if is_final {
                    true
                } else {
                    let completed = completed_lines_slice(&text, false);
                    !completed.is_empty()
                        && slot.last_dispatched_completed.as_deref() != Some(completed)
                }
            }
        };

        if !should_dispatch {
            if matches!(slot.entry.status, ArtifactStatus::Ready { finalized: true }) {
                slot.entry.status = ArtifactStatus::Ready { finalized: false };
            }
            return;
        }

        let appended_from = slot
            .last_dispatched_text
            .as_deref()
            .filter(|prev| text.starts_with(prev))
            .map(str::len);

        if let Some(prev_in_flight) = slot.entry.in_flight.take() {
            plan.cancelled.push(prev_in_flight);
        }

        self.next_request_generation = self.next_request_generation.wrapping_add(1).max(1);
        let Some(key) = doc.freshness_key(id, cfg, self.next_request_generation) else {
            return;
        };

        let owned_text = text.into_owned();
        let completed_owned = completed_lines_slice(&owned_text, is_final).to_owned();
        slot.entry.in_flight = Some(key);
        if matches!(slot.entry.status, ArtifactStatus::Ready { finalized: true }) {
            slot.entry.status = ArtifactStatus::Ready { finalized: false };
        }
        slot.last_dispatched_revision = Some(node.input_revision);
        slot.last_dispatched_final = is_final;
        slot.last_dispatched_completed = Some(completed_owned);
        slot.last_dispatched_text = Some(owned_text.clone());

        plan.jobs.push(RenderJob {
            id,
            key,
            kind: node.kind.clone(),
            text: owned_text,
            appended_from,
            closed,
            stable: node.stability() == Stability::Stable,
            doc_finished,
        });
    }
}

fn completed_lines_slice(text: &str, is_final: bool) -> &str {
    if is_final {
        return text;
    }
    match text.rfind('\n') {
        Some(idx) => &text[..=idx],
        None => "",
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::MdStream;

    struct MockMermaidAscii {
        config: u64,
        policy: TriggerPolicy,
        calls: Cell<usize>,
    }

    impl MockMermaidAscii {
        fn new(config: u64) -> Self {
            Self {
                config,
                policy: TriggerPolicy::OnLineOrClose,
                calls: Cell::new(0),
            }
        }
    }

    impl NodeRenderer for MockMermaidAscii {
        type Output = String;
        type Error = String;

        fn config_version(&self) -> u64 {
            self.config
        }

        fn trigger_policy(&self) -> TriggerPolicy {
            self.policy
        }

        fn matches(&self, node: &Node) -> bool {
            node.is_mermaid()
        }

        fn render(&self, input: &NodeInput<'_>) -> RenderOutcome<Self::Output, Self::Error> {
            self.calls.set(self.calls.get() + 1);
            let lines = input.completed_lines().trim();
            if lines.contains("SYNTAX_ERR") {
                return if input.is_final_input() {
                    RenderOutcome::Failed("syntax error".to_owned())
                } else {
                    RenderOutcome::Pending
                };
            }
            if !lines.contains("-->") {
                return if input.is_final_input() {
                    RenderOutcome::Failed("missing edge".to_owned())
                } else {
                    RenderOutcome::Pending
                };
            }
            RenderOutcome::Ready(format!("cfg={}:{}", self.config, lines))
        }
    }

    #[test]
    fn on_line_or_close_skips_partial_tokens_and_preserves_last_good_on_pending() {
        let mut stream = MdStream::new();
        let mut cache = DerivedCache::new();
        let renderer = MockMermaidAscii::new(1);

        let u1 = stream.push("```mermaid\nflowchart LR\n").unwrap();
        cache.sync_update(stream.document(), &u1, &renderer);
        let id = stream
            .document()
            .nodes()
            .find(|n| n.is_mermaid())
            .unwrap()
            .id;
        assert_eq!(cache.get(id).unwrap().status, ArtifactStatus::Pending);
        assert_eq!(renderer.calls.get(), 1);

        // Partial line tokens without '\n' must NOT re-invoke the renderer under OnLineOrClose.
        for tok in ["  A", "[In]", " -->", " B"] {
            let u = stream.push(tok).unwrap();
            cache.sync_update(stream.document(), &u, &renderer);
        }
        assert_eq!(renderer.calls.get(), 1);

        // Completing the line renders a live provisional diagram!
        let u2 = stream.push("\n").unwrap();
        cache.sync_update(stream.document(), &u2, &renderer);
        assert_eq!(renderer.calls.get(), 2);
        let entry = cache.get(id).unwrap();
        assert_eq!(entry.status, ArtifactStatus::Ready { finalized: false });
        assert_eq!(
            entry.value().map(String::as_str),
            Some("cfg=1:flowchart LR\n  A[In] --> B")
        );

        // Incomplete/broken syntax on next line returns Pending -> MUST retain last_good!
        let u3 = stream.push("  SYNTAX_ERR\n").unwrap();
        cache.sync_update(stream.document(), &u3, &renderer);
        let entry = cache.get(id).unwrap();
        assert_eq!(entry.status, ArtifactStatus::Ready { finalized: false });
        assert_eq!(
            entry.value().map(String::as_str),
            Some("cfg=1:flowchart LR\n  A[In] --> B")
        );

        // Closing the fence while SYNTAX_ERR remains flips to authoritative Failed.
        let u4 = stream.push("```\n").unwrap();
        cache.sync_update(stream.document(), &u4, &renderer);
        let entry = cache.get(id).unwrap();
        assert_eq!(entry.status, ArtifactStatus::Failed);
        assert_eq!(entry.error().map(String::as_str), Some("syntax error"));
    }

    #[test]
    fn nested_list_mermaid_finalizes_immediately_on_fence_close_before_finish() {
        let mut stream = MdStream::new();
        let mut cache = DerivedCache::new();
        let renderer = MockMermaidAscii::new(1);

        for chunk in [
            "- diagram:\n\n  ```mermaid\n",
            "  flowchart LR\n  A --> B\n",
            "  ```\n",
        ] {
            let u = stream.push(chunk).unwrap();
            cache.sync_update(stream.document(), &u, &renderer);
        }

        assert!(!stream.document().is_finished());
        let id = stream
            .document()
            .nodes()
            .find(|n| n.is_mermaid())
            .unwrap()
            .id;
        let entry = cache.get(id).unwrap();
        assert!(entry.is_finalized());
        assert_eq!(
            entry.value().map(String::as_str),
            Some("cfg=1:flowchart LR\nA --> B")
        );
    }

    #[test]
    fn async_plan_cancels_superseded_jobs_accepts_progressive_previews_and_rejects_out_of_order() {
        let mut stream = MdStream::new();
        let mut cache: DerivedCache<String, String> = DerivedCache::new();
        let renderer = MockMermaidAscii::new(1);

        let u1 = stream.push("```mermaid\nflowchart LR\nA --> B\n").unwrap();
        let plan1 = cache.plan_update(stream.document(), &u1, &renderer);
        assert_eq!(plan1.jobs.len(), 1);
        assert!(plan1.cancelled.is_empty());
        let job1 = plan1.jobs[0].clone();
        assert_eq!(job1.appended_from, None);

        // New line arrives before job1 finishes -> job1 is reported in `cancelled`!
        let u2 = stream.push("B --> C\n").unwrap();
        let plan2 = cache.plan_update(stream.document(), &u2, &renderer);
        assert_eq!(plan2.cancelled, vec![job1.key]);
        assert_eq!(plan2.jobs.len(), 1);
        let job2 = plan2.jobs[0].clone();
        assert_eq!(job2.appended_from, Some("flowchart LR\nA --> B\n".len()));

        // Progressive preview: if job1 finishes BEFORE job2, accept it as non-finalized preview.
        assert!(cache.commit(
            stream.document(),
            job1.key,
            RenderOutcome::Ready("preview-1".into()),
            1,
        ));
        assert_eq!(
            cache.get(job1.id).unwrap().status,
            ArtifactStatus::Ready { finalized: false }
        );
        assert_eq!(
            cache.get(job1.id).unwrap().value().map(String::as_str),
            Some("preview-1")
        );

        // Commit job2, then close fence.
        assert!(cache.commit(
            stream.document(),
            job2.key,
            RenderOutcome::Ready("preview-2".into()),
            1,
        ));
        // Out-of-order late replay of job1 MUST be rejected!
        assert!(!cache.commit(
            stream.document(),
            job1.key,
            RenderOutcome::Ready("stale-1".into()),
            1,
        ));
        assert_eq!(
            cache.get(job1.id).unwrap().value().map(String::as_str),
            Some("preview-2")
        );

        // Config version bump (e.g. terminal resize) invalidates and replans all matching nodes.
        let resized = MockMermaidAscii::new(2);
        let u3 = stream.push("```\n").unwrap();
        let plan3 = cache.plan_update(stream.document(), &u3, &resized);
        assert_eq!(plan3.jobs.len(), 1);
        let job3 = plan3.jobs[0].clone();
        assert_eq!(job3.key.processor_config_version, 2);
        // Old config commit rejected.
        assert!(!cache.commit(
            stream.document(),
            job2.key,
            RenderOutcome::Ready("old-cfg".into()),
            2,
        ));
        assert!(cache.commit(
            stream.document(),
            job3.key,
            RenderOutcome::Ready("final-wide".into()),
            2,
        ));
        assert!(cache.get(job3.id).unwrap().is_finalized());

        // Reset cancels/evicts everything and rejects old session commits.
        let reset = stream.reset();
        let reset_plan = cache.plan_update(stream.document(), &reset, &resized);
        assert_eq!(reset_plan.removed, vec![job3.id]);
        assert!(cache.is_empty());
        assert!(!cache.commit(
            stream.document(),
            job3.key,
            RenderOutcome::Ready("ghost".into()),
            2,
        ));
    }

    #[test]
    fn on_close_policy_waits_for_close_or_document_finish() {
        let mut stream = MdStream::new();
        let mut cache = DerivedCache::new();
        let mut renderer = MockMermaidAscii::new(1);
        renderer.policy = TriggerPolicy::OnClose;

        let u1 = stream.push("```mermaid\nflowchart LR\nA --> B\n").unwrap();
        cache.sync_update(stream.document(), &u1, &renderer);
        assert_eq!(renderer.calls.get(), 0);

        // Even an unclosed fence triggers on finish().
        let u2 = stream.finish().unwrap();
        cache.sync_update(stream.document(), &u2, &renderer);
        assert_eq!(renderer.calls.get(), 1);
        let id = stream
            .document()
            .nodes()
            .find(|n| n.is_mermaid())
            .unwrap()
            .id;
        assert!(cache.get(id).unwrap().is_finalized());
    }
}
