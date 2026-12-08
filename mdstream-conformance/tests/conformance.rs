use std::collections::BTreeSet;

use mdstream::{
    CodeBlockSyntax, CodeFenceMarker, CustomBlockSpec, Document, LimitKind, Limits, MdStream, Node,
    NodeKind, ResourceKind, SourceMapSegment, Stability, StreamError, TailRepairOptions, Update,
    repair_markdown_tail,
};
use mdstream_conformance::{
    assert_document_invariants, assert_live_prefix_matches, document_links, load_commonmark_spec,
    normalize_document, pulldown_oracle_links, run_schedule,
};

fn assert_all_single_cuts(markdown: &str, custom: &[CustomBlockSpec]) {
    let whole = run_schedule(&[markdown], custom, Limits::default(), None, None);
    let expected = normalize_document(&whole);

    // Every single internal UTF-8 cut
    for (cut, _) in markdown.char_indices().skip(1) {
        let split = run_schedule(
            &[&markdown[..cut], &markdown[cut..]],
            custom,
            Limits::default(),
            None,
            None,
        );
        assert_eq!(
            normalize_document(&split),
            expected,
            "single cut at byte {cut} diverged for input:\n{markdown:?}"
        );
    }

    let limits = Limits::default();
    let repair = TailRepairOptions::default();
    let mut builder = MdStream::builder().tail_repair(repair.clone());
    for spec in custom {
        builder = builder.custom_block(spec.clone());
    }
    let mut repaired = builder.build().unwrap();
    for (index, (start, ch)) in markdown.char_indices().enumerate() {
        repaired
            .push(&markdown[start..start + ch.len_utf8()])
            .unwrap();
        assert_document_invariants(repaired.document());
        if (index + 1) % 4 == 0 {
            repaired.flush().unwrap();
        }
        assert_live_prefix_matches(&repaired, custom, limits, Some(repair.clone()));
    }
    repaired.finish().unwrap();
    assert_document_invariants(repaired.document());
    assert_eq!(
        normalize_document(repaired.document()),
        expected,
        "char-by-char with tail_repair diverged for input:\n{markdown:?}"
    );
}

#[test]
fn commonmark_652_spec_all_single_cuts_invariant() {
    let cases = load_commonmark_spec();
    assert_eq!(cases.len(), 652);
    let mut total_cuts = 0usize;

    for case in &cases {
        let whole = run_schedule(&[&case.markdown], &[], Limits::default(), None, None);
        let expected = normalize_document(&whole);
        assert_eq!(
            document_links(&whole),
            pulldown_oracle_links(&case.markdown),
            "spec example {} link set diverged from pulldown-cmark oracle",
            case.example
        );

        for (cut, _) in case.markdown.char_indices().skip(1) {
            total_cuts += 1;
            let split = run_schedule(
                &[&case.markdown[..cut], &case.markdown[cut..]],
                &[],
                Limits::default(),
                None,
                None,
            );
            assert_eq!(
                normalize_document(&split),
                expected,
                "CommonMark spec example {} diverged at single cut byte {cut}\ninput: {:?}",
                case.example,
                case.markdown
            );
        }
    }
    assert!(
        total_cuts >= 14_000,
        "expected >= 14,000 single cuts across 652 spec cases, ran {total_cuts}"
    );
}

#[test]
fn issue_3_list_indented_fences_live_midstream_visibility_and_invariance() {
    let markdown = "- one:\n\n  ```cpp\n  x\n  ```\n\n- two:\n\n  ```python\n  y\n  ```\n";
    assert_all_single_cuts(markdown, &[]);

    // Live mid-stream visibility gate:
    // BEFORE finish() and while outer List is still open, closing the first indented fence MUST
    // surface a closed `cpp` CodeBlock with body `"x\n"`.
    let mut stream = MdStream::new();
    stream.push("- one:\n\n  ```cpp\n").unwrap();
    stream.push("  x\n").unwrap();
    stream.push("  ```\n").unwrap();

    let doc = stream.document();
    assert!(!doc.is_finished());
    let cpp_block = doc
        .nodes()
        .find(|n| n.code_language() == Some("cpp"))
        .expect("cpp fenced code block must be visible BEFORE finish() while list is still open");
    assert!(
        cpp_block.is_closed(),
        "first indented fence must report closed == true as soon as its closing fence line completes"
    );
    assert_eq!(doc.display_text(cpp_block.id).as_deref(), Some("x\n"));

    // Continue streaming second item.
    stream
        .push("\n- two:\n\n  ```python\n  y\n  ```\n")
        .unwrap();
    let py_block = stream
        .document()
        .nodes()
        .find(|n| n.code_language() == Some("python"))
        .expect("python fenced code block must be visible BEFORE finish()");
    assert!(py_block.is_closed());
    assert_eq!(
        stream.document().display_text(py_block.id).as_deref(),
        Some("y\n")
    );

    stream.finish().unwrap();
    assert_eq!(stream.document().roots().len(), 1);
    let root = stream
        .document()
        .node(stream.document().roots()[0])
        .unwrap();
    assert!(matches!(root.kind, NodeKind::List { ordered: false, .. }));
    assert_eq!(root.stability(), Stability::Stable);
}

