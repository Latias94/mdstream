use std::mem;

use crate::{MdStream, ResourceKind, SourceMapSegment, repair::RepairedTail};

use super::{
    index::{earliest_unclaimed_definition, normalize_label, parse_citation_key},
    lower::Compilation,
    *,
};

fn append(engine: &mut CompilerEngine, doc: &mut Document, chunk: &str) -> Update {
    let prev_len = doc.source.len();
    doc.source.push_str(chunk);
    engine.compile_push(doc, prev_len, chunk).unwrap()
}

// Seed a settled prefix to exercise reconciliation independently of boundary detection.
fn freeze_before(engine: &mut CompilerEngine, doc: &mut Document, offset: usize) {
    engine.frozen_definition_bytes += engine
        .definitions
        .freeze_before(offset, &mut engine.frozen_definitions);
    engine.frontier.frozen_offset = offset;
    engine.frontier.frozen_root_count = doc
        .blocks()
        .take_while(|node| node.source.end <= offset)
        .count();
    engine.frontier.custom_start_context =
        custom_start_context_at(&doc.source, CustomStartContext::DocumentStart, offset);
    for node in doc
        .nodes
        .values_mut()
        .filter(|node| node.source.end <= offset)
    {
        node.stability = Stability::Stable;
    }
}

#[test]
fn indexes_parser_definition_spans_and_folded_citation_keys() {
    let mut doc = Document::new(1);
    let mut engine = CompilerEngine::default();
    let source = " [Maße\t  WORD]: </co&ouml;rd>\n 'two words'\n\n[@@a]: /ordinary\n[@ a]: /ordinary-too\n[@Maße]: /citation\n\n[MASSE word] [@@a] [@ a] [@MASSE]\n";
    append(&mut engine, &mut doc, source);
    let definition = engine
        .frozen_definitions
        .links
        .get("masse word")
        .or_else(|| engine.definitions.links.get("masse word"))
        .unwrap();
    assert_eq!(
        &source[definition.source.clone()],
        "[Maße\t  WORD]: </co&ouml;rd>\n 'two words'"
    );
    assert_eq!(definition.target(), ("/coörd", Some("two words")));
    assert_eq!(
        parse_citation_key(&normalize_label("  @Maße\t")),
        Some("masse")
    );
    for invalid in ["@@a", "@ a", "@", "@a\u{a0}b"] {
        assert_eq!(parse_citation_key(&normalize_label(invalid)), None);
    }
    let defined: Vec<_> = doc
        .nodes()
        .filter_map(|node| match &node.kind {
            NodeKind::CitationDefinition { key, resource } => Some((key.as_str(), *resource)),
            _ => None,
        })
        .collect();
    assert_eq!(defined.len(), 1);
    assert_eq!(defined[0].0, "masse");
    assert!(doc.nodes().any(|node| matches!(&node.kind, NodeKind::CitationReference { key, resource: Some(id) } if key == "masse" && *id == defined[0].1)));
}

#[test]
fn known_links_override_local_shadows_without_hijacking_outer_links() {
    let mut doc = Document::new(1);
    let mut engine = CompilerEngine::default();
    let prefix = "[Maße\tA]: /first 'first title'\n\nPlain.\n\n";
    append(&mut engine, &mut doc, &format!("{prefix}# Tail\n"));
    freeze_before(&mut engine, &mut doc, prefix.len());
    append(
        &mut engine,
        &mut doc,
        "\n> [MASSE A]: /second\n\n[masse a] ![b][MASSE a]\n\n[read [draft]](/url)\n",
    );
    let targets: Vec<_> = doc
        .nodes()
        .filter_map(|node| match &node.kind {
            NodeKind::Link {
                destination: Some(dest),
                title,
                ..
            }
            | NodeKind::Image {
                destination: Some(dest),
                title,
                ..
            } => Some((dest.as_str(), title.as_deref())),
            _ => None,
        })
        .collect();
    assert_eq!(
        targets,
        [
            ("/first", Some("first title")),
            ("/first", Some("first title")),
            ("/url", None)
        ]
    );
    assert!(
        engine
            .dependencies
            .reverse
            .contains_key(&Dependency::Link("draft".to_owned()))
    );
    assert_eq!(
        engine.frozen_definitions.links.len() + engine.definitions.links.len(),
        1
    );
}

