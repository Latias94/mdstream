#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use mdstream::{CustomBlockSpec, Limits, LinkRepairMode, TailRepairOptions};
use mdstream_conformance::{normalize_document, run_schedule};

const MAX_INPUT_BYTES: usize = 1024;

#[derive(Arbitrary, Debug)]
struct StreamCase<'a> {
    widths: Vec<u8>,
    flush_every: Option<u8>,
    repair: Option<Repair>,
    custom: Option<Custom>,
    markdown: &'a str,
}

#[derive(Arbitrary, Debug)]
struct Repair {
    text_only_links: bool,
    bold: bool,
    inline_code: bool,
}

#[derive(Arbitrary, Debug)]
struct Custom {
    directive: bool,
    opaque: bool,
}

fn split<'a>(source: &'a str, widths: &[u8]) -> Vec<&'a str> {
    let boundaries: Vec<_> = source
        .char_indices()
        .map(|(offset, _)| offset)
        .chain([source.len()])
        .collect();
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut widths = widths.iter().copied();
    while start + 1 < boundaries.len() {
        let width = usize::from(widths.next().unwrap_or(15)) + 1;
        let end = (start + width).min(boundaries.len() - 1);
        chunks.push(&source[boundaries[start]..boundaries[end]]);
        start = end;
    }
    chunks
}

fuzz_target!(|case: StreamCase<'_>| {
    let mut end = case.markdown.len().min(MAX_INPUT_BYTES);
    while !case.markdown.is_char_boundary(end) {
        end -= 1;
    }
    let source = &case.markdown[..end];
    let chunks = split(source, &case.widths);
    let repair = case.repair.map(|repair| TailRepairOptions {
        bold: repair.bold,
        inline_code: repair.inline_code,
        link_mode: if repair.text_only_links {
            LinkRepairMode::TextOnly
        } else {
            LinkRepairMode::PendingNode
        },
        ..TailRepairOptions::default()
    });
    let custom = case.custom.map(|custom| {
        let spec = if custom.directive {
            CustomBlockSpec::directive("note")
        } else {
            CustomBlockSpec::tag("thinking")
        };
        spec.opaque(custom.opaque)
    });
    let limits = Limits {
        // Keep deeply nested inputs in the convergence test. Limit rejections have their own target.
        max_depth: MAX_INPUT_BYTES + 1,
        immediate_compile_bytes: 64,
        ..Limits::default()
    };
    let flush_every = case.flush_every.map(|value| usize::from(value % 8) + 1);

    // run_schedule checks document invariants after every push, flush, and finish.
    let streamed = run_schedule(&chunks, custom.as_slice(), limits, repair, flush_every);
    let whole = run_schedule(&[source], custom.as_slice(), limits, None, None);
    assert_eq!(streamed.source(), whole.source());
    assert_eq!(normalize_document(&streamed), normalize_document(&whole));
});
