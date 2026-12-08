use crate::{
    AppendBytesError, CustomBlockSpec, Document, LimitKind, Limits, StreamError, StreamMetrics,
    TailRepairOptions, Update, semantics::CompilerEngine,
};

/// Builder for configuring [`MdStream`].
#[derive(Debug, Clone, Default)]
pub struct MdStreamBuilder {
    limits: Limits,
    custom_blocks: Vec<CustomBlockSpec>,
    tail_repair: Option<TailRepairOptions>,
}

impl MdStreamBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn custom_block(mut self, spec: CustomBlockSpec) -> Self {
        self.custom_blocks.push(spec);
        self
    }

    /// Enable opt-in, non-destructive tail repair for provisional streaming display.
    ///
    /// Canonical `Document::source()` is never mutated and repair is disabled on `finish()`.
    pub fn tail_repair(mut self, options: TailRepairOptions) -> Self {
        self.tail_repair = Some(options);
        self
    }

    pub fn build(self) -> Result<MdStream, StreamError> {
        for spec in &self.custom_blocks {
            spec.validate()?;
        }
        Ok(MdStream::from_parts(
            self.custom_blocks,
            self.limits,
            self.tail_repair,
        ))
    }
}

/// Local-first, single-document streaming Markdown engine.
#[derive(Debug)]
pub struct MdStream {
    doc: Document,
    compiler: CompilerEngine,
    pending_cr: bool,
}

impl Default for MdStream {
    fn default() -> Self {
        Self::new()
    }
}

impl MdStream {
    pub fn new() -> Self {
        Self::from_parts(Vec::new(), Limits::default(), None)
    }

    pub fn builder() -> MdStreamBuilder {
        MdStreamBuilder::new()
    }

    fn from_parts(
        custom_blocks: Vec<CustomBlockSpec>,
        limits: Limits,
        tail_repair: Option<TailRepairOptions>,
    ) -> Self {
        Self {
            doc: Document::new(1),
            compiler: CompilerEngine::new(custom_blocks, limits, tail_repair),
            pending_cr: false,
        }
    }

    pub fn document(&self) -> &Document {
        &self.doc
    }

    pub fn metrics(&self) -> StreamMetrics {
        self.compiler.metrics
    }

    pub fn push(&mut self, chunk: &str) -> Result<Update, StreamError> {
        if self.doc.finished {
            return Err(StreamError::Finished);
        }
        self.compiler.metrics.push_calls += 1;
        let normalized = self.normalize_chunk(chunk);
        let projected = self.doc.source.len().saturating_add(normalized.len());
        if projected > self.compiler.limits.max_source_bytes {
            return Err(StreamError::LimitExceeded {
                kind: LimitKind::SourceBytes,
                limit: self.compiler.limits.max_source_bytes,
                actual: projected,
            });
        }
        if normalized.is_empty() {
            return Ok(Update {
                pending_range: self.doc.pending_range(),
                ..Update::default()
            });
        }
        let prev_len = self.doc.source.len();
        self.doc.source.push_str(&normalized);
        match self
            .compiler
            .compile_push(&mut self.doc, prev_len, &normalized)
        {
            Ok(update) => Ok(update),
            Err(err) => {
                self.doc.source.truncate(prev_len);
                Err(err)
            }
        }
    }

    pub fn push_bytes(&mut self, bytes: &[u8]) -> Result<Update, AppendBytesError> {
        if self.doc.finished {
            return Err(AppendBytesError::Stream(StreamError::Finished));
        }
        let text = std::str::from_utf8(bytes)?;
        self.push(text).map_err(AppendBytesError::Stream)
    }

    /// Force projection of any deferred frontier bytes (ideal once per UI frame on giant blocks).
    pub fn flush(&mut self) -> Result<Update, StreamError> {
        if self.doc.finished {
            return Ok(Update {
                pending_range: self.doc.pending_range(),
                is_finished: true,
                ..Update::default()
            });
        }
        self.compiler.metrics.flush_calls += 1;
        self.compiler.compile_flush(&mut self.doc)
    }

    /// Finalize the document, flushing trailing `\r`, running the authoritative final pass without
    /// tail repair, and stabilizing all remaining nodes. Idempotent if called repeatedly.
    pub fn finish(&mut self) -> Result<Update, StreamError> {
        if self.doc.finished {
            return Ok(Update {
                pending_range: self.doc.pending_range(),
                is_finished: true,
                ..Update::default()
            });
        }
        if self.pending_cr {
            let projected = self.doc.source.len().saturating_add(1);
            if projected > self.compiler.limits.max_source_bytes {
                return Err(StreamError::LimitExceeded {
                    kind: LimitKind::SourceBytes,
                    limit: self.compiler.limits.max_source_bytes,
                    actual: projected,
                });
            }
            self.pending_cr = false;
            self.doc.source.push('\n');
        }
        self.compiler.compile_finish(&mut self.doc)
    }

    /// Reset the stream to a clean empty document in a successor session generation.
    pub fn reset(&mut self) -> Update {
        let next_gen = self.doc.session_generation.wrapping_add(1);
        self.doc = Document::new(next_gen);
        self.compiler.reset();
        self.pending_cr = false;
        Update {
            roots_changed: true,
            resources_changed: true,
            full_reset: true,
            ..Update::default()
        }
    }

    fn normalize_chunk(&mut self, chunk: &str) -> String {
        if !self.pending_cr && !chunk.as_bytes().contains(&b'\r') {
            return chunk.to_string();
        }
        let mut out = String::with_capacity(chunk.len() + usize::from(self.pending_cr));
        let mut chars = chunk.chars().peekable();
        if self.pending_cr {
            self.pending_cr = false;
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        }
        while let Some(ch) = chars.next() {
            if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                    out.push('\n');
                } else if chars.peek().is_none() {
                    self.pending_cr = true;
                } else {
                    out.push('\n');
                }
            } else {
                out.push(ch);
            }
        }
        out
    }
}
