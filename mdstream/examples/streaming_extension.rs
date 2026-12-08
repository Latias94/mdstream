//! Demonstrates the zero-dependency streaming extension contract (`NodeRenderer` + `DerivedCache`)
//! using a lightweight Mermaid ASCII adapter pattern (mirroring how `merman` ASCII/SVG, syntax
//! highlighters, or math renderers plug into `mdstream` without cross-crate coupling).

use mdstream::{
    ArtifactStatus, DerivedCache, MdStream, Node, NodeInput, NodeRenderer, RenderOutcome,
    StreamError, TriggerPolicy,
};

struct AsciiMermaidPreview {
    max_width: usize,
    config_version: u64,
}

impl AsciiMermaidPreview {
    fn new(max_width: usize) -> Self {
        Self {
            max_width,
            config_version: 1,
        }
    }

    fn resize(&mut self, max_width: usize) {
        self.max_width = max_width;
        self.config_version += 1;
    }
}

impl NodeRenderer for AsciiMermaidPreview {
    type Output = String;
    type Error = String;

    fn config_version(&self) -> u64 {
        self.config_version
    }

    fn trigger_policy(&self) -> TriggerPolicy {
        // Avoid re-parsing on every partial character; trigger only on completed lines or closure.
        TriggerPolicy::OnLineOrClose
    }

    fn matches(&self, node: &Node) -> bool {
        node.is_mermaid()
    }

    fn render(&self, input: &NodeInput<'_>) -> RenderOutcome<Self::Output, Self::Error> {
        let mut edges = Vec::new();
        for raw_line in input.completed_lines().lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with("flowchart") || line.starts_with("graph") {
                continue;
            }
            if let Some((lhs, rhs)) = line.split_once("-->") {
                let lhs = lhs.trim();
                let rhs = rhs.trim();
                if !lhs.is_empty() && !rhs.is_empty() {
                    edges.push(format!("[{lhs}] -> [{rhs}]"));
                    continue;
                }
            }
            // Mid-stream incomplete syntax returns Pending so DerivedCache keeps the last good diagram.
            return if input.is_final_input() {
                RenderOutcome::Failed(format!("unrecognized diagram line: `{line}`"))
            } else {
                RenderOutcome::Pending
            };
        }

        if edges.is_empty() {
            return if input.is_final_input() {
                RenderOutcome::Failed("diagram has no edges".to_owned())
            } else {
                RenderOutcome::Pending
            };
        }

        let joined = edges.join("  |  ");
        let rendered = if joined.len() > self.max_width {
            edges.join("\n")
        } else {
            joined
        };
        RenderOutcome::Ready(rendered)
    }
}

fn main() -> Result<(), StreamError> {
    let mut stream = MdStream::new();
    let mut cache = DerivedCache::new();
    let mut renderer = AsciiMermaidPreview::new(80);

    // 1. Stream an indented Mermaid block inside a list item (Issue #3 container-aware nesting).
    let chunks = [
        "- Pipeline:\n\n  ```mermaid\n  flowchart LR\n",
        "  Input --> Pa",
        "rse\n",
        "  Parse --> ", // partial line: ignored by OnLineOrClose, keeps previous diagram!
        "Render\n",
        "  ```\n",
    ];

    for chunk in chunks {
        let update = stream.push(chunk)?;
        let changed = cache.sync_update(stream.document(), &update, &renderer);
        for id in changed {
            if let Some(entry) = cache.get(id) {
                println!(
                    "[node {id}] status={:?} value={:?}",
                    entry.status,
                    entry.value()
                );
            }
        }
    }

    // Closed nested fence is already finalized BEFORE finish()!
    let doc = stream.document();
    assert!(!doc.is_finished());
    let diagram_id = doc.nodes().find(|n| n.is_mermaid()).unwrap().id;
    let entry = cache.get(diagram_id).unwrap();
    assert_eq!(entry.status, ArtifactStatus::Ready { finalized: true });
    assert_eq!(
        entry.value().map(String::as_str),
        Some("[Input] -> [Parse]  |  [Parse] -> [Render]")
    );

    // 2. Simulate narrowing the terminal viewport: bumping config_version() re-renders all diagrams.
    renderer.resize(24);
    let updated = cache.sync_all(stream.document(), &renderer);
    assert_eq!(updated, vec![diagram_id]);
    let narrowed = cache.get(diagram_id).unwrap();
    assert_eq!(
        narrowed.value().map(String::as_str),
        Some("[Input] -> [Parse]\n[Parse] -> [Render]")
    );
    println!(
        "[resized width=24]\n{}",
        narrowed.value().expect("narrowed ascii diagram")
    );

    stream.finish()?;
    Ok(())
}
