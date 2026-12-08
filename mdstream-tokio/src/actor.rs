use std::{fmt, future::pending};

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
    /// Capacity of each bounded channel (commands and updates). Defaults to 64.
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

type UpdateReply = oneshot::Sender<Result<Update, StreamError>>;
type Inspect = Box<dyn FnOnce(&Document, StreamMetrics) + Send>;

enum Command {
    Push(String),
    Flush(UpdateReply),
    Finish(UpdateReply),
    Reset(UpdateReply),
    Inspect(Inspect),
}

/// Cloneable command sender for a single owned [`MdStream`].
#[derive(Debug, Clone)]
pub struct StreamHandle {
    commands: mpsc::Sender<Command>,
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
    /// An automatic flush discards its rejected batch and retains the first error until the next
    /// `flush` or `finish` reports it. That call returns the error before applying its operation.
    /// A subsequent call can process newer input. A batch rejected during this call is discarded
    /// and its error is returned directly.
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
    /// The closure sees the currently applied state. Use [`Self::flush`] to force projection.
    pub async fn inspect<F, R>(&self, f: F) -> Result<R, ActorError>
    where
        F: FnOnce(&Document, StreamMetrics) -> R + Send + 'static,
        R: Send + 'static,
    {
        let (reply, result) = oneshot::channel();
        self.send(Command::Inspect(Box::new(move |doc, metrics| {
            let _ = reply.send(f(doc, metrics));
        })))
        .await?;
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
        result
            .await
            .map_err(|_| ActorError::Closed)?
            .map_err(ActorError::Stream)
    }
}

/// Spawn an actor with a bounded command queue and a lossless, ordered update receiver.
///
/// Each successful core operation sends its update, including the push of a batch preceding
/// `flush` or `finish`. A full update queue pauses the actor, so poll the receiver concurrently
/// with command replies and shutdown. Dropping the receiver lets the actor continue without
/// publishing updates. Dropping all handles drains queued commands, attempts the final batch,
/// and returns the stream as-is. Call `finish` explicitly to finalize and collect batch errors.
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
    let (updates, update_rx) = mpsc::channel(options.channel_capacity);
    let actor = StreamActor {
        stream,
        coalescer: ChunkCoalescer::new(options.coalescer),
        updates,
        pending_error: None,
    };
    (
        StreamHandle { commands },
        update_rx,
        tokio::spawn(actor.run(command_rx)),
    )
}

struct StreamActor {
    stream: MdStream,
    coalescer: ChunkCoalescer,
    updates: mpsc::Sender<Update>,
    pending_error: Option<StreamError>,
}

impl StreamActor {
    async fn run(mut self, mut commands: mpsc::Receiver<Command>) -> MdStream {
        loop {
            let command = tokio::select! {
                biased;
                () = wait_for_deadline(self.coalescer.deadline()) => {
                    self.flush_automatically().await;
                    continue;
                }
                command = commands.recv() => command,
            };
            match command {
                Some(Command::Push(chunk)) => {
                    if self.coalescer.push_chunk(&chunk) {
                        self.flush_automatically().await;
                    }
                }
                Some(Command::Flush(reply)) => self.complete(MdStream::flush, reply).await,
                Some(Command::Finish(reply)) => self.complete(MdStream::finish, reply).await,
                Some(Command::Reset(reply)) => {
                    self.coalescer.discard_pending();
                    self.pending_error = None;
                    let update = self.stream.reset();
                    let _ = self.updates.send(update.clone()).await;
                    let _ = reply.send(Ok(update));
                }
                Some(Command::Inspect(inspect)) => {
                    inspect(self.stream.document(), self.stream.metrics());
                }
                None => break,
            }
        }

        let _ = self.flush_batch().await;
        self.stream
    }

    async fn flush_batch(&mut self) -> Result<(), StreamError> {
        if let Some(update) = self.coalescer.flush_into(&mut self.stream)? {
            let _ = self.updates.send(update).await;
        }
        Ok(())
    }

    async fn flush_automatically(&mut self) {
        if let Err(error) = self.flush_batch().await {
            self.pending_error.get_or_insert(error);
        }
    }

    async fn complete(
        &mut self,
        apply: fn(&mut MdStream) -> Result<Update, StreamError>,
        reply: UpdateReply,
    ) {
        let result = async {
            if let Some(error) = self.pending_error.take() {
                return Err(error);
            }
            self.flush_batch().await?;
            let update = apply(&mut self.stream)?;
            let _ = self.updates.send(update.clone()).await;
            Ok(update)
        }
        .await;
        if let Err(Err(error)) = reply.send(result) {
            self.pending_error = Some(error);
        }
    }
}

async fn wait_for_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}
