use mdstream::{Document, MdStream, NodeKind, Stability, StreamError, TailRepairOptions, Update};

fn main() -> Result<(), StreamError> {
    let mut stream = MdStream::builder()
        .tail_repair(TailRepairOptions::default())
        .build()?;

    for chunk in [
        "# Preview\n\nFish &am",
        "p; chips\n\n",
        "- one:\n\n  ```rust\n",
        "  println!(\"hi\");\n",
    ] {
        let update = stream.push(chunk)?;
        write_scrollback(stream.document(), &update);
    }

    let doc = stream.document();
    let code = doc
        .nodes()
        .find(|node| node.code_language() == Some("rust"))
        .expect("open Rust fence");
    assert!(!code.is_closed());

    let update = stream.push("  ```\n")?;
    let doc = stream.document();
    write_scrollback(doc, &update);
    let code = doc
        .nodes()
        .find(|node| node.code_language() == Some("rust"))
        .expect("closed Rust fence inside the list item");
    assert!(!doc.is_finished());
    assert!(code.is_closed());
    assert_eq!(code.stability(), Stability::Provisional);
    let body = doc.display_text(code.id).expect("semantic code text");
    assert_eq!(body, "println!(\"hi\");\n");
    let key = doc.freshness_key(code.id, 1, 1).expect("processor key");
    assert!(key.is_current(doc, 1));
    println!("Live Rust fence:\n{body}");
    println!("Live work: {:?}", stream.metrics());

    let update = stream.finish()?;
    let doc = stream.document();
    write_scrollback(doc, &update);
    assert!(doc.is_finished());
    assert!(doc.pending_source().is_empty());
    assert!(doc.provisional_blocks().next().is_none());
    assert!(
        doc.nodes()
            .all(|node| node.stability() == Stability::Stable)
    );

    let mut roots = doc.stable_blocks();
    let heading = roots.next().expect("heading");
    assert!(matches!(heading.kind, NodeKind::Heading { level: 1 }));
    let paragraph = roots.next().expect("paragraph with an entity");
    assert_eq!(doc.collect_plain_text(paragraph.id), "Fish & chips");
    let list = roots.next().expect("list");
    assert!(matches!(list.kind, NodeKind::List { ordered: false, .. }));
    assert!(roots.next().is_none());
    assert!(doc.node(key.node_id).is_some_and(|node| node.is_closed()));
    assert_eq!(
        doc.display_text(key.node_id).as_deref(),
        Some("println!(\"hi\");\n")
    );
    Ok(())
}

fn write_scrollback(doc: &Document, update: &Update) {
    for &id in &update.newly_stabilized_roots {
        println!(
            "{}",
            doc.raw_source(id)
                .expect("newly stabilized root")
                .trim_end()
        );
    }
}
