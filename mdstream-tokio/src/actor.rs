use std::{
    fmt,
    future::pending,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use mdstream::{Document, MdStream, StreamError, StreamMetrics, Update};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, sleep_until},
};

use crate::{ChunkCoalescer, CoalescerOptions};

/// Channel capacity and batching policy for [`spawn_stream`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamActorOptions {
    /// Capacity of each bounded channel (commands, inspects, and updates). Defaults to 64.
    pub channel_capacity: usize,
    pub coalescer: CoalescerOptions,
}

impl Default for StreamActorOptions {
    fn default() -> Self {
        Self {
            channel_capacity: 64,
            coalescer: CoalescerOptions::default(),
        }
    }
}

/// An actor communication error or a typed rejection from the underlying stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActorError {
    /// The actor stopped before accepting or replying to a command.
    Closed,
    /// The command queue had no available slot for [`StreamHandle::try_push`].
    Full,
    /// The underlying stream rejected a batch or operation.
    Stream(StreamError),
}

impl fmt::Display for ActorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("stream actor is closed"),
            Self::Full => f.write_str("stream actor command queue is full"),
            Self::Stream(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ActorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Stream(error) => Some(error),
            Self::Closed | Self::Full => None,
        }
    }
}

type AckedStreamError = (StreamError, Option<Arc<AtomicBool>>);
type UpdateReply = oneshot::Sender<Result<Update, AckedStreamError>>;
type Inspect = Box<dyn FnOnce(&Document, StreamMetrics) + Send>;

enum Command {
    Push(String),
    Flush(UpdateReply),
    Finish(UpdateReply),
    Reset(UpdateReply),
}

/// Cloneable command sender for a single owned [`MdStream`].
#[derive(Debug, Clone)]
pub struct StreamHandle {
    commands: mpsc::Sender<Command>,
    inspects: mpsc::Sender<Inspect>,
}

impl StreamHandle {
    /// Queue a chunk, waiting for command capacity. See [`Self::flush`] for batch errors.
    pub async fn push(&self, chunk: impl Into<String>) -> Result<(), ActorError> {
        self.send(Command::Push(chunk.into())).await
    }

    /// Queue a chunk without waiting for command capacity.
    pub fn try_push(&self, chunk: impl Into<String>) -> Result<(), ActorError> {
        self.commands
            .try_send(Command::Push(chunk.into()))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => ActorError::Full,
                mpsc::error::TrySendError::Closed(_) => ActorError::Closed,
            })
    }

    /// Push the pending batch and force projection, returning the core flush update.
    ///
    /// An automatic flush discards its rejected batch and retains the first error until a
    /// caller receives it from `flush` or `finish` (or clears it with `reset`). Cancelling a
    /// `flush` or `finish` future before it observes the error preserves the error for a
    /// subsequent call.
    pub async fn flush(&self) -> Result<Update, ActorError> {
        self.request(Command::Flush).await
    }

    /// Push the pending batch and finalize, returning the core finish update.
    /// Batch errors are reported as in [`Self::flush`].
    pub async fn finish(&self) -> Result<Update, ActorError> {
        self.request(Command::Finish).await
    }

    /// Discard pending chunks and any unreported batch error, then reset the document.
    pub async fn reset(&self) -> Result<Update, ActorError> {
        self.request(Command::Reset).await
    }

    /// Run a synchronous closure against the live document and metrics on the actor task.
    ///
    /// Inspect requests run on a dedicated channel serviced even while the actor is waiting
    /// for update channel capacity, so a single consumer can safely `recv() -> inspect() -> render()`
    /// without deadlocking.
    pub async fn inspect<F, R>(&self, f: F) -> Result<R, ActorError>
    where
        F: FnOnce(&Document, StreamMetrics) -> R + Send + 'static,
        R: Send + 'static,
    {
        let (reply, result) = oneshot::channel();
        self.inspects
            .send(Box::new(move |doc, metrics| {
                let _ = reply.send(f(doc, metrics));
            }))
            .await
            .map_err(|_| ActorError::Closed)?;
        result.await.map_err(|_| ActorError::Closed)
    }

    async fn send(&self, command: Command) -> Result<(), ActorError> {
        self.commands
            .send(command)
            .await
            .map_err(|_| ActorError::Closed)
    }

    async fn request(
        &self,
        command: impl FnOnce(UpdateReply) -> Command,
    ) -> Result<Update, ActorError> {
        let (reply, result) = oneshot::channel();
        self.send(command(reply)).await?;
        match result.await.map_err(|_| ActorError::Closed)? {
            Ok(update) => Ok(update),
            Err((error, ack)) => {
                if let Some(ack) = ack {
                    ack.store(true, Ordering::Release);
                }
                Err(ActorError::Stream(error))
            }
        }
    }
}

