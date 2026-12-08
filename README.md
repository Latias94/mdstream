# mdstream

`mdstream` is a local-first, container-aware streaming Markdown engine with stable node identity
and exact CommonMark 0.31.2 + GFM convergence.

A single `MdStream` owns one `Document` directly. Feed UTF-8 chunks through `push()`, use the
compact owned `Update` to refresh affected views or flush newly settled blocks to scrollback, and
read typed nodes from `document()`.

## Why `mdstream`

- **Chunk-invariant CommonMark + GFM.** Finalized output matches a one-shot `pulldown-cmark` parse
  across all 652 CommonMark 0.31.2 spec examples (14,166 single-cut schedules) and live prefix
  equivalence checks.
- **Container-aware live nested fences.** Tracks four-column tab stops and enclosing list,
  blockquote, and footnote indentation so an indented fenced code block flips to
  `is_closed() == true` as soon as its closing line completes — even while its outer list stays
  provisional ([issue #3](https://github.com/Latias94/mdstream/issues/3)).
- **First-class scrollback & live tail split.** Append `update.newly_stabilized_roots` once to
  terminal scrollback and redraw only `document.provisional_blocks()` as tokens arrive.
- **Opt-in non-destructive tail repair.** `TailRepairOptions` closes dangling inline syntax and
  exposes incomplete links as inert `pending: true` nodes with UTF-8-safe piecewise source maps —
  never mutating canonical `Document::source()` and never running on `finish()`.
- **Unified zero-dependency streaming extensions.** Implement `NodeRenderer` once and drive it
  synchronously (`DerivedCache`) or off-thread (`mdstream_tokio::DerivedRunner`) for Mermaid
  ASCII/SVG/DrawList, syntax highlighting, math, or custom blocks — with `completed_lines()`
  filtering, flicker-free `Pending` last-good fallback, `config_version()` invalidation, and
  `FreshnessKey` staleness/cancellation protection.
- **Minimal default dependency graph.** Core `mdstream` depends only on `pulldown-cmark` and
  `unicase` (`serde` is optional; no `serde_json` or `sha2`).

### Where it fits best

- **Great fit:** Rust AI CLIs/TUIs (scrollback + live tail), native desktop AI clients (GPUI, egui,
  iced, Dioxus, Tauri), streaming backends, and cross-platform Web/Rust apps needing identical
  Markdown semantics.
- **Not the right tool:** one-shot static site/blog builds (use `pulldown-cmark` directly) or web
  pages with a `< 30 KB` gzip JS budget where a tiny pure-JS parser is preferable to WASM.

## Rust Quickstart

```sh
cargo add mdstream@0.4
```

```rust
use mdstream::{MdStream, StreamError, TailRepairOptions};

fn main() -> Result<(), StreamError> {
    let mut stream = MdStream::builder()
        .tail_repair(TailRepairOptions::default())
        .build()?;

    for chunk in [
        "# Menu\n\nFish &am",
        "p; chips\n\n- code:\n\n  ```rust\n  let x = 1;\n  ```\n",
    ] {
        let update = stream.push(chunk)?;
        for &id in &update.newly_stabilized_roots {
            println!("[scrollback] {}", stream.document().collect_plain_text(id));
        }
    }

    // Before finish(), the nested Rust fence is already closed with container indent stripped.
    let doc = stream.document();
    let code = doc.nodes().find(|n| n.code_language() == Some("rust")).unwrap();
    assert!(code.is_closed());
    assert_eq!(doc.display_text(code.id).as_deref(), Some("let x = 1;\n"));

    stream.finish()?;
    Ok(())
}
```

Use `display_text()` on leaf nodes for decoded entities, escapes, and container-stripped code
bodies; walk `children` to render formatted inline nodes, or call `collect_plain_text()` for plain
labels. All source and body ranges are UTF-8 byte offsets into newline-normalized `Document::source()`.

## Streaming Extensions (`NodeRenderer` + `DerivedCache`)

Attach any synchronous block renderer (for example `merman` ASCII/SVG/DrawList, `syntect`,
`tree-sitter`, math renderers, or custom `<thinking>` / `:::chart` blocks) without adding
dependencies to `mdstream`:

```rust
use mdstream::{
    DerivedCache, MdStream, Node, NodeInput, NodeRenderer, RenderOutcome, TriggerPolicy,
};

struct MermaidAsciiAdapter {
    config_version: u64,
}

impl NodeRenderer for MermaidAsciiAdapter {
    type Output = String;
    type Error = String;

    fn config_version(&self) -> u64 { self.config_version }
    fn trigger_policy(&self) -> TriggerPolicy { TriggerPolicy::OnLineOrClose }
    fn matches(&self, node: &Node) -> bool { node.is_mermaid() }

    fn render(&self, input: &NodeInput<'_>) -> RenderOutcome<Self::Output, Self::Error> {
        let lines = input.completed_lines().trim();
        if lines.contains("-->") {
            RenderOutcome::Ready(format!("ASCII:\n{lines}"))
        } else if !input.is_final_input() {
            // Retain the previous valid diagram while the next line is still streaming.
            RenderOutcome::Pending
        } else {
            RenderOutcome::Failed("incomplete diagram".into())
        }
    }
}
```

Drive the same `NodeRenderer` synchronously with `DerivedCache::sync_update()`, off-thread with
`DerivedCache::plan_update()` + `commit()`, or with bounded `spawn_blocking` concurrency via
`mdstream_tokio::DerivedRunner`.

Runnable Rust examples:
- `cargo run -p mdstream --example minimal` ([minimal.rs](mdstream/examples/minimal.rs))
- `cargo run -p mdstream --example streaming_extension` ([streaming_extension.rs](mdstream/examples/streaming_extension.rs))

## Tokio (`mdstream-tokio`)

```sh
cargo add mdstream-tokio@0.4
cargo add tokio --features macros,rt
```

`spawn_stream()` coalesces bursts into a single reusable `String` buffer (calling `MdStream::push`
once per batch) inside a bounded actor, while `DerivedRunner` executes any `NodeRenderer` off-thread
with per-node latest-wins coalescing:

```rust
use mdstream_tokio::{mdstream::MdStream, spawn_stream};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (input, mut updates, task) = spawn_stream(MdStream::new(), Default::default());
    let renderer = tokio::spawn(async move {
        while let Some(update) = updates.recv().await {
            if !update.newly_stabilized_roots.is_empty() {
                println!("Scrollback roots: {:?}", update.newly_stabilized_roots);
            }
            if update.is_finished {
                break;
            }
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

Run the end-to-end Tokio actor + `DerivedRunner` example:
`cargo run -p mdstream-tokio --example agent_tui -- --smoke` ([agent_tui.rs](mdstream-tokio/examples/agent_tui.rs))

## TypeScript and WebAssembly (`@mdstream/core`)

```sh
npm install @mdstream/core
```

```ts
import { createStream } from "@mdstream/core";

const stream = await createStream({ tailRepair: true });
try {
  stream.push("# *Menu*\n\nFish &amp; chips\n");
  stream.finish();
  for (const id of stream.roots()) {
    console.log(stream.getPlainText(id));
  }
} finally {
  stream.dispose();
}
```

Each JS `MdStream` owns one Rust document directly in WebAssembly (no wire JSON replay). Node and
resource IDs cross the boundary as lossless decimal strings, `node.displayText` provides decoded
text and container-stripped code, and Vite non-root `base` paths (e.g. `--base=/subpath/`) are
supported out of the box. See [bindings/typescript/README.md](bindings/typescript/README.md) and
the live [Vite showcase](examples/web/).

## Workspace and Verification

| Package | Purpose |
| --- | --- |
| `mdstream` | Synchronous streaming engine, typed `Document`, tail repair, and `NodeRenderer` / `DerivedCache`. |
| `mdstream-tokio` | Single-buffer `ChunkCoalescer`, bounded `spawn_stream` actor, and `DerivedRunner`. |
| `mdstream-wasm` | Single-instance WebAssembly binding powering `@mdstream/core`. |
| `mdstream-conformance` | Private CommonMark 0.31.2 corpus (652 specs), live invariants, and complexity gates. |

Core `mdstream` and `mdstream-tokio` target **Rust 1.85+**. Verify locally with:

```sh
cargo nextest run --workspace --all-features
cargo test --workspace --all-features --doc
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --all-features
```

Further reading: [Architecture](docs/ARCHITECTURE.md) · [Tokio Guide](mdstream-tokio/README.md) ·
[Fuzzing](fuzz/README.md) · [Release Checklist](RELEASE_CHECKLIST.md)

## Migrating to v0.4.0

Replace v0.3 streaming loops with `MdStream::push()`, `flush()`, and `finish()`, read the owned
document via `document()`, and consume `Update` (`changed_nodes`, `newly_stabilized_roots`,
`text_appends`). Configure custom blocks, limits, and opt-in `TailRepairOptions` on
`MdStream::builder()`.

`v0.4.0` converges the repository onto Rust, Tokio, and single-instance WebAssembly (`@mdstream/core`).
The legacy wire protocol, reducer/processor crates, in-tree Merman adapter, C FFI, Dart, and
Flutter bindings were removed from `main` and remain preserved in git tags `v0.1.0` through `v0.3.0`.
Rust and Web releases are decoupled (`vX.Y.Z` for crates.io and `web-vX.Y.Z` for npm, both via
OIDC Trusted Publishing).

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
