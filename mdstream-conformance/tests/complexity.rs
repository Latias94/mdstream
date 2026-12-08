use mdstream::{
    CustomBlockSpec, Limits, LinkRepairMode, MdStream, NodeKind, Stability, TailRepairOptions,
};
use mdstream_conformance::{
    assert_document_invariants, document_links, normalize_document, run_schedule,
};
use proptest::prelude::*;

#[test]
fn streaming_64kb_code_fence_1byte_chunks_uses_fast_path() {
    let body = "let value = 42;\n".repeat(4096); // 65,536 bytes
    let markdown = format!("```rust\n{body}```\n");

    let mut stream = MdStream::new();
    // Push opening fence line first, then stream body 1 byte at a time.
    stream.push("```rust\n").unwrap();
    for byte in body.as_bytes() {
        let s = std::str::from_utf8(std::slice::from_ref(byte)).unwrap();
        let update = stream.push(s).unwrap();
        assert!(
            update.pending_range.is_empty(),
            "code fence body byte should project immediately via fast path"
        );
    }

    let mid_metrics = stream.metrics();
    assert!(
        mid_metrics.fast_path_hits >= 60_000,
        "expected >= 60,000 fast_path_hits on 64 KB 1-byte code fence, got {}",
        mid_metrics.fast_path_hits
    );
    assert!(
        mid_metrics.parse_passes <= 16,
        "expected <= 16 parse passes during 64 KB code fence body, got {}",
        mid_metrics.parse_passes
    );
    assert!(
        mid_metrics.parsed_source_bytes <= 128_000,
        "parsed_source_bytes exploded to {}",
        mid_metrics.parsed_source_bytes
    );

    let code_node = stream
        .document()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::CodeBlock { .. }))
        .expect("live code block");
    assert!(!code_node.is_closed());
    assert_eq!(
        stream.document().display_text(code_node.id).as_deref(),
        Some(body.as_str())
    );

    stream.push("```\n").unwrap();
    let closed_node = stream
        .document()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::CodeBlock { .. }))
        .expect("closed code block");
    assert!(closed_node.is_closed());

    stream.finish().unwrap();
    let whole = run_schedule(&[&markdown], &[], Limits::default(), None, None);
    assert_eq!(
        normalize_document(stream.document()),
        normalize_document(&whole)
    );
}

#[test]
fn streaming_64kb_single_line_paragraph_and_fence_stay_linear() {
    use std::time::{Duration, Instant};

    for opener in ["", "```rust\n"] {
        let mut stream = MdStream::new();
        let initial = format!("{opener}a");
        stream.push(&initial).unwrap();
        let before = stream.metrics();
        let start = Instant::now();
        for _ in 1..65_536 {
            assert!(stream.push("a").unwrap().pending_range.is_empty());
        }
        let elapsed = start.elapsed();
        let after = stream.metrics();
        assert!(after.fast_path_hits - before.fast_path_hits >= 60_000);
        assert_eq!(before.parse_passes, after.parse_passes);
        assert_eq!(before.parsed_source_bytes, after.parsed_source_bytes);
        assert!(
            elapsed < Duration::from_secs(2),
            "{opener:?} took {elapsed:?}"
        );
        let root = stream.document().roots()[0];
        assert_eq!(
            stream.document().collect_plain_text(root),
            "a".repeat(65_536)
        );
    }
}

#[test]
fn bare_blank_lines_defer_large_loose_lists_until_flush() {
    let mut stream = MdStream::new();
    let list = format!("- first\n\n  {}\n", "a".repeat(18_000));
    stream.push(&list).unwrap();
    let before = stream.metrics();
    for _ in 0..600 {
        stream.push("\n").unwrap();
    }
    assert_eq!(stream.metrics().parse_passes, before.parse_passes);
    assert_eq!(stream.document().pending_range().len(), 600);
    stream.flush().unwrap();
    assert!(stream.document().pending_range().is_empty());
    assert_eq!(stream.metrics().parse_passes, before.parse_passes + 1);

    let mut small = MdStream::builder()
        .limits(Limits {
            immediate_compile_bytes: 32,
            ..Limits::default()
        })
        .build()
        .unwrap();
    small.push(&format!("- {}\n", "a".repeat(48))).unwrap();
    let before = small.metrics();
    assert!(small.push("\n").unwrap().pending_range.is_empty());
    assert_eq!(small.metrics().parse_passes, before.parse_passes + 1);
}