#[test]
fn audit_18_p1_and_adversarial_counterexamples() {
    let plain_cases = [
        // 1. Indented reference definition (previously crashed with InvalidSourceBoundary(1))
        " [x]: /\n\n[x]\n",
        // 2. Closed top-level fence followed by paragraph
        "```\nx\n```\n\nnext paragraph\n\n",
        // 3. Broken reference callback MUST NOT hijack valid outer inline link!
        "[read [draft]](/url)\n",
        // 4. Multiline reference title
        "[x]: /\n'title'\n\n[x]\n",
        // 5. Indented incomplete marker lazy continuation
        "> a\n #x\n",
        // 6. Empty ordered list item followed by multi-digit item
        "1. a\n2.\n3. b\n",
        // 7. Blank line + multi-digit continuation merging back into ordered list
        "1. a\n\n10. b\n",
        // 8. Intraword underscore revoking emphasis
        "x _a_b\n",
        // 9. ATX closing hashes revoked by trailing letter
        "# cap ###x\n",
        // 10. Entity completed by semicolon
        "A &amp;\n",
        // 11. Tab inside nested list tilde fence (4-col tab stop leaves 2 leading spaces)
        "- ~~~\n\tfoo\n  ~~~\n",
        // 12. Blockquote + ordered list + fence exited by blockquote continuation
        "> 10. ~~~\n>     code\n> x\n",
        // 13. Footnote blank line + indented continuation
        "[^a]: a\n\n    b\n",
        // 14. Footnote trailing blank lines + list child (previously errored on range trim)
        "[^a]: * x\n\n\nnext\n",
        // 15. NBSP is NOT a CommonMark blank line
        "a\n\u{00a0}\nb\n",
        // 16. Two roots on same physical line
        "[^a]: [^b]: x\n",
        // 17. Late footnote overriding earlier empty-dest link `[[^a]]()`
        "[[^a]]()\n\n[^a]: x\n",
        // 18. Citation edge normalization & first-definition-wins
        "[@@a]: https://example.com\n[@ a]: https://example.org\n[@x]: https://a.test\n\n[@x]: https://b.test\n\n[@x]\n",
        // 19. Local definition inside blockquote cannot shadow frozen global first definition
        "[x]: /first\n\n> [x]: /second\n\n[x]\n",
        // 20. Ordered/4-space/tab/tilde Issue #3 variants
        "10. one:\n\n    ```cpp\n    x\n    ```\n\n11. two:\n\n    ```python\n    y\n    ```\n",
        "- one:\n\n\t```cpp\n\tx\n\t```\n\n- two:\n\n\t```python\n\ty\n\t```\n",
        "> - one:\n>\n>   ```cpp\n>   x\n>   ```\n>\n> - two:\n>\n>   ```python\n>   y\n>   ```\n",
    ];

    for md in plain_cases {
        assert_all_single_cuts(md, &[]);
        let whole = run_schedule(&[md], &[], Limits::default(), None, None);
        assert_eq!(
            document_links(&whole),
            pulldown_oracle_links(md),
            "link oracle mismatch for {md:?}"
        );
    }

    // Verify `[read [draft]](/url)` specifically produces the valid outer `/url` link!
    let link_doc = run_schedule(
        &["[read [draft]](/url)\n"],
        &[],
        Limits::default(),
        None,
        None,
    );
    assert_eq!(
        document_links(&link_doc),
        vec![("/url".to_string(), String::new())]
    );

    // Verify `- ~~~\n\tfoo\n  ~~~\n` preserves 2 leading spaces in code body (`"  foo\n"`).
    let tab_doc = run_schedule(
        &["- ~~~\n\tfoo\n  ~~~\n"],
        &[],
        Limits::default(),
        None,
        None,
    );
    let code = tab_doc
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::CodeBlock { .. }))
        .expect("code block");
    assert_eq!(tab_doc.display_text(code.id).as_deref(), Some("  foo\n"));

    // Verify closed top-level fence followed by paragraph is visible mid-stream BEFORE finish().
    let mut fence_stream = MdStream::new();
    for chunk in ["```\nx\n", "```\n", "\n", "next paragraph", "\n\n"] {
        fence_stream.push(chunk).unwrap();
        assert_live_prefix_matches(&fence_stream, &[], Limits::default(), None);
    }
    assert!(
        fence_stream
            .document()
            .nodes()
            .any(|n| matches!(n.kind, NodeKind::Paragraph)
                && fence_stream.document().collect_plain_text(n.id) == "next paragraph"),
        "paragraph after closed top-level fence must be visible before finish()"
    );

    // Custom block cases:
    // A. Closed fence immediately followed by `<thinking>` (no blank line -> NOT Custom!)
    // B. HTML comment across blank line before opaque `<x>` (definitions inside opaque do not leak)
    let specs = [
        CustomBlockSpec::tag("thinking"),
        CustomBlockSpec::tag("x").opaque(true),
    ];
    assert_all_single_cuts(
        "```text\nbody\n```\n<thinking>\nbody\n</thinking>\n",
        &specs,
    );
    assert_all_single_cuts("a <!--\n\n<x>\n\n[@c]: https://u.test\n\n</x>\n", &specs);
    assert_all_single_cuts(
        "<thinking>\nHello **world**\n</thinking>\n\nAfter\n",
        &specs,
    );
}

