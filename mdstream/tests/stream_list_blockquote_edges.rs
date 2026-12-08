mod support;

use mdstream::{BlockKind, Options};

#[test]
fn list_allows_blank_line_between_items_chunking_invariance() {
    let markdown = "- item 1\n\n- item 2\n\nAfter\n";

    let opts = Options::default();
    let blocks_whole = support::collect_final_blocks(support::chunk_whole(markdown), opts.clone());
    let blocks_lines = support::collect_final_blocks(support::chunk_lines(markdown), opts.clone());
    let blocks_rand = support::collect_final_blocks(
        support::chunk_pseudo_random(markdown, "list_blank_line_between_items", 0, 40),
        opts.clone(),
    );

    assert_eq!(blocks_lines, blocks_whole);
    assert_eq!(blocks_rand, blocks_whole);

    assert_eq!(blocks_whole.len(), 2);
    assert_eq!(blocks_whole[0].0, BlockKind::List);
    assert!(blocks_whole[0].1.contains("- item 1\n\n- item 2\n\n"));
    assert_eq!(blocks_whole[1].0, BlockKind::Paragraph);
    assert_eq!(blocks_whole[1].1, "After\n");
}

#[test]
fn list_allows_multiline_item_then_next_item_chunking_invariance() {
    let markdown = "- item 1\n  continued line\n- item 2\n\nAfter\n";

    let opts = Options::default();
    let blocks_whole = support::collect_final_blocks(support::chunk_whole(markdown), opts.clone());
    let blocks_lines = support::collect_final_blocks(support::chunk_lines(markdown), opts.clone());
    let blocks_rand = support::collect_final_blocks(
        support::chunk_pseudo_random(markdown, "list_multiline_item_then_next_item", 0, 40),
        opts.clone(),
    );

    assert_eq!(blocks_lines, blocks_whole);
    assert_eq!(blocks_rand, blocks_whole);

    assert_eq!(blocks_whole.len(), 2);
    assert_eq!(blocks_whole[0].0, BlockKind::List);
    assert!(
        blocks_whole[0]
            .1
            .contains("- item 1\n  continued line\n- item 2\n\n")
    );
    assert_eq!(blocks_whole[1].1, "After\n");
}

#[test]
fn list_allows_blank_line_then_indented_continuation_chunking_invariance() {
    let markdown = "- item 1\n\n  continuation after blank\n- item 2\n\nAfter\n";

    let opts = Options::default();
    let blocks_whole = support::collect_final_blocks(support::chunk_whole(markdown), opts.clone());
    let blocks_lines = support::collect_final_blocks(support::chunk_lines(markdown), opts.clone());
    let blocks_rand = support::collect_final_blocks(
        support::chunk_pseudo_random(
            markdown,
            "list_blank_line_then_indented_continuation",
            0,
            40,
        ),
        opts.clone(),
    );

    assert_eq!(blocks_lines, blocks_whole);
    assert_eq!(blocks_rand, blocks_whole);

    assert_eq!(blocks_whole.len(), 2);
    assert_eq!(blocks_whole[0].0, BlockKind::List);
    assert!(
        blocks_whole[0]
            .1
            .contains("- item 1\n\n  continuation after blank\n- item 2\n\n")
    );
    assert_eq!(blocks_whole[1].1, "After\n");
}

#[test]
fn task_list_items_are_stable_chunking_invariance() {
    let markdown = "- [x] done\n  more\n- [ ] todo\n\nAfter\n";

    let opts = Options::default();
    let blocks_whole = support::collect_final_blocks(support::chunk_whole(markdown), opts.clone());
    let blocks_lines = support::collect_final_blocks(support::chunk_lines(markdown), opts.clone());
    let blocks_rand = support::collect_final_blocks(
        support::chunk_pseudo_random(markdown, "task_list_items_are_stable", 0, 40),
        opts.clone(),
    );

    assert_eq!(blocks_lines, blocks_whole);
    assert_eq!(blocks_rand, blocks_whole);

    assert_eq!(blocks_whole.len(), 2);
    assert_eq!(blocks_whole[0].0, BlockKind::List);
    assert!(
        blocks_whole[0]
            .1
            .contains("- [x] done\n  more\n- [ ] todo\n\n")
    );
    assert_eq!(blocks_whole[1].1, "After\n");
}

