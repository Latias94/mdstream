#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use mdstream::{
    CustomBlockSpec, LimitKind, Limits, LinkRepairMode, MdStream, StreamError, TailRepairOptions,
    repair_markdown_tail,
};
use mdstream_conformance::{assert_document_invariants, assert_live_prefix_matches};

const SECTIONS: &[&str] = &[
    "- one:\n\n  ```rust\n  println!(\"🦀\");\n\t```\n\n  - nested\n",
    "> quoted\n>\n> ~~~text\n> **literal**\n> ~~~\n",
    "| Café | Note |\n| :--- | ---: |\n| &amp; | [^fn] |\n",
    "[^fn]: 中文 footnote\n\n    ```\n    *literal*\n    ```\n",
    "See [@paper].\n\n[@paper]: https://example.test \"Citation\"\n",
    "<thinking mode=\"deep\">\nRead **Café**.\n</thinking>\n",
    ":::note\n[文档](https://example.test)\n:::\n",
    "<!-- <thinking>\n~~~\n-->\n",
    "**世界🦀** and [文档](https://example.test)\r\n",
];

#[derive(Arbitrary, Debug)]
struct StructuredCase {
    order: u8,
    cut: Option<u16>,
    widths: [u8; 16],
    flush_every: u8,
    text_only_links: bool,
    opaque: bool,
    source_limit: bool,
    finish_before_reset: bool,
}

fn assert_repair_map(source: &str, repair: &TailRepairOptions) {
    let repaired = repair_markdown_tail(source, repair);
    assert_eq!(repaired.raw_len, source.len());
    for offset in 0..=repaired.text.len() {
        assert!(source.is_char_boundary(repaired.map_offset(source, offset)));
        let range = repaired.map_range(source, offset..(offset + 1).min(repaired.text.len()));
        assert!(source.get(range).is_some());
    }
    for segment in repaired.segments {
        assert!(source.get(segment.raw).is_some());
        assert!(repaired.text.get(segment.repaired).is_some());
    }
}

fn assert_limit_atomicity(reject_source: bool, repair: &TailRepairOptions) {
    let limits = Limits {
        max_source_bytes: 32,
        max_nodes: 4,
        ..Limits::default()
    };
    let builder = MdStream::builder()
        .limits(limits)
        .tail_repair(repair.clone());
    let mut stream = builder.clone().build().unwrap();
    let mut control = builder.build().unwrap();
    let prefix = "# kept\r";
    stream.push(prefix).unwrap();
    control.push(prefix).unwrap();
    let before = stream.document().clone();
    let metrics = stream.metrics();

    let (rejected, expected_kind, expected_limit) = if reject_source {
        (
            "\né界🦀é界🦀é界🦀é界🦀",
            LimitKind::SourceBytes,
            limits.max_source_bytes,
        )
    } else {
        ("\n# one\n# two\n", LimitKind::Nodes, limits.max_nodes)
    };
    assert!(matches!(
        stream.push(rejected),
        Err(StreamError::LimitExceeded { kind, limit, actual })
            if kind == expected_kind && limit == expected_limit && actual > limit
    ));
    assert_eq!(stream.document(), &before);
    assert_eq!(stream.metrics(), metrics);
    assert_document_invariants(stream.document());

    // The next chunk also checks that rejection preserved the pending CR and compiler state.
    assert_eq!(
        stream.push("\n\né").unwrap(),
        control.push("\n\né").unwrap()
    );
    assert_eq!(stream.finish().unwrap(), control.finish().unwrap());
    assert_eq!(stream.document(), control.document());
    assert_eq!(stream.metrics(), control.metrics());
    assert_document_invariants(stream.document());
}

fuzz_target!(|case: StructuredCase| {
    let order = usize::from(case.order) % SECTIONS.len();
    let source = [&SECTIONS[order..], &SECTIONS[..order]].concat().join("\n");
    let boundaries: Vec<_> = source
        .char_indices()
        .map(|(offset, _)| offset)
        .chain([source.len()])
        .collect();
    let end = case.cut.map_or(boundaries.len() - 1, |cut| {
        usize::from(cut) % boundaries.len()
    });
    let repair = TailRepairOptions {
        link_mode: if case.text_only_links {
            LinkRepairMode::TextOnly
        } else {
            LinkRepairMode::PendingNode
        },
        ..TailRepairOptions::default()
    };
    let custom = [
        CustomBlockSpec::tag("thinking").opaque(case.opaque),
        CustomBlockSpec::directive("note"),
    ];
    let limits = Limits {
        immediate_compile_bytes: 64,
        ..Limits::default()
    };
    let mut stream = MdStream::builder()
        .limits(limits)
        .tail_repair(repair.clone())
        .custom_block(custom[0].clone())
        .custom_block(custom[1].clone())
        .build()
        .unwrap();

    let flush_every = usize::from(case.flush_every % 8) + 1;
    let mut start = 0;
    for (index, width) in case.widths.into_iter().cycle().enumerate() {
        if start == end {
            break;
        }
        let next = (start + usize::from(width % 32) + 1).min(end);
        stream
            .push(&source[boundaries[start]..boundaries[next]])
            .unwrap();
        assert_document_invariants(stream.document());
        if (index + 1) % flush_every == 0 {
            stream.flush().unwrap();
            assert_document_invariants(stream.document());
            assert!(stream.document().pending_source().is_empty());
        }
        assert_live_prefix_matches(&stream, &custom, limits, Some(repair.clone()));
        start = next;
    }
    assert_repair_map(&source[..boundaries[end]], &repair);

    if case.finish_before_reset {
        stream.finish().unwrap();
        assert_document_invariants(stream.document());
        assert!(stream.document().pending_source().is_empty());
    }
    let doc = stream.document();
    let old_generation = doc.session_generation();
    let old_key = doc
        .roots()
        .first()
        .and_then(|&id| doc.freshness_key(id, 1, 1));
    assert!(stream.reset().full_reset);
    let doc = stream.document();
    assert_eq!(doc.session_generation(), old_generation + 1);
    assert!(doc.source().is_empty() && doc.roots().is_empty());
    assert_eq!(doc.node_count(), 0);
    assert_eq!(doc.resources().count(), 0);
    assert!(!doc.is_finished());
    assert_document_invariants(doc);
    stream.push("# 新\n").unwrap();
    assert_eq!(stream.document().source(), "# 新\n");
    if let Some(key) = old_key {
        assert!(!key.is_current(stream.document(), 1));
    }
    assert_document_invariants(stream.document());
    assert_limit_atomicity(case.source_limit, &repair);
});