#[test]
fn pulldown_global_link_ref_expansion_50_to_80_invariance() {
    let url = format!("https://example.com/{}", "a".repeat(1980));
    let mut prefix = format!("[a]: {url}\n\n");
    for _ in 0..80 {
        prefix.push_str("[a] ");
    }
    prefix.push_str("\n\n# Witness\n\n");
    let tail = "h".repeat(170_000);

    let mut stream = MdStream::new();
    stream.push(&prefix).unwrap();
    assert_eq!(document_links(stream.document()).len(), 50);
    let root = stream.document().roots()[0];
    assert_eq!(
        stream.document().node(root).unwrap().stability(),
        Stability::Stable
    );
    stream.push(&tail).unwrap();
    stream.push("\n").unwrap();
    if !stream.document().pending_source().is_empty() {
        stream.flush().unwrap();
    }
    assert_live_and_final(&mut stream, &[], Limits::default(), None, |doc| {
        assert_eq!(
            document_links(doc).len(),
            80,
            "reference expansion after budget growth (finished: {})",
            doc.is_finished(),
        );
    });
}

#[test]
fn budget_reparse_keeps_stable_roots_when_their_witness_becomes_a_definition() {
    let url = "a".repeat(2_000);
    let links = "[a] ".repeat(80);
    let mut stream = MdStream::new();
    let first = stream
        .push(&format!("[a]: /{url}\n\n{links}\n\n[late\n"))
        .unwrap();
    let root = stream.document().roots()[0];
    assert_eq!(first.newly_stabilized_roots, [root]);
    assert_eq!(document_links(stream.document()).len(), 50);

    let padding = " ".repeat(110_000);
    let update = stream.push(&format!("label]: /late\n{padding}")).unwrap();
    let doc = stream.document();
    assert_eq!(doc.roots(), [root]);
    assert!(document_links(doc).len() > 50);
    assert!(update.changed_roots.contains(&root));
    assert!(update.newly_stabilized_roots.is_empty());
    assert!(doc.stable_blocks().map(Node::id).eq([root]));
    assert!(stream.finish().unwrap().newly_stabilized_roots.is_empty());
}