/// Spawn an actor with a bounded command queue and a lossless, ordered update receiver.
///
/// Each successful core operation sends its update, including the push of a batch preceding
/// `flush` or `finish`. A full update queue pauses further command ingestion while continuing to
/// service [`StreamHandle::inspect`], so callers can safely drain updates and inspect nodes on
/// the same task. Dropping the update receiver lets the actor continue without publishing
/// updates. Dropping all handles drains queued commands, attempts the final batch, and returns
/// the stream as-is. Call `finish` explicitly to finalize and collect batch errors.
///
/// # Runtime Requirements
///
/// Custom Tokio runtimes built with `tokio::runtime::Builder` must enable the time driver
/// (`.enable_time()`) because the background actor schedules batch flush deadlines with
/// `tokio::time::sleep_until`.
///
/// # Panics
///
/// Panics outside a Tokio runtime or when channel capacity is zero or exceeds Tokio's limit.
///
/// ```
/// use mdstream_tokio::{mdstream::MdStream, spawn_stream};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let (handle, mut updates, task) = spawn_stream(MdStream::new(), Default::default());
/// let renderer = tokio::spawn(async move {
///     while let Some(update) = updates.recv().await {
///         // Refresh the affected nodes in the UI.
///         if update.is_finished {
///             break;
///         }
///     }
/// });
/// handle.push("# Hello").await?;
/// handle.finish().await?;
/// drop(handle);
/// let stream = task.await?;
/// renderer.await?;
/// assert!(stream.document().is_finished());
/// # Ok(())
/// # }
/// ```
pub fn spawn_stream(
    stream: MdStream,
    options: StreamActorOptions,
) -> (StreamHandle, mpsc::Receiver<Update>, JoinHandle<MdStream>) {
    let (commands, command_rx) = mpsc::channel(options.channel_capacity);
    let (inspects, inspect_rx) = mpsc::channel(options.channel_capacity);
    let (updates, update_rx) = mpsc::channel(options.channel_capacity);
    let actor = StreamActor {
        stream,
        coalescer: ChunkCoalescer::new(options.coalescer),
        updates,
        pending_error: None,
    };
    (
        StreamHandle { commands, inspects },
        update_rx,
        tokio::spawn(actor.run(command_rx, inspect_rx)),
    )
}

struct PendingBatchError {
    error: StreamError,
    acknowledged: Arc<AtomicBool>,
}

struct StreamActor {
    stream: MdStream,
    coalescer: ChunkCoalescer,
    updates: mpsc::Sender<Update>,
    pending_error: Option<PendingBatchError>,
}