#[test]
fn streaming_16kb_table_stays_bounded_and_converges() {
    let mut rows = vec![
        "| col_a | col_b | col_c |\n".to_string(),
        "| :--- | :---: | ---: |\n".to_string(),
    ];
    for i in 0..250 {
        rows.push(format!(
            "| row_{i:04} | value_{i:04}_payload_data | {:08} |\n",
            i * 17
        ));
    }
    let full: String = rows.concat();
    assert!(full.len() > 12_000);

    let mut stream = MdStream::new();
    for (idx, row) in rows.iter().enumerate() {
        stream.push(row).unwrap();
        if (idx + 1) % 25 == 0 {
            stream.flush().unwrap();
            assert!(stream.document().pending_source().is_empty());
        }
    }
    let mid_metrics = stream.metrics();
    // Without throttling, 250 full parses of a ~14 KB growing table would parse ~1.75 MB.
    // Geometric checkpointing + periodic flush keeps total parsed bytes tightly bounded.
    assert!(
        mid_metrics.parsed_source_bytes < 500_000,
        "table parsed_source_bytes too high: {}",
        mid_metrics.parsed_source_bytes
    );

    stream.finish().unwrap();
    let whole = run_schedule(&[&full], &[], Limits::default(), None, None);
    assert_eq!(
        normalize_document(stream.document()),
        normalize_document(&whole)
    );
}

#[test]
fn streaming_1025_atx_headings_freezes_linearly() {
    let mut stream = MdStream::new();
    let mut full = String::new();
    for i in 0..1025 {
        let line = format!("# heading {i}\n");
        full.push_str(&line);
        stream.push(&line).unwrap();
    }

    let mid = stream.metrics();
    assert!(
        mid.stable_root_count >= 1000,
        "expected >= 1000 frozen roots before finish(), got {}",
        mid.stable_root_count
    );
    assert!(
        mid.frontier_bytes < 512,
        "expected small mutable frontier < 512 bytes, got {}",
        mid.frontier_bytes
    );
    assert!(
        mid.parsed_source_bytes < 250_000,
        "expected linear parsed_source_bytes for 1025 headings, got {}",
        mid.parsed_source_bytes
    );

    stream.finish().unwrap();
    let whole = run_schedule(&[&full], &[], Limits::default(), None, None);
    assert_eq!(
        normalize_document(stream.document()),
        normalize_document(&whole)
    );
}

#[test]
fn late_reference_definition_targets_only_affected_roots_in_500_root_doc() {
    let mut chunks = Vec::new();
    chunks.push("See [target] early.\n\n".to_string());
    for i in 0..498 {
        chunks.push(format!("Independent paragraph {i} with plain prose.\n\n"));
    }
    chunks.push("See [target] again.\n\n".to_string());

    let mut stream = MdStream::new();
    for chunk in &chunks {
        stream.push(chunk).unwrap();
    }
    let before_def_bytes = stream.metrics().parsed_source_bytes;
    let first_root_id = stream.document().roots()[0];
    assert_eq!(
        stream.document().node(first_root_id).unwrap().stability(),
        Stability::Stable
    );

    let def = "[target]: https://example.com/resolved \"Resolved\"\n";
    stream.push(def).unwrap();
    let after_def = stream.metrics();
    assert!(
        after_def.semantic_correction_passes >= 1,
        "expected targeted semantic correction pass when late definition arrived"
    );
    assert!(
        after_def.parsed_source_bytes - before_def_bytes < 4_096,
        "targeted semantic correction should not re-parse all 500 roots (delta = {} bytes)",
        after_def.parsed_source_bytes - before_def_bytes
    );
    // Stable root NodeId must be preserved across targeted semantic correction.
    assert_eq!(stream.document().roots()[0], first_root_id);
    // Links must already be resolved BEFORE finish().
    let live_links = document_links(stream.document());
    assert_eq!(
        live_links,
        vec![
            (
                "https://example.com/resolved".to_string(),
                "Resolved".to_string()
            ),
            (
                "https://example.com/resolved".to_string(),
                "Resolved".to_string()
            ),
        ]
    );

    stream.finish().unwrap();
    let mut full: String = chunks.concat();
    full.push_str(def);
    let whole = run_schedule(&[&full], &[], Limits::default(), None, None);
    assert_eq!(
        normalize_document(stream.document()),
        normalize_document(&whole)
    );
}