#[test]
fn late_definitions_update_only_dependent_frozen_roots() {
    let mut doc = Document::new(1);
    let mut engine = CompilerEngine::default();
    let prefix = "[read][target] and [@later]\n\n[[^a]]()\n\nIndependent.\n\n";
    append(&mut engine, &mut doc, &format!("{prefix}# Witness\n"));
    freeze_before(&mut engine, &mut doc, prefix.len());
    let (links, footnote, independent) =
        (doc.roots[0], doc.roots[1], doc.nodes[&doc.roots[2]].clone());
    let update = append(
        &mut engine,
        &mut doc,
        "\n[target]: /resolved\n[@later]: /citation\n[^a]: note\n",
    );
    assert_eq!(&doc.roots[..2], &[links, footnote]);
    assert_eq!(doc.node(independent.id), Some(&independent));
    assert!(update.changed_roots.contains(&links) && update.changed_roots.contains(&footnote));
    assert!(!update.changed_roots.contains(&independent.id));
    assert!(update.changed_nodes.contains(&links) && update.changed_nodes.contains(&footnote));
    assert!(update.newly_stabilized_roots.is_empty());
    assert_eq!(engine.metrics.semantic_correction_passes, 1);
    assert!(doc.nodes().any(|node| matches!(&node.kind, NodeKind::Link { destination: Some(dest), .. } if dest == "/resolved")));
    assert!(doc.nodes().any(|node| matches!(&node.kind, NodeKind::CitationReference { key, resource: Some(_) } if key == "later")));
    let child_kinds: Vec<_> = doc
        .node(footnote)
        .unwrap()
        .children
        .iter()
        .map(|id| &doc.nodes[id].kind)
        .collect();
    assert!(
        matches!(child_kinds.as_slice(), [NodeKind::Text { .. }, NodeKind::FootnoteReference { label, resource: Some(_) }, NodeKind::Text { .. }] if label == "a")
    );
}

#[test]
fn lowers_semantic_body_ranges_and_coalesces_adjacent_text() {
    let mut stream = MdStream::new();
    stream.push("plain **bold** A \\* &amp; é ` code ` $x$ ![**alt** &amp; text](/img)\n\n- ~~~\n\tfoo\n  ~~~\n").unwrap();
    stream.finish().unwrap();
    let doc = stream.document();
    let leaves: Vec<_> = doc
        .nodes()
        .filter_map(|node| {
            node.kind
                .semantic_text()
                .map(|text| (text, doc.display_text(node.id).unwrap()))
        })
        .collect();
    assert!(leaves.contains(&(&SemanticText::Source, "plain ".into())));
    assert!(leaves.contains(&(&SemanticText::Source, "code".into())));
    assert!(leaves.contains(&(&SemanticText::Source, "x".into())));
    assert!(leaves.contains(&(
        &SemanticText::Normalized(" A * & é ".to_owned()),
        " A * & é ".into()
    )));
    assert!(leaves.contains(&(
        &SemanticText::Normalized("  foo\n".to_owned()),
        "  foo\n".into()
    )));
    let image = doc
        .nodes()
        .find(|node| matches!(node.kind, NodeKind::Image { .. }))
        .unwrap();
    assert!(image.children.is_empty());
    assert_eq!(doc.collect_plain_text(image.id), "alt & text");
    assert!(
        doc.nodes()
            .all(|node| doc.source().get(node.source.clone()).is_some()
                && doc.source().get(node.body.clone()).is_some())
    );
}