impl StreamActor {
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        mut inspects: mpsc::Receiver<Inspect>,
    ) -> MdStream {
        loop {
            let command = tokio::select! {
                biased;
                () = wait_for_deadline(self.coalescer.deadline()) => {
                    self.flush_automatically(&mut inspects).await;
                    continue;
                }
                command = commands.recv() => command,
                Some(inspect) = recv_inspect(&mut inspects) => {
                    inspect(self.stream.document(), self.stream.metrics());
                    continue;
                }
            };
            match command {
                Some(Command::Push(chunk)) => {
                    self.handle_push(&chunk, &mut inspects).await;
                }
                Some(Command::Flush(reply)) => {
                    self.complete(MdStream::flush, reply, &mut inspects).await;
                }
                Some(Command::Finish(reply)) => {
                    self.complete(MdStream::finish, reply, &mut inspects).await;
                }
                Some(Command::Reset(reply)) => {
                    self.coalescer.discard_pending();
                    self.pending_error = None;
                    let update = self.stream.reset();
                    self.send_update(update.clone(), &mut inspects).await;
                    let _ = reply.send(Ok(update));
                }
                None => break,
            }
        }

        let _ = self.flush_batch(&mut inspects).await;
        self.stream
    }

    async fn handle_push(&mut self, chunk: &str, inspects: &mut mpsc::Receiver<Inspect>) {
        // Avoid copying a single oversized chunk into the reusable coalescer buffer when empty.
        if self.coalescer.is_empty() && chunk.len() >= self.coalescer.options().max_bytes {
            match self.stream.push(chunk) {
                Ok(update) => self.send_update(update, inspects).await,
                Err(error) => self.record_batch_error(error),
            }
            return;
        }
        if self.coalescer.push_chunk(chunk) {
            self.flush_automatically(inspects).await;
        }
    }

    async fn send_update(&self, update: Update, inspects: &mut mpsc::Receiver<Inspect>) {
        let mut pending_update = Some(update);
        while let Some(update) = pending_update.take() {
            tokio::select! {
                biased;
                permit = self.updates.reserve() => {
                    if let Ok(permit) = permit {
                        permit.send(update);
                    }
                }
                Some(inspect) = recv_inspect(inspects) => {
                    inspect(self.stream.document(), self.stream.metrics());
                    pending_update = Some(update);
                }
            }
        }
    }

    fn clear_acknowledged_error(&mut self) {
        if self
            .pending_error
            .as_ref()
            .is_some_and(|pending| pending.acknowledged.load(Ordering::Acquire))
        {
            self.pending_error = None;
        }
    }

    fn record_batch_error(&mut self, error: StreamError) {
        self.clear_acknowledged_error();
        if self.pending_error.is_none() {
            self.pending_error = Some(PendingBatchError {
                error,
                acknowledged: Arc::new(AtomicBool::new(false)),
            });
        }
    }

    async fn flush_batch(
        &mut self,
        inspects: &mut mpsc::Receiver<Inspect>,
    ) -> Result<(), StreamError> {
        if let Some(update) = self.coalescer.flush_into(&mut self.stream)? {
            self.send_update(update, inspects).await;
        }
        Ok(())
    }

    async fn flush_automatically(&mut self, inspects: &mut mpsc::Receiver<Inspect>) {
        if let Err(error) = self.flush_batch(inspects).await {
            self.record_batch_error(error);
        }
    }

    async fn complete(
        &mut self,
        apply: fn(&mut MdStream) -> Result<Update, StreamError>,
        reply: UpdateReply,
        inspects: &mut mpsc::Receiver<Inspect>,
    ) {
        self.clear_acknowledged_error();
        if let Some(pending) = &self.pending_error {
            let _ = reply.send(Err((
                pending.error.clone(),
                Some(Arc::clone(&pending.acknowledged)),
            )));
            return;
        }
        if let Err(error) = self.flush_batch(inspects).await {
            self.record_batch_error(error);
            if let Some(pending) = &self.pending_error {
                let _ = reply.send(Err((
                    pending.error.clone(),
                    Some(Arc::clone(&pending.acknowledged)),
                )));
            }
            return;
        }
        match apply(&mut self.stream) {
            Ok(update) => {
                self.send_update(update.clone(), inspects).await;
                let _ = reply.send(Ok(update));
            }
            Err(error) => {
                let _ = reply.send(Err((error, None)));
            }
        }
    }
}

async fn recv_inspect(inspects: &mut mpsc::Receiver<Inspect>) -> Option<Inspect> {
    match inspects.recv().await {
        Some(inspect) => Some(inspect),
        None => pending().await,
    }
}

async fn wait_for_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}
