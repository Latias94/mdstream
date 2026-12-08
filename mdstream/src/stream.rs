use std::borrow::Cow;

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

    /// Append a UTF-8 chunk to the stream.
    ///
    /// When newline normalization exceeds the source limit, the error reports the canonical
    /// byte count at the first character beyond the limit.
    pub fn push(&mut self, chunk: &str) -> Result<Update, StreamError> {
        if self.doc.finished {
            return Err(StreamError::Finished);
        }
        let (normalized, pending_cr) = self.normalize_chunk(chunk)?;
        if normalized.is_empty() {
            self.pending_cr = pending_cr;
            self.compiler.metrics.push_calls += 1;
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
            Ok(update) => {
                self.pending_cr = pending_cr;
                self.compiler.metrics.push_calls += 1;
                Ok(update)
            }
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
        let update = self.compiler.compile_flush(&mut self.doc)?;
        self.compiler.metrics.flush_calls += 1;
        Ok(update)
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
        let prev_len = self.doc.source.len();
        if self.pending_cr {
            let projected = prev_len.saturating_add(1);
            if projected > self.compiler.limits.max_source_bytes {
                return Err(StreamError::LimitExceeded {
                    kind: LimitKind::SourceBytes,
                    limit: self.compiler.limits.max_source_bytes,
                    actual: projected,
                });
            }
            self.doc.source.push('\n');
        }
        match self.compiler.compile_finish(&mut self.doc) {
            Ok(update) => {
                self.pending_cr = false;
                Ok(update)
            }
            Err(err) => {
                self.doc.source.truncate(prev_len);
                Err(err)
            }
        }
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

    fn normalize_chunk<'a>(&self, chunk: &'a str) -> Result<(Cow<'a, str>, bool), StreamError> {
        if chunk.is_empty() {
            return Ok((Cow::Borrowed(chunk), self.pending_cr));
        }

        let source_len = self.doc.source.len();
        let limit = self.compiler.limits.max_source_bytes;
        let remaining_budget = limit.saturating_sub(source_len);
        let exceeded = |added| StreamError::LimitExceeded {
            kind: LimitKind::SourceBytes,
            limit,
            actual: source_len.saturating_add(added),
        };
        if !self.pending_cr && !chunk.as_bytes().contains(&b'\r') {
            if chunk.len() > remaining_budget {
                return Err(exceeded(chunk.len()));
            }
            return Ok((Cow::Borrowed(chunk), false));
        }

        let pending_cr = chunk.ends_with('\r');
        let chunk = chunk.strip_suffix('\r').unwrap_or(chunk);
        let chunk = if self.pending_cr {
            chunk.strip_prefix('\n').unwrap_or(chunk)
        } else {
            chunk
        };
        let mut chars = chunk.chars().peekable();
        let normalized_chars =
            self.pending_cr
                .then_some('\n')
                .into_iter()
                .chain(std::iter::from_fn(move || {
                    let ch = chars.next()?;
                    if ch == '\r' {
                        chars.next_if_eq(&'\n');
                        Some('\n')
                    } else {
                        Some(ch)
                    }
                }));

        // Validate the canonical byte count before allocating a normalization buffer.
        let normalized_len = normalized_chars.clone().try_fold(0, |len, ch| {
            let len = len + ch.len_utf8();
            if len > remaining_budget {
                return Err(exceeded(len));
            }
            Ok(len)
        })?;
        let mut out = String::with_capacity(normalized_len);
        out.extend(normalized_chars);
        Ok((Cow::Owned(out), pending_cr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_borrows_chunks_without_cr() {
        let stream = MdStream::new();
        let chunk = "Markdown Café\n";
        let (normalized, pending_cr) = stream.normalize_chunk(chunk).unwrap();

        assert!(matches!(normalized, Cow::Borrowed(text) if text == chunk));
        assert!(!pending_cr);
    }

    #[test]
    fn source_limit_counts_normalized_bytes_across_chunks() {
        let mut stream = MdStream::builder()
            .limits(Limits {
                max_source_bytes: 7,
                ..Limits::default()
            })
            .build()
            .unwrap();
        stream.push("é\r\nx\ry\r").unwrap();
        assert_eq!(stream.document().source(), "é\nx\ny");
        stream.push("").unwrap();
        stream.finish().unwrap();
        assert_eq!(stream.document().source(), "é\nx\ny\n");
    }

    #[test]
    fn source_limit_stops_normalization_and_preserves_pending_cr() {
        let mut stream = MdStream::builder()
            .limits(Limits {
                max_source_bytes: 5,
                ..Limits::default()
            })
            .build()
            .unwrap();
        stream.push("ab\r").unwrap();
        let before = stream.document().clone();
        let metrics = stream.metrics();

        assert_eq!(
            stream.push("\né界\r\nsuffix"),
            Err(StreamError::LimitExceeded {
                kind: LimitKind::SourceBytes,
                limit: 5,
                actual: 8,
            })
        );
        assert_eq!(stream.document(), &before);
        assert_eq!(stream.metrics(), metrics);
        stream.push("\né").unwrap();
        assert_eq!(stream.document().source(), "ab\né");
    }
}