fn assert_live_and_final(
    stream: &mut MdStream,
    custom: &[CustomBlockSpec],
    limits: Limits,
    tail_repair: Option<TailRepairOptions>,
    check: impl Fn(&Document),
) {
    assert!(stream.document().pending_source().is_empty());
    check(stream.document());
    assert_live_prefix_matches(stream, custom, limits, tail_repair.clone());

    let whole = run_schedule(
        &[stream.document().source()],
        custom,
        limits,
        tail_repair,
        None,
    );
    stream.finish().unwrap();
    let finished = stream.document();
    assert!(finished.is_finished());
    assert!(finished.pending_source().is_empty());
    assert_document_invariants(finished);
    check(finished);
    assert_eq!(
        normalize_document(finished),
        normalize_document(&whole),
        "final projection diverged for {:?}",
        finished.source(),
    );
}

#[test]
fn audit_html_opener_split_across_pushes_changes_block_kind() {
    let mut stream = MdStream::new();
    stream.push("<di").unwrap();
    let update = stream.push("v").unwrap();
    assert!(update.pending_range.is_empty());
    assert!(update.text_appends.is_empty());
    assert_live_and_final(&mut stream, &[], Limits::default(), None, |doc| {
        assert_eq!(doc.roots().len(), 1);
        let root = doc.node(doc.roots()[0]).unwrap();
        assert!(matches!(root.kind, NodeKind::Html { block: true, .. }));
        assert_eq!(doc.display_text(root.id).as_deref(), Some("<div"));
    });
}

#[test]
fn audit_nul_in_fence_body_is_normalized_during_push() {
    let mut stream = MdStream::new();
    stream.push("```\n").unwrap();
    let update = stream.push("a\0b").unwrap();
    assert!(update.pending_range.is_empty());
    assert!(update.text_appends.is_empty());
    assert_live_and_final(&mut stream, &[], Limits::default(), None, |doc| {
        let code = doc
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::CodeBlock { .. }))
            .expect("fenced code block");
        assert_eq!(doc.source(), "```\na\0b");
        assert_eq!(doc.display_text(code.id).as_deref(), Some("a\u{fffd}b"));
    });
}

#[test]
fn audit_html_fence_marker_does_not_affect_later_list_fence() {
    let mut stream = MdStream::new();
    stream
        .push("<pre>\n~~~\n</pre>\n\n10. item\n\n    ~~~rs\n    x\n    ~~~\n")
        .unwrap();
    assert_live_and_final(&mut stream, &[], Limits::default(), None, |doc| {
        let code = doc
            .nodes()
            .find(|node| node.code_language() == Some("rs"))
            .unwrap();
        assert!(code.is_closed());
        assert!(matches!(
            code.kind,
            NodeKind::CodeBlock {
                syntax: CodeBlockSyntax::Fenced {
                    marker: CodeFenceMarker::Tilde,
                    length: 3
                },
                ..
            }
        ));
        assert_eq!(doc.display_text(code.id).as_deref(), Some("x\n"));
    });
}

#[test]
fn audit_custom_directives_respect_html_container_boundaries() {
    let custom = [CustomBlockSpec::directive("note")];
    for (markdown, expect_note) in [
        ("<pre>\n\n:::note\nx\n:::\n</pre>\n", false),
        ("> <!--\n\n:::note\nx\n:::\n", true),
    ] {
        let mut stream = MdStream::builder()
            .custom_block(custom[0].clone())
            .build()
            .unwrap();
        stream.push(markdown).unwrap();
        assert_live_and_final(&mut stream, &custom, Limits::default(), None, |doc| {
            let note = doc.roots().iter().find_map(|&id| {
                let node = doc.node(id).unwrap();
                matches!(&node.kind, NodeKind::Custom { name, .. } if name == "note")
                    .then_some(node)
            });
            assert_eq!(
                note.is_some(),
                expect_note,
                "directive detection for {markdown:?}"
            );
            if let Some(note) = note {
                assert!(note.is_closed());
                assert_eq!(&doc.source()[note.body.clone()], "x\n");
            } else {
                assert_eq!(doc.roots().len(), 1);
                let root = doc.node(doc.roots()[0]).unwrap();
                assert!(matches!(root.kind, NodeKind::Html { block: true, .. }));
                assert_eq!(doc.display_text(root.id).as_deref(), Some(markdown));
            }
        });
    }
}