#[test]
fn lowers_mapped_pending_nodes_and_synthetic_code() {
    let raw = "é `raw` ![图](broken";
    let head = raw.find("(broken").unwrap();
    let mut repaired = RepairedTail::identity(&raw[..head]);
    repaired.raw_len = raw.len();
    repaired.text.push_str("(mdstream:pending-image)");
    repaired.segments.push(SourceMapSegment {
        repaired: head..repaired.text.len(),
        raw: head..raw.len(),
    });
    let mut doc = Document::new(1);
    doc.source.push_str(raw);
    let engine = CompilerEngine::default();
    let mut compilation = Compilation::new(&engine, &doc, false);
    let nodes = compilation
        .lower_markdown(
            0..raw.len(),
            Some(&repaired),
            &mut Definitions::new(&DefinitionIndex::default()),
            &mut Vec::new(),
            true,
        )
        .unwrap();
    let image = nodes[0].children.last().unwrap();
    assert!(
        matches!(image.kind, NodeKind::Image { pending: true, destination: None, title: None, resource: None, reference_label: None, ref alt, .. } if alt.resolve(raw, image.body.clone()) == "图")
    );
    assert_eq!(&raw[image.source.clone()], "![图](broken");
    assert!(!image.closed);
    assert!(compilation.resources.updates().is_empty());

    let mut raw = "é `a".to_owned();
    let mut repaired = RepairedTail::identity(&raw);
    repaired.text.push_str(" b`");
    repaired.segments.push(SourceMapSegment {
        repaired: raw.len()..repaired.text.len(),
        raw: raw.len()..raw.len(),
    });
    mem::swap(&mut doc.source, &mut raw);
    let mut compilation = Compilation::new(&engine, &doc, false);
    let nodes = compilation
        .lower_markdown(
            0..doc.source.len(),
            Some(&repaired),
            &mut Definitions::new(&DefinitionIndex::default()),
            &mut Vec::new(),
            true,
        )
        .unwrap();
    let code = nodes[0].children.last().unwrap();
    assert!(
        matches!(&code.kind, NodeKind::InlineCode { text: SemanticText::Normalized(text) } if text == "a b")
    );
    assert_eq!(&doc.source[code.body.clone()], "a");
    assert!(!code.closed);
}

#[test]
fn resource_reversion_invalidates_freshness_in_unchanged_parents() {
    let mut doc = Document::new(1);
    let mut engine = CompilerEngine::default();
    append(&mut engine, &mut doc, "[@ref]\n\n[@ref]: /a\n");
    let root = doc.nodes[&doc.roots[0]].clone();
    let reference = doc.nodes[&root.children[0]].clone();
    let resource = doc.resources[&reference.kind.referenced_resource().unwrap()].clone();
    let first_key = doc.freshness_key(root.id, 1, 1).unwrap();
    let change = append(&mut engine, &mut doc, "'title'");
    assert!(change.resources_changed);
    assert!(!first_key.is_current(&doc, 1));
    assert!(
        matches!(&doc.resources[&resource.id].kind, ResourceKind::Citation { title: Some(title), .. } if title == "title")
    );
    let second_key = doc.freshness_key(root.id, 1, 2).unwrap();
    let revert = append(&mut engine, &mut doc, "x");
    assert!(revert.resources_changed);
    assert!(!first_key.is_current(&doc, 1) && !second_key.is_current(&doc, 1));
    assert_eq!(
        doc.node(root.id).unwrap().children_version,
        root.children_version
    );
    assert_eq!(doc.node(root.id).unwrap().version, root.version);
    let current = doc.node(reference.id).unwrap();
    assert_eq!(current.kind, reference.kind);
    assert_eq!(current.version.get(), reference.version.get() + 2);
    assert_eq!(doc.resources[&resource.id].kind, resource.kind);
    assert_eq!(doc.resources[&resource.id].version, resource.version + 2);
}

#[test]
fn frozen_definitions_leave_only_mutable_keys_in_the_frontier_index() {
    let mut doc = Document::new(1);
    let mut engine = CompilerEngine::default();
    let mut prefix = String::new();
    for i in 0..1_000 {
        use std::fmt::Write;
        writeln!(prefix, "[label-{i}]: /first").unwrap();
    }
    prefix.push_str("\n[^note]: original\n\n# Witness\n");
    append(&mut engine, &mut doc, &prefix);
    assert_eq!(engine.frozen_definitions.links.len(), 1_000);
    assert_eq!(engine.frozen_definitions.footnotes.len(), 1);
    assert_eq!(engine.definitions.len(), 0);
    let frozen_bytes = engine.frozen_definition_bytes;
    append(
        &mut engine,
        &mut doc,
        "\n[label-1] [^note]\n\n[label-1]: /shadow\n[late]: /late\n",
    );
    assert_eq!(engine.frozen_definition_bytes, frozen_bytes);
    assert_eq!(engine.definitions.len(), 1);
    assert!(engine.definitions.links.contains_key("late"));
    assert!(doc.nodes().any(|node| matches!(&node.kind,
        NodeKind::Link { destination: Some(dest), .. } if dest == "/first"
    )));
    assert!(doc.nodes().any(|node| matches!(&node.kind,
        NodeKind::FootnoteReference { label, .. } if label == "note"
    )));
}

