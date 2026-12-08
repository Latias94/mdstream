//! Thin Tokio coalescing and streaming helpers for [`mdstream::MdStream`].

mod actor;
mod coalescer;
mod derived;

pub use actor::{ActorError, StreamActorOptions, StreamHandle, spawn_stream};
pub use coalescer::{ChunkCoalescer, CoalescerOptions};
pub use derived::{DerivedRunner, DerivedRunnerOptions};
pub use mdstream;
