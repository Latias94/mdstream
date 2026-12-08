use std::{error::Error, time::Duration};

use mdstream::{MdStream, TailRepairOptions};
use mdstream_tokio::{CoalescerOptions, StreamActorOptions, StreamHandle, spawn_stream};

const INTRO: &[&str] = &[
    "# ",
    "Build ",
    "summary\n\n",
    "The ",
    "agent ",
    "checked ",
    "**nested ",
    "fences**.\n\n",
    "- Reproduction:\n\n",
    "  ```",
    "cpp\n",
    "  ",
    "x",
    "\n",
    "  ```\n",
];

const DIAGRAM: &[&str] = &[
    "\n```",
    "mermaid\n",
    "graph ",
    "TD\n",
    "    Parse ",
    "--> Render\n",
    "```\n",
];

const RENDERER_CONFIG: u64 = 1;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let smoke = std::env::args().any(|arg| arg == "--smoke");
    let stream = MdStream::builder()
        .tail_repair(TailRepairOptions::default())
        .build()?;
    let mut options = StreamActorOptions::default();
    if smoke {
        options.coalescer = CoalescerOptions {
            max_delay: Duration::from_secs(1),
            ..CoalescerOptions::default()
        };
    }

    let (handle, mut updates, task) = spawn_stream(stream, options);
    let renderer = tokio::spawn(async move {
        let mut update_count = 0;
        while let Some(update) = updates.recv().await {
            update_count += 1;
            if !smoke && !update.changed_nodes.is_empty() {
                println!("Updated {} Markdown nodes", update.changed_nodes.len());
            }
            if !smoke && !update.newly_stabilized_roots.is_empty() {
                println!("Ready for scrollback: {:?}", update.newly_stabilized_roots);
            }
        }
        update_count
    });

    feed(&handle, INTRO, smoke).await?;
    let live_code = handle
        .inspect(|doc, _| {
            assert!(!doc.is_finished());
            let code = doc
                .nodes()
                .find(|node| node.code_language() == Some("cpp"))
                .unwrap();
            assert!(code.is_closed());
            doc.display_text(code.id()).unwrap().into_owned()
        })
        .await?;
    assert_eq!(live_code, "x\n");
    if !smoke {
        println!("Closed nested fence contains {live_code:?}");
    }

    feed(&handle, DIAGRAM, smoke).await?;
    let key = handle
        .inspect(|doc, _| {
            let diagram = doc.nodes().find(|node| node.is_mermaid()).unwrap();
            assert!(diagram.is_closed());
            doc.freshness_key(diagram.id(), RENDERER_CONFIG, 1).unwrap()
        })
        .await?;
    // A renderer checks its request key against the live document before applying the result.
    let current = handle
        .inspect(move |doc, _| key.is_current(doc, RENDERER_CONFIG))
        .await?;
    assert!(current);

    let update = handle.finish().await?;
    assert!(update.is_finished && update.pending_range.is_empty());
    drop(handle);
    let stream = task.await?;
    let update_count = renderer.await?;

    let doc = stream.document();
    assert!(doc.is_finished());
    assert_eq!(doc.source(), [INTRO, DIAGRAM].concat().concat());
    assert!(doc.nodes().any(|node| node.is_mermaid()));
    let stable_blocks = doc.stable_blocks().count();
    assert_eq!(stable_blocks, doc.roots().len());
    let raw_chunk_count = (INTRO.len() + DIAGRAM.len()) as u64;
    let push_calls = stream.metrics().push_calls;
    assert!(push_calls < raw_chunk_count);
    let status = if smoke { "SMOKE_OK" } else { "Finished" };
    println!(
        "{status} {raw_chunk_count} chunks, {push_calls} pushes, {update_count} updates, \
         live nested code {live_code:?}, Mermaid key current, {stable_blocks} stable blocks"
    );
    Ok(())
}

async fn feed(handle: &StreamHandle, chunks: &[&str], smoke: bool) -> Result<(), Box<dyn Error>> {
    for &chunk in chunks {
        handle.push(chunk).await?;
        if !smoke {
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    }
    Ok(())
}
