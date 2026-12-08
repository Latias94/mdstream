# mdstream

`mdstream` turns incoming Markdown chunks into a live, typed document for
terminal, native, and Web applications. A local `MdStream` owns one `Document`
directly. Feed it text, use each `Update` to refresh affected views, and read
nodes from the document.

- **Chunk-invariant Markdown.** Finalized CommonMark 0.31.2 and enabled GFM
  extensions converge exactly to a one-shot parse. The conformance suite
  checks all 652 CommonMark examples across 14,166 single-cut schedules and
  checks live prefix equivalence on adversarial cases once projection catches up.
- **Live nested fences.** The engine tracks four-column tab stops and the
  indentation of lists, blockquotes, and footnotes. An indented code fence
  closes as soon as its closing line completes, even while the list stays
  provisional. [Issue #3](https://github.com/Latias94/mdstream/issues/3)
- **Optional tail repair.** Live projections can complete incomplete markup
  for display while preserving canonical input. Piecewise source maps keep
  repaired ranges anchored to valid UTF-8 boundaries.
- **Unified streaming extensions.** Implement the zero-dependency `NodeRenderer`
  trait for Mermaid ASCII/SVG/DrawList, syntax highlighting, math, or custom
  blocks, and drive it synchronously or off-thread via `DerivedCache` (or
  `mdstream_tokio::DerivedRunner`) with `FreshnessKey` staleness protection and
  flicker-free `Pending` last-good fallback.
- **Small default dependency graph.** The direct Rust dependencies are
  `pulldown-cmark` and `unicase`. `serde` is optional. The default normal
  dependency tree excludes `serde_json` and `sha2`.

## Rust

```sh
cargo add mdstream@0.4
```

```rust
use mdstream::{MdStream, StreamError, TailRepairOptions};

fn main() -> Result<(), StreamError> {
    let mut stream = MdStream::builder()
        .tail_repair(TailRepairOptions::default())
        .build()?;

    stream.push("# Menu\n\nFish &am")?;
    let update = stream.push("p; chips\n")?;
    for &id in &update.changed_nodes {
        if let Some(text) = stream.document().display_text(id) {
            println!("{id}: {text}");
        }
    }

    stream.finish()?;
    Ok(())
}
```

Call `push()` with valid UTF-8 chunks and use `flush()` when a frame needs all
pending source projected. Use `finish()` at end of input and `reset()` to
start another document with the same configuration.

Read `display_text()` for decoded entities, escapes, and code with container
prefixes removed. Walk `children` to render formatted inline content, or use
`collect_plain_text()` for a plain text label. Source ranges use UTF-8 byte
offsets into the newline-normalized `Document::source()`.

Run the nested fence and freshness example with
`cargo run -p mdstream --example minimal`. [Example source](mdstream/examples/minimal.rs)

## Tokio

```sh
cargo add mdstream-tokio@0.4
cargo add tokio --features macros,rt
```

`spawn_stream()` coalesces incoming chunks in a Tokio task and publishes
owned updates over a bounded channel. Drain updates concurrently with actor
commands so backpressure can clear.

```rust
use mdstream_tokio::{mdstream::MdStream, spawn_stream};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (input, mut updates, task) = spawn_stream(MdStream::new(), Default::default());
    let renderer = tokio::spawn(async move {
        while let Some(update) = updates.recv().await {
            println!("Changed nodes: {:?}", update.changed_nodes);
        }
    });
    input.push("# Menu\n\n").await?;
    input.push("Fish &amp; chips").await?;
    input.finish().await?;
    drop(input);
    let stream = task.await?;
    renderer.await?;
    assert!(stream.document().is_finished());
    Ok(())
}
```

Run the headless example with
`cargo run -p mdstream-tokio --example agent_tui -- --smoke`.

## TypeScript and WebAssembly

```sh
npm install @mdstream/core
```

```ts
import { createStream } from "@mdstream/core";

const stream = await createStream();
try {
  stream.push("# Menu\n\n");
  stream.push("Fish &amp; chips");
  stream.finish();
  for (const id of stream.roots()) {
    console.log(stream.getPlainText(id));
  }
} finally {
  stream.dispose();
}
```

Each stream instance owns one Rust document in WASM. Node IDs cross the WASM
boundary as decimal strings, and ranges use UTF-8 byte offsets. Use the focused
getters to read the current projection and keep UI state in the host.
[Vite example](examples/web/)

## Live rendering

- **Closure.** Use `node.is_closed()` to start work as soon as a fence closes.
  `Stability` describes whether its structure is settled in the frontier.
  Late references can still refresh settled nodes.
- **Scrollback.** Append roots from `update.newly_stabilized_roots` (TypeScript
  `update.newlyStabilizedRoots`) once, and redraw `document.provisional_blocks()`
  as input arrives. Use `document.stable_blocks()` to read the settled blocks
  in document order. Late definition corrections still appear in `changed_roots`.
- **Derived work.** Call `document.freshness_key(id, config_version, request)`
  when scheduling work. On completion, check `key.is_current()` and compare
  `key.request_generation` with the most recent request for that node and
  processor. A reset invalidates the previous session's keys.
- **Custom blocks.** Register setup-time `CustomBlockSpec::tag("thinking")` or
  `CustomBlockSpec::directive("note")` values. Use `.opaque(true)` to retain
  the body for application-specific rendering.
- **Resource bounds.** Configure `Limits` to bound input and projection size.
  Limit errors preserve the previous state. The host controls rendering,
  scrolling, and how to handle errors or incomplete input.

## Workspace and verification

| Package | Purpose |
| --- | --- |
| `mdstream` | Synchronous streaming engine and typed document. |
| `mdstream-tokio` | Async coalescer and single-owner stream actor. |
| `mdstream-wasm` | Rust binding for `@mdstream/core`. |
| `mdstream-conformance` | Private CommonMark corpus and streaming test helpers. |

The core supports Rust 1.85. Run `cargo nextest run --workspace --all-features`
for the test suite and `cargo test --workspace --all-features --doc` for doc
examples. Core line scanning lives in `container.rs`, and `semantics/` separates
projection, indexing, lowering, and reconciliation.
[Architecture](docs/ARCHITECTURE.md) · [Fuzzing](fuzz/README.md) ·
[Release checklist](RELEASE_CHECKLIST.md)

## Migrating to v0.4.0

Port the v0.3 streaming loop to `MdStream::push()`, `flush()`, and `finish()`.
Read the typed `Document` via `document()` and use `Update` to identify changed
nodes. Configure custom blocks and tail repair on the builder.

The workspace now focuses on Rust, Tokio, and one WASM binding. The wire
protocol, reducer, processor crates, Merman adapter, C FFI, Dart, and Flutter
were removed from the main workspace. The published legacy APIs and sources
remain accessible in the repository tags from `v0.1.0` through `v0.3.0`.
Rust releases use `vX.Y.Z` tags and npm releases use `web-vX.Y.Z` tags.
[Releases](https://github.com/Latias94/mdstream/tags)

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
