# Changelog

This project follows a pragmatic changelog format during early development.
Version numbers follow SemVer, but the public API is expected to change rapidly until `1.0`.

## [0.4.0]

- Rebuilt `mdstream` around a single owner, `MdStream`, with a directly owned
  typed `Document`, compact `Update` summaries, and chunk-invariant final
  CommonMark/GFM semantics.
- Fixed [issue #3](https://github.com/Latias94/mdstream/issues/3) in the live
  tree. Nested fences honor container indentation and close as soon as their
  closing line arrives, even inside a provisional list.
- Added opt-in tail repair with UTF-8-safe source maps and no mutation of
  canonical input. Added `FreshnessKey` and a zero-dependency streaming
  extension layer (`NodeRenderer`, `NodeInput`, `TriggerPolicy`,
  `RenderOutcome`, `DerivedCache`, plus `mdstream_tokio::DerivedRunner`) for
  Mermaid ASCII/SVG, syntax highlighting, math, and custom block renderers.
- Added `Update::newly_stabilized_roots` (`newlyStabilizedRoots` in TypeScript)
  and `Document::stable_blocks()` and `provisional_blocks()` for scrollback
  and live tail rendering.
- Shared CommonMark container scanning in `container.rs` and split semantic
  compilation into projection, indexing, lowering, and reconciliation modules
  under `semantics/`.
- Added bounded Tokio coalescing around one stream and rebuilt `@mdstream/core`
  around one Rust document per WASM stream instance.
- Split Rust and Web releases into independent tag workflows with crates.io
  and npm Trusted Publishing. The npm release publishes with provenance.
- Removed the wire protocol, reducer and processor crates, Merman adapter,
  C FFI, Dart, and Flutter from the workspace. Use the tags `v0.1.0` through
  `v0.3.0` for released legacy APIs and sources.

## 0.3.0 - 2026-07-07

This release focuses on a cleaner public API, safer streaming edge cases, and
stronger release verification.

### Breaking Changes

- Low-level `mdstream::pending` and `mdstream::syntax` module paths are now
  internal. Import `TerminatorOptions`, `terminate_markdown`, and syntax helpers
  from the crate root instead.

### Added

- Added `MdStreamBuilder` for setup-heavy streams that register boundary plugins
  or pending transformers before runtime.
- Added benchmark, property-test, and fuzzing coverage for streaming hot paths
  and chunk-boundary robustness.

### Fixed

- Fixed custom tag analysis for non-standalone closing tags such as
  `</tag> trailing`.
- Fixed custom tag analysis so code-indented tag-like lines are not treated as
  application tags.
- Fixed incomplete table delimiter handling across streaming chunk boundaries.
- Removed avoidable production panic paths, including sync pulldown
  scratch-buffer recovery.

### Changed

- Centralized Streamdown-compatible defaults plus internal container/reference
  handling so plugins, analyzers, core invalidation, and the pulldown adapter
  share one interpretation.
- Expanded CI and release checks for nextest, doc tests, examples,
  benchmark/fuzz compilation, packaging, and split MSRV validation.
- Upgraded direct dependency requirements: `pulldown-cmark` 0.13.4,
  `tokio` 1.52.3, `ratatui` 0.30.2, `crossterm` 0.29.0, and
  `unicode-width` 0.2.2.
- Raised `mdstream-tokio` MSRV to Rust 1.88.0. `mdstream` remains Rust 1.85+.

## [0.2.1]

- Fixed fenced code blocks nested in lists and blockquotes so indented closers
  do not swallow later list items ([issue #3](https://github.com/Latias94/mdstream/issues/3)).
- Changed patch release checks to query the exact crates.io version endpoint.

## 0.2.0

Highlights:
- Bugfix: code fence opening line no longer closes the fence immediately (thanks @omgpointless, #1).
- New: opt-in `sync` feature to require `Send + Sync` for `PendingTransformer` and `BoundaryPlugin`.
- New: `mdstream-tokio` crate (newline/time-window delta coalescing + an actor helper for owned `Update`s).
- New: `agent_tui` example (`cargo run -p mdstream-tokio --example agent_tui`) showing a Codex/Gemini-CLI style streaming UI:
  channel-fed updates, follow-tail, and pending code fence truncation to reduce flicker.
- Performance: borrowed update API (`append_ref` / `finalize_ref`) and faster pending code fence display updates for large blocks.
- Highlight: improved streaming smoothness for large code fences (fewer allocations + safer pending display).

## 0.1.0

Initial experimental release.

Highlights:
- Streaming-first block splitter: stable committed blocks + a single pending block.
- Pending terminator (Streamdown/remend-inspired) to reduce flicker from incomplete Markdown.
- Render-agnostic core designed for UI integrations (egui, gpui/Zed, TUI, etc.).
- Optional `pulldown-cmark` adapter (`pulldown` feature) with best-effort invalidation support.
- Custom boundary plugins (tag containers, `:::` containers) inspired by Streamdown + Incremark.
- Memory guardrail: optional buffer compaction via `Options.max_buffer_bytes`.
