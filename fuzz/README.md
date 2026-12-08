# Fuzzing mdstream

The fuzz targets use [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz)
and the same document invariants as the conformance suite.

- `stream_chunking` varies UTF-8 split schedules, flush cadence, tail repair,
  and custom block configuration. The finalized tree must match a one-shot
  parse with the same custom grammar and repair disabled.
- `structured_pending` streams combinations of nested lists, fences, quotes,
  tables, footnotes, citations, custom blocks, comments, and Unicode. It checks
  fully projected live prefixes, repair source maps, reset, and atomic limit
  rejection followed by a valid retry.

Check both binaries with stable Rust, then run either target with nightly.

```sh
cargo check --manifest-path fuzz/Cargo.toml --bins
cargo +nightly fuzz run stream_chunking -- -max_total_time=60
cargo +nightly fuzz run structured_pending -- -max_total_time=60
```

Pass a saved crash input to `cargo +nightly fuzz run <target> <input>` to replay it.
