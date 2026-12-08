# Release Checklist

Rust releases publish `mdstream` and `mdstream-tokio` to crates.io via OIDC Trusted Publishing
when a matching `vX.Y.Z` tag is pushed.

## Before Tagging

- [ ] Update `CHANGELOG.md` and confirm `workspace.package.version` in `Cargo.toml` and dependency
  versions in `mdstream-tokio/Cargo.toml` match `X.Y.Z`.
- [ ] Run the full verification gate locally:

  ```sh
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --all-features -- -D warnings
  cargo nextest run --workspace --all-features
  cargo test --workspace --all-features --doc
  RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --all-features
  cargo run -p mdstream --example minimal
  cargo run -p mdstream --example streaming_extension
  cargo run -p mdstream-tokio --example agent_tui -- --smoke
  cargo check --manifest-path fuzz/Cargo.toml --bins
  cargo package -p mdstream --locked
  ```

- [ ] Confirm `git diff --check` is clean and `Cargo.lock` is up to date.

## Publishing (`vX.Y.Z`)

- [ ] Ensure crates.io Trusted Publishing is linked for both `mdstream` and `mdstream-tokio`
  (repository `Latias94/mdstream`, workflow `release-rust.yml`, environment `crates-io`), and the
  GitHub `crates-io` environment permits `v*` tags.
- [ ] Push `main`, then create and push the annotated tag `vX.Y.Z`.
- [ ] Watch **Release Rust** (`.github/workflows/release-rust.yml`): it verifies the workspace,
  authenticates via `rust-lang/crates-io-auth-action@v1`, publishes `mdstream`, waits for the exact
  `crates.io/api/v1/crates/mdstream/X.Y.Z` endpoint to return HTTP 200, publishes `mdstream-tokio`,
  and creates the GitHub Release.
- [ ] Confirm both crates appear on crates.io and docs.rs builds cleanly.
