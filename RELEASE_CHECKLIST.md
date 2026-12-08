# Release Checklist

Rust crates and the npm package use independent tags. Each tag must match the
package version in the commit it points to.

## Before tagging

- [ ] Update the matching entry in `CHANGELOG.md` and check version fields in
  the relevant manifests and lockfiles.
- [ ] Confirm the relevant CI jobs passed on the release commit. Run the
  following Rust checks when preparing a crate release.

  ```sh
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --all-features -- -D warnings
  cargo nextest run --workspace --all-features
  cargo test --workspace --all-features --doc
  cargo +1.85.0 nextest run -p mdstream -p mdstream-conformance --all-features
  cargo run -p mdstream --example minimal
  cargo run -p mdstream-tokio --example agent_tui -- --smoke
  cargo check --manifest-path fuzz/Cargo.toml --bins
  cargo package -p mdstream --locked
  ```

- [ ] For Web, use Node 22 and the workspace's pnpm version. Install the
  `wasm32-unknown-unknown` Rust target, `wasm-pack`, and `wasm-opt` (Binaryen).

  ```sh
  pnpm install --frozen-lockfile
  pnpm --filter @mdstream/core build
  pnpm --filter @mdstream/core typecheck
  pnpm --filter @mdstream/core test
  pnpm --filter @mdstream/example-web typecheck
  pnpm --filter @mdstream/example-web test
  pnpm --filter @mdstream/example-web build --base=/subpath/
  ```

- [ ] Run `git diff --check` and confirm the release commit contains the
  intended sources and lockfiles.

## Rust (`vX.Y.Z`)

- [ ] Match the tag version to both `mdstream` and `mdstream-tokio`.
- [ ] In crates.io, configure a GitHub Actions Trusted Publisher for each
  crate. Set the repository, workflow `release-rust.yml`, and environment
  `crates-io`. The publish job requests an OIDC token through
  `rust-lang/crates-io-auth-action@v1`.
- [ ] Run **Release Rust** manually with `dry_run` enabled to verify the ref
  without publishing.
- [ ] Push `vX.Y.Z` to run the release workflow. It publishes `mdstream`, waits
  for that exact version to become visible, then publishes `mdstream-tokio`.
  Published versions are detected by the exact crate/version endpoint so a
  partial release can be rerun from the same tag.
- [ ] Confirm both crate versions and the GitHub Release are visible. A
  prerelease tag such as `vX.Y.Z-rc.1` creates a prerelease and leaves the
  latest stable release selected.

## Web (`web-vX.Y.Z`)

- [ ] Match the tag version to `@mdstream/core` in
  `bindings/typescript/package.json`.
- [ ] Configure npm Trusted Publishing (OIDC) on `npmjs.com` for `@mdstream/core`
  with workflow `release-web.yml` and GitHub environment `npm` (note: npm
  requires the package to exist on the registry first before Trusted Publishers
  can be attached, so the very first release is published manually once; after
  that, no `NPM_TOKEN` secret is required).
- [ ] Run **Release Web** manually with `dry_run` enabled to build, test, and
  pack with the release toolchain.
- [ ] Push `web-vX.Y.Z`. The workflow checks the npm package and the Vite build
  under `/subpath/`, then publishes the archive with `npm publish --provenance
  --access public`.
- [ ] Confirm `npm view @mdstream/core@X.Y.Z version` returns the tagged version
  and the npm package page shows its provenance.