#[test]
fn blockquote_lazy_continuation_is_stable_chunking_invariance() {
    let markdown = "> quote line 1\nlazy continuation\n> quote line 2\n\nAfter\n";

    let opts = Options::default();
    let blocks_whole = support::collect_final_blocks(support::chunk_whole(markdown), opts.clone());
    let blocks_lines = support::collect_final_blocks(support::chunk_lines(markdown), opts.clone());
    let blocks_rand = support::collect_final_blocks(
        support::chunk_pseudo_random(markdown, "blockquote_lazy_continuation_is_stable", 0, 40),
        opts.clone(),
    );

    assert_eq!(blocks_lines, blocks_whole);
    assert_eq!(blocks_rand, blocks_whole);

    assert_eq!(blocks_whole.len(), 2);
    assert_eq!(blocks_whole[0].0, BlockKind::BlockQuote);
    assert!(
        blocks_whole[0]
            .1
            .contains("> quote line 1\nlazy continuation\n> quote line 2\n\n")
    );
    assert_eq!(blocks_whole[1].1, "After\n");
}

fn assert_all_single_cuts_match_whole(markdown: &str, opts: &Options) -> Vec<(BlockKind, String)> {
    let whole = support::collect_final_blocks(support::chunk_whole(markdown), opts.clone());
    let lines = support::collect_final_blocks(support::chunk_lines(markdown), opts.clone());
    let chars = support::collect_final_blocks(support::chunk_chars(markdown), opts.clone());
    assert_eq!(lines, whole, "line-by-line diverged from whole");
    assert_eq!(chars, whole, "char-by-char diverged from whole");

    for (cut, _) in markdown.char_indices().skip(1) {
        let chunks = vec![markdown[..cut].to_string(), markdown[cut..].to_string()];
        let split = support::collect_final_blocks(chunks, opts.clone());
        assert_eq!(split, whole, "single cut at byte {cut} diverged from whole");
    }
    whole
}

#[test]
fn issue_3_indented_fenced_code_blocks_in_list_items() {
    // Exact reproduction from https://github.com/Latias94/mdstream/issues/3
    let markdown = "- one:\n\n  ```cpp\n  x\n  ```\n\n- two:\n\n  ```python\n  y\n  ```\n";
    let blocks = assert_all_single_cuts_match_whole(markdown, &Options::default());

    assert_eq!(blocks.len(), 1, "expected 1 list block, got {blocks:?}");
    assert_eq!(blocks[0].0, BlockKind::List);
    assert_eq!(blocks[0].1, markdown);

    // Also verify trailing paragraph cleanly splits after the list closes.
    let with_after = format!("{markdown}\nAfter\n");
    let blocks = assert_all_single_cuts_match_whole(&with_after, &Options::default());
    assert_eq!(blocks.len(), 2, "expected list + paragraph, got {blocks:?}");
    assert_eq!(blocks[0].0, BlockKind::List);
    assert!(blocks[0].1.contains("- two:\n\n  ```python\n  y\n  ```\n"));
    assert_eq!(blocks[1].0, BlockKind::Paragraph);
    assert_eq!(blocks[1].1, "After\n");
}

#[test]
fn list_nested_fences_without_blank_line_ordered_tab_tilde_and_longer_closers() {
    let cases = [
        // Tight (no blank line before indented fence)
        "- one:\n  ```cpp\n  x\n  ```\n- two:\n  ```python\n  y\n  ```\n\nAfter\n",
        // Ordered 1. (3-space indent) and 10. (4-space indent)
        "1. one:\n\n   ```cpp\n   x\n   ```\n\n2. two:\n\n   ```python\n   y\n   ```\n\nAfter\n",
        "10. one:\n\n    ```cpp\n    x\n    ```\n\n11. two:\n\n    ```python\n    y\n    ```\n\nAfter\n",
        // Tab-indented fence inside list item (CommonMark 4-col tab stop)
        "- one:\n\n\t```cpp\n\tx\n\t```\n\n- two:\n\n\t```python\n\ty\n\t```\n\nAfter\n",
        // Tilde fence with longer closer and fake markdown markers inside code body
        "- one:\n\n  ~~~\n  # not a heading\n  - not a list\n\n  ~~\n  ~~~~~\n\n- two:\n\n  ````rust\n  ```\n  ````\n\nAfter\n",
        // Fence starting directly on list item marker line
        "- ```cpp\n  x\n  ```\n- two:\n\nAfter\n",
        // Nested list item containing indented code fence
        "- outer\n  - inner:\n\n    ```cpp\n    x\n    ```\n\n  - inner 2\n- outer 2\n\nAfter\n",
    ];

    for (idx, markdown) in cases.iter().enumerate() {
        let blocks = assert_all_single_cuts_match_whole(markdown, &Options::default());
        assert_eq!(
            blocks.len(),
            2,
            "case {idx}: expected 2 blocks (List + Paragraph), got {blocks:?}"
        );
        assert_eq!(blocks[0].0, BlockKind::List, "case {idx}");
        assert_eq!(blocks[1].0, BlockKind::Paragraph, "case {idx}");
        assert_eq!(blocks[1].1, "After\n", "case {idx}");
    }
}