#[test]
fn audit_tail_repair_preserves_open_footnote_fence_text() {
    let repair = TailRepairOptions::default();
    let mut stream = MdStream::builder()
        .tail_repair(repair.clone())
        .build()
        .unwrap();
    let check_code = |doc: &Document, expected| {
        let code = doc
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::CodeBlock { .. }))
            .unwrap();
        assert_eq!(doc.display_text(code.id).as_deref(), Some(expected));
    };

    stream.push("[^n]: ~~~\n    **sample").unwrap();
    assert!(stream.document().pending_source().is_empty());
    check_code(stream.document(), "**sample");
    assert_live_prefix_matches(&stream, &[], Limits::default(), Some(repair.clone()));

    let update = stream.push("z").unwrap();
    assert!(update.pending_range.is_empty());
    assert_live_and_final(&mut stream, &[], Limits::default(), Some(repair), |doc| {
        check_code(doc, "**samplez");
    });
}

#[test]
fn audit_single_line_text_and_code_appends_match_one_shot() {
    let body = "a".repeat(512);
    for opener in ["", "```rs\n"] {
        let mut stream = MdStream::new();
        stream.push(opener).unwrap();
        for _ in 0..body.len() {
            stream.push("a").unwrap();
        }
        assert_live_and_final(&mut stream, &[], Limits::default(), None, |doc| {
            assert_eq!(doc.roots().len(), 1);
            assert_eq!(doc.collect_plain_text(doc.roots()[0]), body);
        });
    }
}

#[test]
fn audit_nested_fence_closer_projects_without_flush() {
    let limits = Limits {
        immediate_compile_bytes: 0,
        ..Limits::default()
    };
    let mut stream = MdStream::builder().limits(limits).build().unwrap();
    stream.push("10. item\n\n    > ~~~\n    > x\n").unwrap();
    let update = stream.push("    > ~~~\n").unwrap();
    assert!(update.pending_range.is_empty());
    assert_live_and_final(&mut stream, &[], limits, None, |doc| {
        let code = doc
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::CodeBlock { .. }))
            .unwrap();
        assert!(code.is_closed());
        assert_eq!(doc.display_text(code.id).as_deref(), Some("x\n"));
    });
}

#[test]
fn audit_late_footnote_definition_resolves_escaped_table_label() {
    let mut stream = MdStream::new();
    stream
        .push("| h |\n| --- |\n| [^a\\|b] |\n\n# witness\n")
        .unwrap();
    let table_id = stream.document().roots()[0];
    let table = stream.document().node(table_id).unwrap();
    assert!(matches!(table.kind, NodeKind::Table { .. }));
    assert_eq!(table.stability(), Stability::Stable);

    let update = stream.push("\n[^a|b]: note\n").unwrap();
    assert!(update.pending_range.is_empty());
    assert_live_and_final(&mut stream, &[], Limits::default(), None, |doc| {
        assert_eq!(doc.roots()[0], table_id);
        let resource = doc
            .nodes()
            .find_map(|node| match &node.kind {
                NodeKind::FootnoteReference { label, resource } if label == "a|b" => *resource,
                _ => None,
            })
            .expect("resolved footnote from the table cell");
        assert_eq!(
            doc.resource(resource).unwrap().kind,
            ResourceKind::Footnote {
                label: "a|b".into()
            }
        );
    });
}

