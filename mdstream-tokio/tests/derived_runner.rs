use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use mdstream::{ArtifactStatus, MdStream, Node, NodeInput, NodeRenderer, RenderOutcome};
use mdstream_tokio::{DerivedRunner, DerivedRunnerOptions};

struct CountingMermaidAscii {
    config: u64,
    delay: Duration,
    calls: Arc<AtomicUsize>,
}

impl NodeRenderer for CountingMermaidAscii {
    type Output = String;
    type Error = String;

    fn config_version(&self) -> u64 {
        self.config
    }

    fn matches(&self, node: &Node) -> bool {
        node.is_mermaid()
    }

    fn render(&self, input: &NodeInput<'_>) -> RenderOutcome<Self::Output, Self::Error> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        let lines = input.completed_lines().trim();
        if !lines.contains("-->") {
            return if input.is_final_input() {
                RenderOutcome::Failed("invalid mermaid".into())
            } else {
                RenderOutcome::Pending
            };
        }
        RenderOutcome::Ready(format!("ascii(cfg={}): {}", self.config, lines))
    }
}

#[tokio::test]
async fn derived_runner_coalesces_bursts_and_finalizes_closed_nested_diagram() {
    let calls = Arc::new(AtomicUsize::new(0));
    let renderer = Arc::new(CountingMermaidAscii {
        config: 1,
        delay: Duration::from_millis(15),
        calls: Arc::clone(&calls),
    });
    let mut runner = DerivedRunner::new(renderer, DerivedRunnerOptions { max_in_flight: 1 });
    let mut stream = MdStream::new();

    let u1 = stream
        .push("- architecture:\n\n  ```mermaid\n  flowchart LR\n  A --> B\n")
        .unwrap();
    runner.apply_update(stream.document(), &u1);
    assert_eq!(runner.in_flight_count(), 1);

    // Burst of 4 more lines while the first blocking render is still running:
    // queued jobs coalesce per-node to the single latest revision!
    for line in [
        "  B --> C\n",
        "  C --> D\n",
        "  D --> E\n",
        "  E --> F\n  ```\n",
    ] {
        let u = stream.push(line).unwrap();
        let _cancelled = runner.apply_update(stream.document(), &u);
    }
    assert_eq!(runner.in_flight_count(), 1);
    assert_eq!(runner.queued_count(), 1);

    let mut completions = 0usize;
    while let Some(id) = runner.next_completed(stream.document()).await {
        completions += 1;
        let entry = runner.cache().get(id).unwrap();
        assert!(entry.value().is_some());
    }
    assert!(completions >= 1);
    assert!(runner.is_idle());
    // At most 2 renders (initial in-flight + single coalesced final job), NOT 5!
    assert!(
        calls.load(Ordering::Relaxed) <= 2,
        "expected <= 2 render calls due to per-node coalescing, got {}",
        calls.load(Ordering::Relaxed)
    );

    let mermaid_id = stream
        .document()
        .nodes()
        .find(|n| n.is_mermaid())
        .unwrap()
        .id;
    let entry = runner.cache().get(mermaid_id).unwrap();
    assert!(entry.is_finalized());
    assert!(entry.value().unwrap().contains("E --> F"));
}

#[tokio::test]
async fn derived_runner_re_renders_on_config_change_and_cleans_up_on_reset() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut runner = DerivedRunner::new(
        Arc::new(CountingMermaidAscii {
            config: 1,
            delay: Duration::ZERO,
            calls: Arc::clone(&calls),
        }),
        DerivedRunnerOptions::default(),
    );
    let mut stream = MdStream::new();
    let u = stream
        .push("```mermaid\nflowchart LR\nA --> B\n```\n")
        .unwrap();
    runner.apply_update(stream.document(), &u);
    let id = runner.next_completed(stream.document()).await.unwrap();
    assert_eq!(
        runner.cache().get(id).unwrap().value().map(String::as_str),
        Some("ascii(cfg=1): flowchart LR\nA --> B")
    );

    // Terminal resize bumps config_version -> automatic full re-render!
    runner.set_renderer(
        Arc::new(CountingMermaidAscii {
            config: 2,
            delay: Duration::ZERO,
            calls: Arc::clone(&calls),
        }),
        stream.document(),
    );
    let id2 = runner.next_completed(stream.document()).await.unwrap();
    assert_eq!(id2, id);
    assert_eq!(
        runner.cache().get(id).unwrap().status,
        ArtifactStatus::Ready { finalized: true }
    );
    assert_eq!(
        runner.cache().get(id).unwrap().value().map(String::as_str),
        Some("ascii(cfg=2): flowchart LR\nA --> B")
    );

    // Reset clears cache cleanly.
    let reset = stream.reset();
    runner.apply_update(stream.document(), &reset);
    assert!(runner.cache().is_empty());
    assert!(runner.next_completed(stream.document()).await.is_none());
}