#[test]
fn list_nested_fence_container_exit_and_top_level_interrupt() {
    // Unclosed fence inside list item is implicitly closed when dedenting to a non-list paragraph.
    let dedent_exit = "- one:\n\n  ```cpp\n  x\n\nAfter\n";
    let blocks = assert_all_single_cuts_match_whole(dedent_exit, &Options::default());
    assert_eq!(blocks.len(), 2, "expected list + paragraph, got {blocks:?}");
    assert_eq!(blocks[0].0, BlockKind::List);
    assert_eq!(blocks[1].0, BlockKind::Paragraph);
    assert_eq!(blocks[1].1, "After\n");

    // Unclosed fence inside list item is implicitly closed by sibling list item, keeping one List.
    let sibling_close = "- one:\n  ```cpp\n  x\n- two:\n\nAfter\n";
    let blocks = assert_all_single_cuts_match_whole(sibling_close, &Options::default());
    assert_eq!(blocks.len(), 2, "expected list + paragraph, got {blocks:?}");
    assert_eq!(blocks[0].0, BlockKind::List);
    assert!(blocks[0].1.contains("- two:\n"));
    assert_eq!(blocks[1].0, BlockKind::Paragraph);
    assert_eq!(blocks[1].1, "After\n");

    // Column-0 fence after list item interrupts the list as a top-level CodeFence.
    let top_level_interrupt = "- one\n```cpp\nx\n```\n";
    let blocks = assert_all_single_cuts_match_whole(top_level_interrupt, &Options::default());
    assert_eq!(
        blocks.len(),
        2,
        "expected list + code fence, got {blocks:?}"
    );
    assert_eq!(blocks[0].0, BlockKind::List);
    assert_eq!(blocks[1].0, BlockKind::CodeFence);
    assert_eq!(blocks[1].1, "```cpp\nx\n```\n");
}

#[test]
fn blockquote_nested_fenced_code_blocks_and_list_combinations() {
    let cases = [
        "> one:\n>\n> ```cpp\n> x\n> ```\n>\n> two:\n>\n> ```python\n> y\n> ```\n\nAfter\n",
        "> - one:\n>\n>   ```cpp\n>   x\n>   ```\n>\n> - two:\n>\n>   ```python\n>   y\n>   ```\n\nAfter\n",
        // Unclosed fence inside blockquote exits when `>` prefix disappears.
        "> ```cpp\n> x\nAfter\n",
    ];

    for (idx, markdown) in cases.iter().enumerate() {
        let blocks = assert_all_single_cuts_match_whole(markdown, &Options::default());
        assert_eq!(
            blocks.len(),
            2,
            "blockquote case {idx}: expected BlockQuote + Paragraph, got {blocks:?}"
        );
        assert_eq!(blocks[0].0, BlockKind::BlockQuote, "case {idx}");
        assert_eq!(blocks[1].0, BlockKind::Paragraph, "case {idx}");
        assert_eq!(blocks[1].1, "After\n", "case {idx}");
    }
}