#[test]
fn tail_repair_live_midstream_projection_is_non_destructive_and_clears_on_finish() {
    // 1. PendingNode link mode + bold + multi-byte UTF-8
    let mut stream = MdStream::builder()
        .tail_repair(TailRepairOptions::default())
        .build()
        .unwrap();
    let raw = "你好 **世界🦀 和 [文档](https://ex";
    stream.push(raw).unwrap();
    assert_eq!(stream.document().source(), raw);
    assert_document_invariants(stream.document());

    let doc = stream.document();
    assert!(
        doc.nodes().any(|n| matches!(n.kind, NodeKind::Strong)),
        "unclosed **bold should render as Strong mid-stream with tail_repair"
    );
    assert!(
        doc.nodes().any(|n| matches!(
            n.kind,
            NodeKind::Link {
                destination: None,
                pending: true,
                ..
            }
        )),
        "incomplete link should render as pending Link with destination: None"
    );

    // Finish without closing -> tail repair must NOT run on finish(); exact CommonMark wins!
    stream.finish().unwrap();
    assert!(
        !stream
            .document()
            .nodes()
            .any(|n| matches!(n.kind, NodeKind::Link { pending: true, .. })),
        "pending synthetic link must never survive finish()"
    );
    let whole = run_schedule(&[raw], &[], Limits::default(), None, None);
    assert_eq!(
        normalize_document(stream.document()),
        normalize_document(&whole)
    );

    // 2. TextOnly link mode
    let mut text_only = MdStream::builder()
        .tail_repair(TailRepairOptions {
            link_mode: LinkRepairMode::TextOnly,
            ..TailRepairOptions::default()
        })
        .build()
        .unwrap();
    text_only.push("Read [the guide](https://par").unwrap();
    assert!(
        !text_only
            .document()
            .nodes()
            .any(|n| matches!(n.kind, NodeKind::Link { .. }))
    );
    let p_id = text_only.document().roots()[0];
    assert_eq!(
        text_only.document().collect_plain_text(p_id),
        "Read the guide"
    );
    text_only.push("tial.test/doc) now.").unwrap();
    text_only.finish().unwrap();
    assert_eq!(
        document_links(text_only.document()),
        vec![("https://partial.test/doc".to_string(), String::new())]
    );
}

#[test]
fn trigger_heavy_paragraph_stays_bounded_and_converges() {
    let unit = "*a* _b_ `c` &amp; ~~d~~ ";
    let full = format!("{}\n", unit.repeat(200)); // ~4.8 KB single paragraph
    let mut stream = MdStream::new();
    for chunk in full.as_bytes().chunks(13) {
        let s = std::str::from_utf8(chunk).unwrap();
        stream.push(s).unwrap();
    }
    let mid = stream.metrics();
    assert!(
        mid.parsed_source_bytes < 120_000,
        "trigger-heavy paragraph parsed too many bytes: {}",
        mid.parsed_source_bytes
    );
    stream.finish().unwrap();
    let whole = run_schedule(&[&full], &[], Limits::default(), None, None);
    assert_eq!(
        normalize_document(stream.document()),
        normalize_document(&whole)
    );
}

const MIXED_CORPUS: &[&str] = &[
    "- one:\n\n  ```cpp\n  int x = 1;\n  ```\n\n- two:\n\n  ```python\n  print('🦀')\n  ```\n",
    "> [!NOTE]\n> Callout with **bold**, `code`, and [ref].\n>\n> - item\n>\n>   ~~~rust\n>   fn f() {}\n>   ~~~\n\n[ref]: https://example.com \"Title\"\n",
    "| H1 | H2 |\n| --- | ---: |\n| a &amp; b | $x^2$ |\n| [read [draft]](/url) | [^fn1] |\n\n[^fn1]: Footnote body\n\n    continued line\n",
    "<thinking mode=\"deep\">\nStep 1: **plan** with [@cite].\n</thinking>\n\nAnswer citing [@cite].\n\n[@cite]: https://paper.test \"Paper\"\n",
    "1. a\n\n10. b\n\n```text\nbody\n```\n<thinking>\nnot custom\n</thinking>\n",
];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn random_multichunk_schedules_converge_identically(
        doc_idx in 0usize..MIXED_CORPUS.len(),
        cut_points in prop::collection::vec(0usize..512, 1..20),
        use_tail_repair in any::<bool>(),
        flush_every in prop::option::of(1usize..6),
    ) {
        let md = MIXED_CORPUS[doc_idx];
        let custom = [CustomBlockSpec::tag("thinking")];
        let char_offsets: Vec<usize> = md.char_indices().map(|(i, _)| i).collect();
        let mut cuts: Vec<usize> = cut_points
            .into_iter()
            .map(|c| char_offsets[c % char_offsets.len()])
            .filter(|&c| c > 0 && c < md.len())
            .collect();
        cuts.sort_unstable();
        cuts.dedup();

        let mut chunks = Vec::new();
        let mut prev = 0;
        for c in cuts {
            chunks.push(&md[prev..c]);
            prev = c;
        }
        chunks.push(&md[prev..]);

        let repair = use_tail_repair.then(TailRepairOptions::default);
        let streamed = run_schedule(&chunks, &custom, Limits::default(), repair, flush_every);
        let whole = run_schedule(&[md], &custom, Limits::default(), None, None);
        prop_assert_eq!(normalize_document(&streamed), normalize_document(&whole));
    }
}
