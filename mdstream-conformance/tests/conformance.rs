use mdstream::{CustomBlockSpec, Limits, MdStream, NodeKind, Stability, TailRepairOptions};
use mdstream_conformance::{
    assert_document_invariants, document_links, load_commonmark_spec, normalize_document,
    pulldown_oracle_links, run_schedule,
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

    // Char-by-char with tail repair ON must still converge to exact same final document!
    let chars: Vec<&str> = markdown
        .char_indices()
        .map(|(i, c)| &markdown[i..i + c.len_utf8()])
        .collect();
    let repaired = run_schedule(
        &chars,
        custom,
        Limits::default(),
        Some(TailRepairOptions::default()),
        Some(4),
    );
    assert_eq!(
        normalize_document(&repaired),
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
    let full = format!("{prefix}{tail}\n");

    let whole = run_schedule(&[&full], &[], Limits::default(), None, None);
    let split = run_schedule(&[&prefix, &tail, "\n"], &[], Limits::default(), None, None);
    assert_eq!(document_links(&split).len(), 80);
    assert_eq!(document_links(&whole).len(), 80);
    assert_eq!(normalize_document(&split), normalize_document(&whole));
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