#[cfg(feature = "pulldown")]
#[test]
fn issue_3_pulldown_preserves_both_code_blocks_and_languages() {
    use mdstream::adapters::pulldown::{PulldownAdapter, PulldownAdapterOptions};
    use pulldown_cmark::{CodeBlockKind, Event, Tag};

    let markdown = "- one:\n\n  ```cpp\n  x\n  ```\n\n- two:\n\n  ```python\n  y\n  ```\n";
    let mut stream = mdstream::MdStream::new(Options::default());
    let mut adapter = PulldownAdapter::new(PulldownAdapterOptions::default());
    for line in support::chunk_lines(markdown) {
        let u = stream.append(&line);
        adapter.apply_update(&u);
    }
    let u = stream.finalize();
    adapter.apply_update(&u);

    let mut code_blocks: Vec<(String, String)> = Vec::new();
    let mut in_code: Option<(String, String)> = None;
    for block in stream.snapshot_blocks() {
        if let Some(events) = adapter.committed_events(block.id) {
            for ev in events {
                match ev {
                    Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                        in_code = Some((info.to_string(), String::new()));
                    }
                    Event::Text(t) if in_code.is_some() => {
                        in_code.as_mut().unwrap().1.push_str(t);
                    }
                    Event::End(pulldown_cmark::TagEnd::CodeBlock) => {
                        if let Some(pair) = in_code.take() {
                            code_blocks.push(pair);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(
        code_blocks,
        vec![
            ("cpp".to_string(), "x\n".to_string()),
            ("python".to_string(), "y\n".to_string()),
        ]
    );
}

#[test]
fn audit_counterexamples_nested_quotes_tabs_lazy_and_closers() {
    // 1. Nested blockquote fence split after first `>` on line 2
    let nested_quote = "> > ~~~\n> > x\n";
    let blocks = assert_all_single_cuts_match_whole(nested_quote, &Options::default());
    assert_eq!(
        blocks,
        vec![(BlockKind::BlockQuote, nested_quote.to_string())]
    );

    // 2. Exiting inner nested list fence returns to outer list item without splitting List
    let inner_to_outer = "- outer\n  - ~~~\n  parent\n- two\n";
    let blocks = assert_all_single_cuts_match_whole(inner_to_outer, &Options::default());
    assert_eq!(blocks, vec![(BlockKind::List, inner_to_outer.to_string())]);

    // 3. Lazy paragraph continuation inside list item preserves indent for later fence
    let lazy_then_fence = "- one\nlazy\n  ~~~\n  x\n  ~~~\n- two\n";
    let blocks = assert_all_single_cuts_match_whole(lazy_then_fence, &Options::default());
    assert_eq!(blocks, vec![(BlockKind::List, lazy_then_fence.to_string())]);

    // 4. Absolute 4-col tab stop after nested list marker (`- x\n  -\t~~~\n    x\n`)
    let nested_tab = "- x\n  -\t~~~\n    x\n";
    let blocks = assert_all_single_cuts_match_whole(nested_tab, &Options::default());
    assert_eq!(blocks, vec![(BlockKind::List, nested_tab.to_string())]);

    // 5. Tab after blockquote marker (`> \t~~~\nAfter\n`) opens fence so `After` exits
    let quote_tab = "> \t~~~\nAfter\n";
    let blocks = assert_all_single_cuts_match_whole(quote_tab, &Options::default());
    assert_eq!(
        blocks,
        vec![
            (BlockKind::BlockQuote, "> \t~~~\n".to_string()),
            (BlockKind::Paragraph, "After\n".to_string()),
        ]
    );

    // 6. Extra `>` inside quoted fence body is literal code, not a closer
    let quote_literal_gt = "> ~~~\n> > ~~~\n> ~~~\n> text\nlazy\n";
    let blocks = assert_all_single_cuts_match_whole(quote_literal_gt, &Options::default());
    assert_eq!(
        blocks,
        vec![(BlockKind::BlockQuote, quote_literal_gt.to_string())]
    );

    // 7. Explicit closer followed immediately by non-indented/non-quoted paragraph splits cleanly
    let list_after_closer = "- ~~~\n  ~~~\nAfter\n";
    let blocks = assert_all_single_cuts_match_whole(list_after_closer, &Options::default());
    assert_eq!(
        blocks,
        vec![
            (BlockKind::List, "- ~~~\n  ~~~\n".to_string()),
            (BlockKind::Paragraph, "After\n".to_string()),
        ]
    );
    let quote_after_closer = "> ~~~\n> ~~~\nAfter\n";
    let blocks = assert_all_single_cuts_match_whole(quote_after_closer, &Options::default());
    assert_eq!(
        blocks,
        vec![
            (BlockKind::BlockQuote, "> ~~~\n> ~~~\n".to_string()),
            (BlockKind::Paragraph, "After\n".to_string()),
        ]
    );

    // 8. Complete numeric line after open list fence exits list (prefix exemption is tail-only)
    let numeric_exit = "- ~~~\n123\n";
    let blocks = assert_all_single_cuts_match_whole(numeric_exit, &Options::default());
    assert_eq!(
        blocks,
        vec![
            (BlockKind::List, "- ~~~\n".to_string()),
            (BlockKind::Paragraph, "123\n".to_string()),
        ]
    );

    // 9. 4-space indented `- ~~~` inside blockquote is NOT a list marker / fence opener
    let quote_indented_dash = "> text\n>     - ~~~\nlazy\n";
    let blocks = assert_all_single_cuts_match_whole(quote_indented_dash, &Options::default());
    assert_eq!(
        blocks,
        vec![(BlockKind::BlockQuote, quote_indented_dash.to_string())]
    );

    // 10. Pending display does not strip code characters inside an open nested tilde fence
    let mut stream = mdstream::MdStream::new(Options::default());
    let u = stream.append("- ~~~\n  ![x");
    let pending = u.pending.expect("pending list block");
    assert_eq!(pending.display.as_deref(), Some("- ~~~\n  ![x"));
}
