//! `mdstream` is a local-first, container-aware streaming Markdown engine with stable node
//! identity and exact CommonMark 0.31.2 + GFM convergence.
//!
//! A single [`MdStream`] owns one [`Document`] directly. Feed UTF-8 chunks through
//! [`MdStream::push`], use the returned owned [`Update`] to refresh only affected views or append
//! newly settled blocks to scrollback, and read typed nodes from [`MdStream::document`].
//!
//! # Core Concepts
//!
//! - **Chunk-invariant CommonMark + GFM**: finalized output converges identically to a one-shot
//!   `pulldown-cmark` parse regardless of how input was chunked.
//! - **Orthogonal [`Stability`] and [`Node::is_closed`]**: an indented fenced code block inside a
//!   still-open list flips to `is_closed() == true` as soon as its closing fence line completes,
//!   even while its enclosing list remains [`Stability::Provisional`].
//! - **Scrollback vs. live tail**: append [`Update::newly_stabilized_roots`] once to scrollback
//!   history and redraw [`Document::provisional_blocks`] as tokens arrive; read settled blocks in
//!   order with [`Document::stable_blocks`].
//! - **First-class semantic display text**: [`Document::display_text`] resolves decoded HTML
//!   entities, backslash escapes, and container-stripped code block bodies without mutating
//!   canonical [`Document::source`].
//! - **Opt-in tail repair**: enable [`TailRepairOptions`] on [`MdStreamBuilder::tail_repair`] to
//!   close incomplete inline formatting or render incomplete links safely as inert pending nodes
//!   during streaming. Canonical source is never modified and repair never runs on
//!   [`MdStream::finish`].
//! - **Unified streaming extensions**: implement [`NodeRenderer`] and drive it synchronously or
//!   off-thread with [`DerivedCache`] (or `mdstream_tokio::DerivedRunner`) for Mermaid ASCII/SVG,
//!   syntax highlighting, math, or custom blocks.
//!
//! # Quick Start
//!
//! ```
//! use mdstream::{MdStream, NodeKind, TailRepairOptions};
//!
//! # fn main() -> Result<(), mdstream::StreamError> {
//! let mut stream = MdStream::builder()
//!     .tail_repair(TailRepairOptions::default())
//!     .build()?;
//!
//! let mut scrollback = Vec::new();
//! for chunk in [
//!     "# Menu\n\nFish &am",
//!     "p; chips\n\n",
//!     "- sample:\n\n  ```rust\n  let x = 1;\n  ```\n",
//! ] {
//!     let update = stream.push(chunk)?;
//!     for &id in &update.newly_stabilized_roots {
//!         scrollback.push(stream.document().collect_plain_text(id));
//!     }
//! }
//!
//! // Before finish(), the nested Rust code block is already closed and container-stripped.
//! let doc = stream.document();
//! let code = doc
//!     .nodes()
//!     .find(|n| n.code_language() == Some("rust"))
//!     .expect("rust code block");
//! assert!(code.is_closed());
//! assert_eq!(doc.display_text(code.id).as_deref(), Some("let x = 1;\n"));
//!
//! let final_update = stream.finish()?;
//! for &id in &final_update.newly_stabilized_roots {
//!     scrollback.push(stream.document().collect_plain_text(id));
//! }
//! assert_eq!(scrollback[0], "Menu");
//! assert_eq!(scrollback[1], "Fish & chips");
//! assert_eq!(stream.document().stable_blocks().count(), 3);
//! assert!(matches!(
//!     stream.document().stable_blocks().next().unwrap().kind,
//!     NodeKind::Heading { level: 1 }
//! ));
//! # Ok(())
//! # }
//! ```
//!
//! # Streaming Block Extensions
//!
//! Implement [`NodeRenderer`] once to attach any synchronous renderer (such as Mermaid ASCII/SVG,
//! `syntect`/`tree-sitter`, or a math engine) with zero extra dependencies in `mdstream`:
//!
//! ```
//! use mdstream::{
//!     DerivedCache, MdStream, Node, NodeInput, NodeRenderer, RenderOutcome, TriggerPolicy,
//! };
//!
//! struct SimpleMermaid;
//!
//! impl NodeRenderer for SimpleMermaid {
//!     type Output = String;
//!     type Error = &'static str;
//!
//!     fn trigger_policy(&self) -> TriggerPolicy {
//!         TriggerPolicy::OnLineOrClose
//!     }
//!
//!     fn matches(&self, node: &Node) -> bool {
//!         node.is_mermaid()
//!     }
//!
//!     fn render(&self, input: &NodeInput<'_>) -> RenderOutcome<Self::Output, Self::Error> {
//!         let lines = input.completed_lines().trim();
//!         if lines.contains("-->") {
//!             RenderOutcome::Ready(format!("[diagram] {lines}"))
//!         } else if !input.is_final_input() {
//!             RenderOutcome::Pending
//!         } else {
//!             RenderOutcome::Failed("incomplete diagram")
//!         }
//!     }
//! }
//!
//! # fn main() -> Result<(), mdstream::StreamError> {
//! let mut stream = MdStream::new();
//! let mut cache = DerivedCache::new();
//! let renderer = SimpleMermaid;
//!
//! let u1 = stream.push("```mermaid\nflowchart LR\nA --> B\n")?;
//! cache.sync_update(stream.document(), &u1, &renderer);
//!
//! let id = stream.document().nodes().find(|n| n.is_mermaid()).unwrap().id;
//! assert_eq!(
//!     cache.get(id).and_then(|e| e.value()).map(String::as_str),
//!     Some("[diagram] flowchart LR\nA --> B")
//! );
//! assert!(!cache.get(id).unwrap().is_finalized());
//!
//! let u2 = stream.push("```\n")?;
//! cache.sync_update(stream.document(), &u2, &renderer);
//! assert!(cache.get(id).unwrap().is_finalized());
//! # Ok(())
//! # }
//! ```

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
