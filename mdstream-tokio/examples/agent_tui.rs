use std::{error::Error, sync::Arc, time::Duration};

use mdstream::{MdStream, Node, NodeInput, NodeRenderer, RenderOutcome, TailRepairOptions};
use mdstream_tokio::{
    CoalescerOptions, DerivedRunner, DerivedRunnerOptions, StreamActorOptions, StreamHandle,
    spawn_stream,
};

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

struct AsciiMermaidRenderer;

impl NodeRenderer for AsciiMermaidRenderer {
    type Output = String;
    type Error = String;

    fn matches(&self, node: &Node) -> bool {
        node.is_mermaid()
    }

    fn render(&self, input: &NodeInput<'_>) -> RenderOutcome<Self::Output, Self::Error> {
        let edges: Vec<String> = input
            .completed_lines()
            .lines()
            .filter_map(|line| {
                let (lhs, rhs) = line.split_once("-->")?;
                Some(format!("[{}] -> [{}]", lhs.trim(), rhs.trim()))
            })
            .collect();
        if edges.is_empty() {
            return if input.is_final_input() {
                RenderOutcome::Failed("no diagram edges found".to_owned())
            } else {
                RenderOutcome::Pending
            };
        }
        RenderOutcome::Ready(edges.join(" | "))
    }
}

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
    let ui_handle = handle.clone();
    let renderer = tokio::spawn(async move {
        let mut derived = DerivedRunner::new(
            Arc::new(AsciiMermaidRenderer),
            DerivedRunnerOptions { max_in_flight: 1 },
        );
        let mut update_count = 0usize;
        let mut rendered_diagram = None::<String>;

        while let Some(update) = updates.recv().await {
            update_count += 1;
            let doc = ui_handle
                .inspect(|doc, _| doc.clone())
                .await
                .expect("actor alive while updates open");
            if !smoke && !update.newly_stabilized_roots.is_empty() {
                println!("Ready for scrollback: {:?}", update.newly_stabilized_roots);
            }
            derived.apply_update(&doc, &update);
            while let Some(node_id) = derived.next_completed(&doc).await {
                if let Some(entry) = derived.cache().get(node_id)
                    && let Some(diagram) = entry.value()
                {
                    rendered_diagram = Some(diagram.clone());
                    if !smoke {
                        println!("Mermaid ASCII ({node_id}): {diagram}");
                    }
                }
            }
            if update.is_finished {
                break;
            }
        }
        (update_count, rendered_diagram)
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
    let update = handle.finish().await?;
    assert!(update.is_finished && update.pending_range.is_empty());
    drop(handle);

    let stream = task.await?;
    let (update_count, rendered_diagram) = renderer.await?;

    let doc = stream.document();
    assert!(doc.is_finished());
    assert_eq!(doc.source(), [INTRO, DIAGRAM].concat().concat());
    assert_eq!(rendered_diagram.as_deref(), Some("[Parse] -> [Render]"));
    let stable_blocks = doc.stable_blocks().count();
    assert_eq!(stable_blocks, doc.roots().len());
    let raw_chunk_count = (INTRO.len() + DIAGRAM.len()) as u64;
    let push_calls = stream.metrics().push_calls;
    assert!(push_calls < raw_chunk_count);

    let status = if smoke { "SMOKE_OK" } else { "Finished" };
    println!(
        "{status} {raw_chunk_count} chunks, {push_calls} pushes, {update_count} updates, \
         live nested code {live_code:?}, Mermaid ASCII {:?}, {stable_blocks} stable blocks",
        rendered_diagram.as_deref().unwrap_or("")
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