#[test]
fn draft_node_limit_stops_at_the_first_excess_node() {
    let mut stream = MdStream::builder()
        .limits(Limits {
            max_nodes: 4,
            ..Limits::default()
        })
        .build()
        .unwrap();
    let before = stream.document().clone();
    assert_eq!(
        stream.push(&"# heading\n".repeat(1_000)),
        Err(StreamError::LimitExceeded {
            kind: LimitKind::Nodes,
            limit: 4,
            actual: 5
        })
    );
    assert_eq!(stream.document(), &before);
    assert_eq!(stream.metrics().parse_passes, 0);

    stream.push("![alt **with emphasis**](/image)").unwrap();
    stream.finish().unwrap();
    assert_eq!(stream.document().nodes().count(), 2);
}

#[test]
fn projection_limits_roll_back_nodes_indexes_and_metrics() {
    let cases = [
        (
            Limits {
                max_nodes: 3,
                ..Limits::default()
            },
            "\n\nsecond",
            LimitKind::Nodes,
        ),
        (
            Limits {
                max_depth: 2,
                ..Limits::default()
            },
            " **deep**",
            LimitKind::Depth,
        ),
        (
            Limits {
                max_definitions: 1,
                ..Limits::default()
            },
            "\n\n[a]: /a\n[b]: /b\n",
            LimitKind::Definitions,
        ),
        (
            Limits {
                max_definition_edges: 1,
                ..Limits::default()
            },
            " [read][a] [b]",
            LimitKind::DefinitionEdges,
        ),
        (
            Limits {
                max_metadata_bytes: 8,
                ..Limits::default()
            },
            " [link](/too-long)",
            LimitKind::MetadataBytes,
        ),
    ];
    for (limits, chunk, expected) in cases {
        let mut doc = Document::new(1);
        let mut engine = CompilerEngine::new(Vec::new(), limits, None);
        append(&mut engine, &mut doc, "start");
        let prev_len = doc.source.len();
        doc.source.push_str(chunk);
        let before = doc.clone();
        let before_engine = format!("{engine:?}");
        assert!(
            matches!(engine.compile_push(&mut doc, prev_len, chunk), Err(StreamError::LimitExceeded { kind, .. }) if kind == expected)
        );
        assert_eq!(doc, before);
        assert_eq!(format!("{engine:?}"), before_engine);
    }
}

#[test]
fn public_push_keeps_pending_cr_and_metrics_after_limit_error() {
    let mut stream = MdStream::builder()
        .limits(Limits {
            max_depth: 2,
            ..Limits::default()
        })
        .build()
        .unwrap();
    stream.push("start\r").unwrap();
    let before = stream.document().clone();
    let metrics = stream.metrics();
    assert!(matches!(
        stream.push("**deep**\r"),
        Err(StreamError::LimitExceeded {
            kind: LimitKind::Depth,
            ..
        })
    ));
    assert_eq!(stream.document(), &before);
    assert_eq!(stream.metrics(), metrics);
    stream.push("").unwrap();
    assert_eq!(stream.document(), &before);
    stream.push("b").unwrap();
    assert_eq!(stream.document().source(), "start\nb");
}

#[test]
fn final_reconcile_is_atomic_and_preserves_existing_ids() {
    let mut doc = Document::new(1);
    let mut engine = CompilerEngine::default();
    let prefix = "old\n\n";
    append(&mut engine, &mut doc, &format!("{prefix}# Next\n"));
    freeze_before(&mut engine, &mut doc, prefix.len());
    engine.limits.max_nodes = 3;
    let before = doc.clone();
    let before_engine = format!("{engine:?}");
    assert!(matches!(
        engine.compile_finish(&mut doc),
        Err(StreamError::LimitExceeded {
            kind: LimitKind::Nodes,
            ..
        })
    ));
    assert_eq!(doc, before);
    assert_eq!(format!("{engine:?}"), before_engine);
    engine.limits = Limits::default();
    let update = engine.compile_finish(&mut doc).unwrap();
    assert!(update.is_finished && !update.roots_changed);
    assert_eq!(doc.roots(), before.roots());
    assert_eq!(doc.nodes[&doc.roots[0]], before.nodes[&doc.roots[0]]);
    assert!(doc.nodes().all(|node| node.stability == Stability::Stable));
    assert_eq!(update.changed_roots, [doc.roots[1]]);
    assert_eq!(update.newly_stabilized_roots, [doc.roots[1]]);
}

