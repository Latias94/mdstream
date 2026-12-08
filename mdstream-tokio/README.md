# mdstream-tokio

Thin asynchronous Tokio coalescing, actor, and derived-renderer driver for [`mdstream`](https://crates.io/crates/mdstream).

## What it provides

- **`ChunkCoalescer` & `CoalescerOptions`**: joins rapid LLM token fragments into a single reusable `String` buffer and calls `MdStream::push(&buf)` **once per flushed batch**, triggering on `max_bytes`, `max_chunks`, `flush_on_newline`, or `max_delay`.
- **`spawn_stream` & `StreamHandle`**: owns an `MdStream` inside a Tokio task with bounded command backpressure, lossless ordered `mpsc::Receiver<Update>` delivery, non-blocking `inspect()` even under update backpressure, and cancellation-safe batch error reporting.
- **`DerivedRunner` & `DerivedRunnerOptions`**: drives any `mdstream::NodeRenderer` off-thread via bounded `tokio::task::spawn_blocking` concurrency, coalescing bursts per node to the latest job and surfacing superseded `FreshnessKey`s for cooperative cancellation.

## Quickstart

```rust
use mdstream_tokio::{
    StreamActorOptions,
    mdstream::MdStream,
    spawn_stream,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (handle, mut updates, task) = spawn_stream(MdStream::new(), StreamActorOptions::default());

    let ui_handle = handle.clone();
    let renderer = tokio::spawn(async move {
        while let Some(update) = updates.recv().await {
            let roots = ui_handle
                .inspect(|doc, _| doc.roots().len())
                .await
                .unwrap_or(0);
            println!("roots={roots} changed={}", update.changed_nodes.len());
            if update.is_finished {
                break;
            }
        }
    });

    handle.push("# Hello ").await?;
    handle.push("world\n").await?;
    handle.finish().await?;
    drop(handle);

    let stream = task.await?;
    renderer.await?;
    assert!(stream.document().is_finished());
    Ok(())
}
```

## Runtime notes

- Custom runtimes built with `tokio::runtime::Builder` must enable `.enable_time()` so `ChunkCoalescer` deadlines can be awaited via `tokio::time::sleep_until`.
- Dropping all `StreamHandle`s drains queued commands, attempts the final buffered batch, and returns the owned `MdStream` from `JoinHandle<MdStream>` without implicitly finalizing it. Call `handle.finish().await?` explicitly to finalize the document and observe any pending batch errors.

## Example

```sh
cargo run -p mdstream-tokio --example agent_tui -- --smoke
```
