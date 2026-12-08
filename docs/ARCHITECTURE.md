# Architecture

## Workspace

| Crate | Role |
| --- | --- |
| `mdstream` | Synchronous engine, typed document, and update summaries. |
| `mdstream-tokio` | Bounded async chunk coalescing and an actor that owns one stream. |
| `mdstream-wasm` | WebAssembly binding used by `@mdstream/core`. Each stream owns one Rust document. |
| `mdstream-conformance` | Private test crate with the CommonMark 0.31.2 corpus, document invariants, and work budgets. |

`MdStream` owns a `Document` and the state needed to extend its projection. The
host reads the document by reference and receives an owned `Update` from each
successful mutation. Updates report changed and removed nodes, newly stabilized
roots, root and resource changes, source-backed text appends, and the remaining
pending range. A host can use these hints to invalidate views and read the
current document.

The document retains canonical UTF-8 source with CRLF and lone CR normalized
to LF. The engine holds a trailing CR until it sees the next chunk or reaches
`finish()`. `push_bytes()` validates each chunk independently, so byte-stream
consumers must buffer incomplete UTF-8 code points before pushing.

## Projection lifecycle

1. `push()` accepts canonical bytes and projects them immediately when a fast
   path or compile checkpoint applies. `projection_cursor()` marks the byte
   offset through which nodes reflect source, and `pending_source()` exposes
   the unprojected suffix.
2. `flush()` projects deferred bytes on demand. A live view can still contain
   provisional nodes even when its pending range is empty.
3. `finish()` runs the authoritative full parse with repair disabled, resolves
   remaining canonical input, and marks every remaining node stable. Repeated
   calls are idempotent. Further pushes require `reset()`.
4. `reset()` clears source, projection, and compiler state, advances the
   session generation, and keeps the builder configuration.

## Core modules

### `frontier`

The frontier separates a structurally settled prefix of top-level roots from
an extendable suffix. A root freezes once its successor provides enough syntax
context to parse it independently. The compiler can reproject a frozen root
when a definition it depends on changes.

### `container`

`container.rs` shares CommonMark container and fence scanning across
`frontier`, `custom`, and `repair`. It interprets indentation in columns with
four-column tab stops. Fence context tracks marker, length, and enclosing list,
blockquote, and footnote prefixes. Completing a valid nested closer updates the
fence while its parent container can still accept input. This covers the
indented list fence in [issue #3](https://github.com/Latias94/mdstream/issues/3).

### `custom`

Register standalone tags such as `<thinking>` or directives such as `:::note`
with `CustomBlockSpec` at build time. Custom matching respects Markdown
container boundaries, fences, and HTML block context. Custom nodes carry
attributes and body ranges. With `opaque(true)`, the body stays opaque to
Markdown parsing and global definition collection.

### `repair`

`TailRepairOptions` enables an optional display projection for incomplete
live syntax. Repair works on a temporary mutable-tail slice and preserves
literal fenced code. An incomplete link can expose a pending link with no
destination or render just its label, depending on `LinkRepairMode`.

`repair_markdown_tail()` returns `RepairedTail` with piecewise byte ranges.
Replacements map to the raw bytes they cover. Synthetic bytes map to a
zero-width insertion anchor. Mapping a repaired offset or range snaps the
result to UTF-8 boundaries in the raw slice. Document ranges and source remain
canonical through repair, and finalization runs with repair disabled.

### `derive`

`derive.rs` provides a zero-dependency extension contract (`NodeRenderer`,
`NodeInput`, `TriggerPolicy`, `RenderOutcome`, `RenderJob`, `DispatchPlan`, and
`DerivedCache`) for streaming derived renderers such as Mermaid ASCII/SVG,
syntax highlighting, math, or custom blocks. `TriggerPolicy::OnLineOrClose` and
`NodeInput::completed_lines()` avoid parsing half-streamed lines, while
`RenderOutcome::Pending` retains the last valid artifact without flicker until
closure or completion. `DerivedCache` supports both synchronous evaluation
(`sync_update`) and off-thread planning/commit (`plan_update` + `commit`),
emitting superseded `FreshnessKey`s for cooperative cancellation.

### `semantics/`

- `mod.rs` coordinates compilation, selects roots for late corrections, and
  commits patches after limit checks.
- `index.rs` maintains definitions, reverse dependencies, and shared
  resources. Late link, footnote, and citation definitions can refresh the
  roots that reference them.
- `lower.rs` turns `pulldown-cmark` events and custom matches into draft trees
  with canonical source and semantic body ranges.
- `reconcile.rs` matches drafts to existing IDs and stages node writes,
  input revisions, and root stability transitions.

## Closure and text

`Stability::Provisional` means a node is in the mutable frontier.
`Stability::Stable` means the root is structurally settled, with targeted
semantic changes still possible. `Node::is_closed()` answers the node-local
closure question. A closed fence can appear inside a provisional list, and a
fence that reaches EOF without a closing delimiter can be stable.

`Document::stable_blocks()` and `Document::provisional_blocks()` iterate
top-level blocks in document order without allocating. Each stream update's
`newly_stabilized_roots` reports roots created or promoted to stable in document
order, including the final promotions on `finish()`. Late semantic corrections
to settled roots still appear in `changed_roots` and `changed_nodes`. Merging
updates deduplicates and sorts stabilization IDs numerically, drops removed IDs,
and clears the list on reset.

`Node::source` covers the source span and `Node::body` selects its body. Both
are byte ranges into canonical source. `Document::raw_source()` returns the
original canonical spelling. On leaves, `display_text()` resolves
`SemanticText::Source` by borrowing the body slice or
`SemanticText::Normalized` by borrowing stored text. Normalized text covers
cases such as decoded `&amp;`, escapes, and container-stripped code lines.
Walk `children` to render formatting, or use `collect_plain_text()` for a
plain semantic string.

## Identity and derived work

Node IDs are scoped to a stream session. `NodeVersion` tracks changes to the
node's projection, `children_version` tracks its direct child topology, and
`input_revision` tracks derived input changes, including descendant and
referenced resource changes. Treat IDs and versions as opaque values. The
conformance suite compares final semantics independently of the identities
allocated along each chunk schedule.

Capture a `FreshnessKey` with the node ID, processor configuration version,
and host-issued request generation before dispatching work. At completion,
`is_current()` checks the session, node input revision, and configuration.
Compare `request_generation` with the latest request for that processor and
node as well. The token uses counters with no allocation or hashing. Keep
rendered artifacts and request tracking in the host.

## Limits and work bounds

`Limits` bounds canonical bytes, live nodes, nesting, retained definitions and
reverse edges, custom attributes, and metadata bytes. A rejected operation
leaves the document, pending CR, compiler state, and metrics unchanged. On a
rejected push the caller retains the rejected input and can retry with input
that fits. `immediate_compile_bytes` is a scheduling threshold for the
frontier.

Eligible text and open-fence appends update the leaf and its ancestor chain
without reparsing the existing body. Larger mutable tails use geometric size
checkpoints with additional compiles on structural boundaries. Settled roots
are reused during ordinary live compilation. Late definitions can trigger
selective reparse, and the reference expansion budget can require a full
compile. `finish()` always makes a full pass.

The [complexity tests](../mdstream-conformance/tests/complexity.rs) enforce
work counters for one-byte paragraph and fence appends, tables, many settled
headings, and late definitions. `StreamMetrics` exposes the same counters to
hosts. Explicit `flush()` calls and syntax that forces repeated compilation
can increase total parse work. A flush cadence tied to UI frames avoids
repeatedly projecting a large mutable tail for every token.