#[test]
fn stabilized_roots_cover_the_stream_lifecycle() {
    let mut stream = MdStream::new();
    let mut batch = Update::default();
    let mut seen = BTreeSet::new();
    let mut record = |doc: &Document, update: Update| {
        for &id in &update.newly_stabilized_roots {
            assert!(seen.insert(id), "root {id} stabilized twice");
        }
        batch.merge(update);
        let stable: BTreeSet<_> = doc.stable_blocks().map(Node::id).collect();
        assert_eq!(
            batch
                .newly_stabilized_roots
                .iter()
                .copied()
                .collect::<BTreeSet<_>>(),
            stable
        );
    };

    let update = stream.push("# Title\n\n[guide][docs]\n").unwrap();
    let doc = stream.document();
    let [title, guide] = *doc.roots() else {
        panic!("expected two roots");
    };
    assert_eq!(update.newly_stabilized_roots, [title]);
    assert!(doc.provisional_blocks().map(Node::id).eq([guide]));
    record(doc, update);

    let update = stream.push("\n# Witness\n").unwrap();
    assert_eq!(update.newly_stabilized_roots, [guide]);
    record(stream.document(), update);

    let update = stream.push("\n[docs]: /guide\n").unwrap();
    assert!(update.changed_roots.contains(&guide));
    assert!(update.changed_nodes.contains(&guide));
    assert!(update.newly_stabilized_roots.is_empty());
    assert_eq!(stream.metrics().semantic_correction_passes, 1);
    record(stream.document(), update);

    let update = stream.push("\n# Tail\n\nLast").unwrap();
    record(stream.document(), update);
    let pending: Vec<_> = stream
        .document()
        .provisional_blocks()
        .map(Node::id)
        .collect();
    assert_eq!(pending.len(), 2);

    let update = stream.finish().unwrap();
    assert_eq!(update.newly_stabilized_roots, pending);
    let doc = stream.document();
    assert!(
        doc.stable_blocks()
            .map(Node::id)
            .eq(doc.roots().iter().copied())
    );
    assert!(doc.provisional_blocks().next().is_none());
    record(doc, update);
    assert!(stream.finish().unwrap().newly_stabilized_roots.is_empty());
    let reset = stream.reset();
    assert!(reset.newly_stabilized_roots.is_empty());
    record(stream.document(), reset);
}

#[test]
fn audit_inline_custom_body_excludes_closing_tag_at_eof() {
    let custom = [CustomBlockSpec::tag("x").opaque(true)];
    let mut stream = MdStream::builder()
        .custom_block(custom[0].clone())
        .build()
        .unwrap();
    stream.push("<x>正文</x>").unwrap();
    assert_live_and_final(&mut stream, &custom, Limits::default(), None, |doc| {
        assert_eq!(doc.roots().len(), 1);
        let root = doc.node(doc.roots()[0]).unwrap();
        assert!(matches!(&root.kind, NodeKind::Custom { name, opaque: true, .. } if name == "x"));
        assert_eq!(root.body, 3..9);
        assert_eq!(root.children.len(), 1);
        assert_eq!(doc.display_text(root.children[0]).as_deref(), Some("正文"));
    });
}

#[test]
fn audit_update_merge_discards_appends_superseded_by_reprojection() {
    for (suffix, retained) in [("\n---\n", false), (" &amp;", true)] {
        let mut stream = MdStream::new();
        stream.push("a").unwrap();
        let mut merged = stream.push("b").unwrap();
        assert_eq!(merged.text_appends.len(), 1);
        let id = merged.text_appends[0].node_id;

        let projected = stream.push(suffix).unwrap();
        assert!(projected.text_appends.is_empty());
        if retained {
            assert!(projected.changed_nodes.contains(&id));
            assert!(!projected.removed_nodes.contains(&id));
        } else {
            assert!(projected.removed_nodes.contains(&id));
        }
        merged.merge(projected);
        assert!(merged.text_appends.is_empty());
        assert_live_and_final(&mut stream, &[], Limits::default(), None, |doc| {
            assert_eq!(
                doc.collect_plain_text(doc.roots()[0]),
                if retained { "ab &" } else { "ab" }
            );
        });
    }
}

#[test]
fn audit_repaired_emphasis_closes_before_trailing_spaces() {
    let repair = TailRepairOptions::default();
    let repaired = repair_markdown_tail("**hello ", &repair);
    assert_eq!(repaired.text, "**hello** ");
    assert_eq!(
        repaired.segments,
        [
            SourceMapSegment {
                repaired: 0..7,
                raw: 0..7
            },
            SourceMapSegment {
                repaired: 7..9,
                raw: 7..7
            },
            SourceMapSegment {
                repaired: 9..10,
                raw: 7..8
            },
        ]
    );

    let mut stream = MdStream::builder()
        .tail_repair(repair.clone())
        .build()
        .unwrap();
    stream.push("**hello").unwrap();
    stream.push(" ").unwrap();
    assert_live_and_final(&mut stream, &[], Limits::default(), Some(repair), |doc| {
        assert_eq!(doc.source(), "**hello ");
        let strong = doc
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::Strong));
        let plain = doc.collect_plain_text(doc.roots()[0]);
        if doc.is_finished() {
            assert!(strong.is_none());
            assert_eq!(plain.trim_end(), "**hello");
        } else {
            let strong = strong.expect("strong emphasis visible while typing");
            assert_eq!(doc.collect_plain_text(strong.id), "hello");
            assert_eq!(plain.trim_end(), "hello");
        }
    });
}

