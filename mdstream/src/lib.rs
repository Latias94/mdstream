//! `mdstream` is a local-first, container-aware streaming Markdown engine with stable node identity
//! and exact CommonMark/GFM convergence.

mod container;
mod custom;
mod derive;
mod doc;
mod error;
mod frontier;
mod limits;
mod repair;
mod semantics;
mod stream;

pub use crate::custom::{CustomBlockKind, CustomBlockSpec};
pub use crate::derive::{
    ArtifactEntry, ArtifactStatus, DerivedCache, DispatchPlan, NodeInput, NodeRenderer, RenderJob,
    RenderOutcome, TriggerPolicy,
};
pub use crate::doc::{
    BlockQuoteKind, CodeBlockSyntax, CodeFenceMarker, Document, FreshnessKey, LinkStyle, Node,
    NodeId, NodeKind, NodeVersion, Resource, ResourceId, ResourceKind, SemanticText, Stability,
    StreamMetrics, TableAlignment, TextAppend, Update,
};
pub use crate::error::{AppendBytesError, LimitKind, StreamError};
pub use crate::limits::Limits;
pub use crate::repair::{
    LinkRepairMode, RepairedTail, SourceMapSegment, TailRepairOptions, repair_markdown_tail,
};
pub use crate::stream::{MdStream, MdStreamBuilder};
