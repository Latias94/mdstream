//! Thin asynchronous Tokio helpers for [`mdstream::MdStream`].
//!
//! This crate layers three focused building blocks over synchronous [`mdstream`] without adding
//! wire protocols or UI dependencies:
//!
//! - [`ChunkCoalescer`] & [`CoalescerOptions`]: join rapid token fragments into a single reusable
//!   `String` buffer and call [`mdstream::MdStream::push`] once per flushed batch.
//! - [`spawn_stream`] & [`StreamHandle`]: run one owned [`mdstream::MdStream`] in a Tokio task
//!   with bounded command backpressure, lossless ordered [`mdstream::Update`] delivery,
//!   deadlock-free [`StreamHandle::inspect`], and cancellation-safe batch error reporting.
//! - [`DerivedRunner`] & [`DerivedRunnerOptions`]: execute any [`mdstream::NodeRenderer`]
//!   off-thread via bounded `tokio::task::spawn_blocking` concurrency while coalescing per-node
//!   bursts to the latest revision.
//!
//! # Runtime Notes
//!
//! Custom runtimes constructed via `tokio::runtime::Builder` must enable `.enable_time()` so
//! [`ChunkCoalescer`] flush deadlines can be scheduled.

mod actor;
mod coalescer;
mod derived;

pub use actor::{ActorError, StreamActorOptions, StreamHandle, spawn_stream};
pub use coalescer::{ChunkCoalescer, CoalescerOptions};
pub use derived::{DerivedRunner, DerivedRunnerOptions};
pub use mdstream;
