# Changelog

This project follows a pragmatic changelog format during early development.
Version numbers follow SemVer, but the public API is expected to change rapidly until `1.0`.

## [0.4.0] - 2026-12-08

Fearless architectural rewrite focusing on local-first simplicity, exact CommonMark/GFM convergence,
live nested container fences, and zero-dependency streaming extensibility.

### Breaking Changes

- Rebuilt `mdstream` around a single-owner `MdStream` holding one typed `Document` directly and
  returning compact owned `Update` summaries (`push`, `flush`, `finish`, `reset`).
- Unified resource guardrails into a single transactional `Limits` struct with atomic rollback and
  bounded pre-rejection allocation.
- Replaced the legacy multi-crate wire protocol (`mdstream-protocol`), dual Engine/Reducer sessions
  (`mdstream-bindings-core`), heavyweight processor scheduler (`mdstream-processors`), in-tree
  Merman adapter (`mdstream-merman`), C FFI (`mdstream-ffi`), and Dart/Flutter bindings with a
  focused 4-crate workspace (`mdstream`, `mdstream-tokio`, `mdstream-wasm`, private
  `mdstream-conformance`). Released legacy sources remain available under tags `v0.1.0`–`v0.3.0`.
- Rebuilt `@mdstream/core` around a single in-WASM `MdStream` instance with lossless decimal string
  IDs, first-class `displayText`, and `mergeUpdates`.

### Added

- **Unified zero-dependency streaming extensions**: `NodeRenderer`, `NodeInput` (including
  `completed_lines()` and `appended_from`), `TriggerPolicy` (`OnClose` / `OnLineOrClose` / `Live`),
  `RenderOutcome` (`Ready` / `Pending` last-good fallback / `Failed`), `RenderJob`, `DispatchPlan`,
  and `DerivedCache` in `mdstream`, plus bounded `spawn_blocking` `DerivedRunner` in `mdstream-tokio`.
- **Scrollback & live tail ergonomics**: `Update::newly_stabilized_roots` (`newlyStabilizedRoots`
  in TypeScript) plus zero-allocation `Document::stable_blocks()` and `Document::provisional_blocks()`.
- **Opt-in non-destructive `TailRepairOptions`**: closes dangling inline formatting and exposes
  incomplete links/images as inert `pending: true` nodes via UTF-8-safe piecewise `SourceMapSegment`s
  without mutating `Document::source()` or affecting `finish()`.
- **Lightweight `FreshnessKey`**: monotonic session generation, node input revision, processor
  config version, and request generation for staleness checks and cooperative cancellation.
- **652-spec conformance & complexity suite**: embedded full CommonMark 0.31.2 corpus (14,166
  single-cut schedules), live prefix equivalence assertions, and O(N) fast-path / complexity gates.
- **Decoupled OIDC Trusted Publishing**: independent `release-rust.yml` (`v*` via
  `rust-lang/crates-io-auth-action@v1`) and `release-web.yml` (`web-v*` via npm OIDC with
  provenance), with `--remap-path-prefix` ensuring zero leaked host paths in published WASM.

### Fixed

- Fixed [issue #3](https://github.com/Latias94/mdstream/issues/3) in the live streaming tree:
  indented fenced code blocks inside lists, blockquotes, and footnotes honor CommonMark 4-column
  tab stops and report `is_closed() == true` immediately when their closing line completes.
- Fixed known-definition `broken_link_callback` handling so nested brackets like `[read [draft]](/url)`
  resolve properly, alongside local-definition shadowing, late footnote/citation corrections, and
  global `link_ref_expansion_limit` (50 → 80) mid-stream recovery.
- Fixed `mdstream-tokio` chunk coalescing to genuinely concatenate chunks into one reusable buffer
  (single `MdStream::push` per batch), eliminated bounded-channel `recv -> inspect` deadlocks, and
  prevented cancelled `flush()`/`finish()` futures from swallowing pending batch errors.
- Fixed `@mdstream/core` browser WASM loading under non-root Vite `base` paths (`--base=/subpath/`),
  split UTF-16 surrogate pairs across JS `push()` calls, and strict `ES2022,DOM` TypeScript consumer
  declaration compatibility.

### Changed

- Consolidated CommonMark container and fence scanning into shared `mdstream/src/container.rs` and
  split semantic compilation into `mdstream/src/semantics/{mod,index,lower,reconcile}.rs`.
- Trimmed default `mdstream` dependencies to `pulldown-cmark` and `unicase` only (`serde` optional;
  no `serde_json` or `sha2`), cutting WASM size from ~432 KB gzip to ~213 KiB gzip.

## [0.2.1] - 2026-12-08

- Fixed fenced code blocks nested in lists and blockquotes so indented closers
  do not swallow later list items ([issue #3](https://github.com/Latias94/mdstream/issues/3)).
- Changed patch release checks to query the exact crates.io version endpoint.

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
