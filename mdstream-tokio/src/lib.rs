//! Thin Tokio coalescing and streaming helpers for [`mdstream::MdStream`].

mod actor;
mod coalescer;

pub use actor::{ActorError, StreamActorOptions, StreamHandle, spawn_stream};
pub use coalescer::{ChunkCoalescer, CoalescerOptions};
pub use mdstream;
