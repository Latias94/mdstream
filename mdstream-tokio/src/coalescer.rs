use std::time::Duration;

use mdstream::{MdStream, StreamError, Update};
use tokio::time::Instant;

/// Flush thresholds for a batch of Markdown chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoalescerOptions {
    /// Time from the first chunk to the scheduled flush. Defaults to 16 ms.
    pub max_delay: Duration,
    /// Flush when the total UTF-8 byte count reaches this threshold. Defaults to 4096.
    pub max_bytes: usize,
    /// Flush when the chunk count reaches this threshold. Defaults to 32.
    pub max_chunks: usize,
    /// Flush immediately if the incoming chunk contains a newline. Defaults to `true`.
    pub flush_on_newline: bool,
}

impl Default for CoalescerOptions {
    fn default() -> Self {
        Self {
            max_delay: Duration::from_millis(16),
            max_bytes: 4096,
            max_chunks: 32,
            flush_on_newline: true,
        }
    }
}

/// Collects chunks in a reusable buffer for a single [`MdStream::push`] per nonempty batch.
#[derive(Debug, Default)]
pub struct ChunkCoalescer {
    options: CoalescerOptions,
    buf: String,
    chunk_count: usize,
    deadline: Option<Instant>,
}

impl ChunkCoalescer {
    pub fn new(options: CoalescerOptions) -> Self {
        Self {
            options,
            ..Self::default()
        }
    }

    /// Append a chunk and return whether a byte, chunk, or newline threshold was reached.
    /// Empty chunks count toward the chunk threshold.
    pub fn push_chunk(&mut self, chunk: &str) -> bool {
        if self.chunk_count == 0 {
            self.deadline = Instant::now().checked_add(self.options.max_delay);
        }
        self.buf.push_str(chunk);
        self.chunk_count += 1;
        self.buf.len() >= self.options.max_bytes
            || self.chunk_count >= self.options.max_chunks
            || (self.options.flush_on_newline && chunk.contains('\n'))
    }

    /// Push the full buffer once, returning `None` for a batch with no bytes.
    ///
    /// The batch is cleared on every attempt. On error, the core stream is unchanged and the
    /// rejected batch is discarded, so subsequent chunks can form a new batch.
    pub fn flush_into(&mut self, stream: &mut MdStream) -> Result<Option<Update>, StreamError> {
        let result = (!self.is_empty())
            .then(|| stream.push(&self.buf))
            .transpose();
        self.discard_pending();
        result
    }

    /// Discard the current batch, releasing oversized buffer capacity beyond reusable limits.
    pub fn discard_pending(&mut self) {
        let max_retained = self.options.max_bytes.saturating_mul(2).max(4096);
        if self.buf.capacity() > max_retained {
            self.buf = String::new();
        } else {
            self.buf.clear();
        }
        self.chunk_count = 0;
        self.deadline = None;
    }

    /// Configured coalescing thresholds.
    pub const fn options(&self) -> CoalescerOptions {
        self.options
    }

    /// Current allocated buffer capacity in bytes.
    pub fn buffer_capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// The time at which to flush the batch, if a deadline is active.
    /// A delay beyond the clock's representable range leaves the timer disabled.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn pending_bytes(&self) -> usize {
        self.buf.len()
    }

    pub fn pending_chunks(&self) -> usize {
        self.chunk_count
    }

    /// Whether the batch contains zero bytes.
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}