#[test]
fn audit_tail_repair_hides_html_tag_with_quoted_gt() {
    let repair = TailRepairOptions::default();
    let raw = "Hello <span title=\"a > b";
    assert_eq!(repair_markdown_tail(raw, &repair).text, "Hello ");
    let mut stream = MdStream::builder()
        .tail_repair(repair.clone())
        .build()
        .unwrap();
    stream.push(raw).unwrap();
    assert_live_and_final(&mut stream, &[], Limits::default(), Some(repair), |doc| {
        assert_eq!(doc.source(), raw);
        let plain = doc.collect_plain_text(doc.roots()[0]);
        if doc.is_finished() {
            assert_eq!(plain, raw);
        } else {
            assert_eq!(plain.trim_end(), "Hello");
        }
    });
}

#[test]
fn audit_flushed_loose_list_resolves_frozen_and_late_definitions() {
    let limits = Limits {
        immediate_compile_bytes: 16,
        ..Limits::default()
    };
    let mut stream = MdStream::builder().limits(limits).build().unwrap();
    stream
        .push("[early]: /first \"Early\"\n\n# Witness\n\n- start [early]\n")
        .unwrap();
    for _ in 0..16 {
        stream.push("\n- next [early] and [late]\n").unwrap();
    }
    stream.push("\n[late]: /last \"Late\"\n").unwrap();
    stream.flush().unwrap();
    assert_live_and_final(&mut stream, &[], limits, None, |doc| {
        let list = doc.node(doc.roots()[1]).unwrap();
        assert!(matches!(list.kind, NodeKind::List { tight: false, .. }));
        assert_eq!(list.children.len(), 17);
        let early = ("/first".to_owned(), "Early".to_owned());
        let late = ("/last".to_owned(), "Late".to_owned());
        let mut expected = vec![early.clone()];
        expected.extend((0..16).flat_map(|_| [early.clone(), late.clone()]));
        assert_eq!(document_links(doc), expected);
    });
}

#[test]
fn audit_source_and_node_limit_rejections_preserve_projection() {
    let limits = Limits {
        max_source_bytes: 32,
        max_nodes: 4,
        ..Limits::default()
    };
    let mut stream = MdStream::builder().limits(limits).build().unwrap();
    stream.push("# kept\n\n").unwrap();
    let before = stream.document().clone();

    for (chunk, expected_kind, expected_limit) in [
        (
            "abcdefghijklmnopqrstuvwxyz",
            LimitKind::SourceBytes,
            limits.max_source_bytes,
        ),
        ("# one\n# two\n", LimitKind::Nodes, limits.max_nodes),
    ] {
        assert!(matches!(
            stream.push(chunk),
            Err(StreamError::LimitExceeded { kind, limit, actual })
                if kind == expected_kind && limit == expected_limit && actual > limit
        ));
        assert_eq!(stream.document(), &before);
    }
    assert_live_and_final(&mut stream, &[], limits, None, |doc| {
        assert_eq!(doc.source(), "# kept\n\n");
        assert_eq!(doc.collect_plain_text(doc.roots()[0]), "kept");
    });
}

#[test]
fn freshness_key_and_transactional_limits() {
    let mut stream = MdStream::builder()
        .limits(Limits {
            max_source_bytes: 32,
            ..Limits::default()
        })
        .build()
        .unwrap();

    stream.push("```mermaid\ngraph LR\n```").unwrap();
    let mermaid_id = stream
        .document()
        .nodes()
        .find(|n| n.is_mermaid())
        .expect("mermaid block")
        .id;
    let key1 = stream
        .document()
        .freshness_key(mermaid_id, 1, 1)
        .expect("key");
    assert!(key1.is_current(stream.document(), 1));
    assert!(!key1.is_current(stream.document(), 2));

    // Oversized push must fail atomically without mutating document or invalidating key1.
    let before = stream.document().clone();
    assert!(stream.push("this chunk exceeds 32 bytes easily!").is_err());
    assert_eq!(stream.document(), &before);
    assert!(key1.is_current(stream.document(), 1));
    assert_document_invariants(stream.document());

    // Reset increments session generation and invalidates old freshness keys.
    stream.reset();
    assert!(!key1.is_current(stream.document(), 1));
}
