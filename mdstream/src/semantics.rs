use crate::{
    Document, Limits, StreamError, StreamMetrics, Update, custom::CustomBlockSpec,
    frontier::FrontierState, repair::TailRepairOptions,
};

#[derive(Debug, Default)]
pub(crate) struct CompilerEngine {
    pub(crate) custom_blocks: Vec<CustomBlockSpec>,
    pub(crate) limits: Limits,
    pub(crate) tail_repair: Option<TailRepairOptions>,
    pub(crate) frontier: FrontierState,
    pub(crate) metrics: StreamMetrics,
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
            metrics: StreamMetrics::default(),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.frontier.reset(&self.limits);
        self.metrics = StreamMetrics::default();
    }

    pub(crate) fn compile_push(
        &mut self,
        _doc: &mut Document,
        _prev_len: usize,
        _suffix: &str,
    ) -> Result<Update, StreamError> {
        Ok(Update::default())
    }

    pub(crate) fn compile_flush(&mut self, _doc: &mut Document) -> Result<Update, StreamError> {
        Ok(Update::default())
    }

    pub(crate) fn compile_finish(&mut self, doc: &mut Document) -> Result<Update, StreamError> {
        doc.finished = true;
        doc.projection_cursor = doc.source.len();
        Ok(Update {
            is_finished: true,
            pending_range: doc.pending_range(),
            ..Update::default()
        })
    }
}