#[test]
fn finish_stabilizes_new_roots_from_unprojected_source() {
    let mut stream = MdStream::builder()
        .limits(Limits {
            immediate_compile_bytes: 1,
            ..Limits::default()
        })
        .build()
        .unwrap();
    stream.push("# Title\n\n").unwrap();
    let title = stream.document().roots()[0];
    let deferred = stream.push("Tail").unwrap();
    assert!(deferred.newly_stabilized_roots.is_empty());
    assert_eq!(stream.document().pending_source(), "Tail");
    assert_eq!(stream.document().roots(), [title]);

    let update = stream.finish().unwrap();
    assert_eq!(stream.document().roots().len(), 2);
    assert_eq!(update.newly_stabilized_roots, stream.document().roots());
    assert_eq!(update.newly_stabilized_roots[0], title);
}

#[test]
fn code_append_checks_limits_and_text_append_updates_each_ancestor_once() {
    let mut doc = Document::new(1);
    let mut engine = CompilerEngine::default();
    append(&mut engine, &mut doc, "Hello");
    let root = doc.nodes[&doc.roots[0]].clone();
    let leaf = doc.nodes[&root.children[0]].clone();
    doc.source.push_str(" world");
    let update = engine
        .apply_append(
            &mut doc,
            5,
            FastPathPlan::ExtendTextLeaf {
                leaf_id: leaf.id,
                ancestors: vec![leaf.id, root.id],
                appended_range: 5..11,
            },
        )
        .unwrap();
    assert_eq!(update.changed_nodes, [leaf.id, root.id]);
    assert_eq!(update.changed_roots, [root.id]);
    assert_eq!(
        update.text_appends,
        [TextAppend {
            node_id: leaf.id,
            range: 5..11
        }]
    );
    assert_eq!(doc.nodes[&leaf.id].version, leaf.version.next());
    assert_eq!(doc.nodes[&root.id].version, root.version.next());
    assert_eq!(doc.collect_plain_text(root.id), "Hello world");

    let mut doc = Document::new(1);
    let mut engine = CompilerEngine::default();
    append(&mut engine, &mut doc, "- ~~~\n\tfoo");
    let code = doc
        .nodes()
        .find(|node| matches!(node.kind, NodeKind::CodeBlock { .. }))
        .unwrap()
        .id;
    let prev_len = doc.source.len();
    doc.source.push('x');
    engine.limits.max_metadata_bytes = engine.metadata_bytes;
    let before = doc.clone();
    let before_engine = format!("{engine:?}");
    let list = doc.roots[0];
    let plan = FastPathPlan::ExtendOpenCodeFence {
        code_node_id: code,
        ancestors: vec![doc.nodes[&list].children[0], list],
        appended_range: prev_len..doc.source.len(),
        normalized_delta: Some("x".to_owned()),
    };
    assert!(matches!(
        engine.apply_append(&mut doc, prev_len, plan.clone()),
        Err(StreamError::LimitExceeded {
            kind: LimitKind::MetadataBytes,
            ..
        })
    ));
    assert_eq!(doc, before);
    assert_eq!(format!("{engine:?}"), before_engine);
    engine.limits = Limits::default();
    let update = engine.apply_append(&mut doc, prev_len, plan).unwrap();
    assert_eq!(update.changed_roots, [list]);
    assert_eq!(doc.display_text(code).as_deref(), Some("  foox"));
}

#[test]
fn definition_barrier_retains_a_possible_multiline_title() {
    let mut engine = CompilerEngine::default();
    let mut doc = Document::new(1);
    let prefix = "# Witness\n\n";
    let raw = format!("{prefix} [x]: /\n'partial");
    append(&mut engine, &mut doc, &raw);
    assert_eq!(
        earliest_unclaimed_definition(&raw, 0..raw.len(), &engine.definitions),
        Some(prefix.len() + 1)
    );
    let raw = format!("{prefix} [x]: ");
    assert_eq!(
        earliest_unclaimed_definition(&raw, 0..raw.len(), &DefinitionIndex::default()),
        Some(prefix.len() + 1)
    );
}
