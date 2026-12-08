use std::{collections::BTreeMap, sync::Arc};

use mdstream::{
    DerivedCache, DispatchPlan, Document, FreshnessKey, NodeId, NodeRenderer, RenderJob,
    RenderOutcome, Update,
};
use tokio::task::{Id as TaskId, JoinSet};

/// Concurrency bounds for [`DerivedRunner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivedRunnerOptions {
    /// Maximum number of concurrent `spawn_blocking` render tasks across all nodes.
    /// Defaults to `2` (clamped to at least `1`).
    pub max_in_flight: usize,
}

impl Default for DerivedRunnerOptions {
    fn default() -> Self {
        Self { max_in_flight: 2 }
    }
}

type CompletedRender<R> = (
    FreshnessKey,
    RenderOutcome<<R as NodeRenderer>::Output, <R as NodeRenderer>::Error>,
);

/// Bounded-concurrency async driver that runs any [`NodeRenderer`] off-thread via
/// `tokio::task::spawn_blocking` while coalescing bursts per node to the latest job.
///
/// Integrate into an event loop alongside [`crate::spawn_stream`]:
///
/// ```no_run
/// use std::sync::Arc;
/// use mdstream::{MdStream, Node, NodeInput, NodeRenderer, RenderOutcome};
/// use mdstream_tokio::{DerivedRunner, DerivedRunnerOptions};
///
/// struct EchoMermaid;
/// impl NodeRenderer for EchoMermaid {
///     type Output = String;
///     type Error = String;
///     fn matches(&self, node: &Node) -> bool { node.is_mermaid() }
///     fn render(&self, input: &NodeInput<'_>) -> RenderOutcome<String, String> {
///         RenderOutcome::Ready(input.completed_lines().to_owned())
///     }
/// }
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let mut stream = MdStream::new();
/// let mut runner = DerivedRunner::new(Arc::new(EchoMermaid), DerivedRunnerOptions::default());
/// let update = stream.push("```mermaid\nflowchart LR\nA --> B\n```\n")?;
/// runner.apply_update(stream.document(), &update);
/// while let Some(id) = runner.next_completed(stream.document()).await {
///     let _entry = runner.cache().get(id);
/// }
/// # Ok(())
/// # }
/// ```
pub struct DerivedRunner<R>
where
    R: NodeRenderer + Send + Sync + 'static,
{
    renderer: Arc<R>,
    cache: DerivedCache<R::Output, R::Error>,
    max_in_flight: usize,
    running: BTreeMap<NodeId, (FreshnessKey, TaskId)>,
    queued: BTreeMap<NodeId, RenderJob>,
    tasks: JoinSet<CompletedRender<R>>,
}

impl<R> DerivedRunner<R>
where
    R: NodeRenderer + Send + Sync + 'static,
{
    pub fn new(renderer: Arc<R>, options: DerivedRunnerOptions) -> Self {
        Self {
            renderer,
            cache: DerivedCache::new(),
            max_in_flight: options.max_in_flight.max(1),
            running: BTreeMap::new(),
            queued: BTreeMap::new(),
            tasks: JoinSet::new(),
        }
    }

    pub fn cache(&self) -> &DerivedCache<R::Output, R::Error> {
        &self.cache
    }

    pub fn renderer(&self) -> &Arc<R> {
        &self.renderer
    }

    pub fn in_flight_count(&self) -> usize {
        self.running.len()
    }

    pub fn queued_count(&self) -> usize {
        self.queued.len()
    }

    pub fn is_idle(&self) -> bool {
        self.running.is_empty() && self.queued.is_empty() && self.tasks.is_empty()
    }

    /// Replace the renderer (e.g. after terminal resize or theme switch bumps
    /// [`NodeRenderer::config_version`]) and re-plan all matching nodes in `doc`.
    ///
    /// Returns keys of any superseded in-flight jobs so callers can signal external cancellation
    /// tokens (such as `merman::OperationControl`).
    pub fn set_renderer(&mut self, renderer: Arc<R>, doc: &Document) -> Vec<FreshnessKey> {
        self.renderer = renderer;
        self.apply_all(doc)
    }

    /// Plan and enqueue off-thread jobs for one [`Update`].
    ///
    /// Returns superseded in-flight keys for optional cooperative cancellation.
    pub fn apply_update(&mut self, doc: &Document, update: &Update) -> Vec<FreshnessKey> {
        let plan = self.cache.plan_update(doc, update, self.renderer.as_ref());
        self.ingest_plan(plan, update.full_reset)
    }

    /// Plan and enqueue off-thread jobs across all matching nodes currently in `doc`.
    pub fn apply_all(&mut self, doc: &Document) -> Vec<FreshnessKey> {
        let plan = self.cache.plan_all(doc, self.renderer.as_ref());
        self.ingest_plan(plan, false)
    }

    /// Await the next completed background render that mutates [`Self::cache`], returning its
    /// [`NodeId`], or `None` once all running and queued work has drained.
    ///
    /// This method is cancel-safe and suitable for use inside `tokio::select!` with
    /// `if !runner.is_idle()`.
    pub async fn next_completed(&mut self, doc: &Document) -> Option<NodeId> {
        loop {
            self.pump();
            let joined = self.tasks.join_next().await?;
            match joined {
                Ok((key, outcome)) => {
                    if self
                        .running
                        .get(&key.node_id)
                        .is_some_and(|(running_key, _)| *running_key == key)
                    {
                        self.running.remove(&key.node_id);
                    }
                    self.pump();
                    if self
                        .cache
                        .commit(doc, key, outcome, self.renderer.config_version())
                    {
                        return Some(key.node_id);
                    }
                }
                Err(err) => {
                    let failed_id = err.id();
                    self.running.retain(|_, (_, task_id)| *task_id != failed_id);
                    self.pump();
                }
            }
        }
    }

    fn ingest_plan(&mut self, plan: DispatchPlan, full_reset: bool) -> Vec<FreshnessKey> {
        if full_reset {
            self.tasks.abort_all();
            self.running.clear();
            self.queued.clear();
        }
        for id in &plan.removed {
            self.queued.remove(id);
            self.running.remove(id);
        }
        for job in plan.jobs {
            // Latest-wins coalescing per node: if a node already has an older queued job,
            // replacing it skips obsolete intermediate renders completely.
            self.queued.insert(job.id, job);
        }
        self.pump();
        plan.cancelled
    }

    fn pump(&mut self) {
        while self.running.len() < self.max_in_flight {
            let next_id = self
                .queued
                .keys()
                .copied()
                .find(|id| !self.running.contains_key(id));
            let Some(id) = next_id else {
                break;
            };
            let job = self.queued.remove(&id).expect("queued job");
            let key = job.key;
            let renderer = Arc::clone(&self.renderer);
            let handle = self.tasks.spawn_blocking(move || {
                let outcome = renderer.render(&job.as_input());
                (key, outcome)
            });
            self.running.insert(id, (key, handle.id()));
        }
    }
}
