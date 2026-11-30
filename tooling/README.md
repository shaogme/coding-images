# Rust tool versions

`rust-tools.lock.json` is the single product-version manifest for the Rust image
family. Rust toolchains, WASM tools, cross-compilation tools, `sccache`,
`cargo-binstall`, and Cargo CLI utilities read their versions from this file.
`images/rust/npins/sources.json` pins the Rust overlay revision.
`cargo-binstall` is installed from its checksummed upstream release artifacts.
WASM tools, `sccache`, `cross`, and `cargo-zigbuild` use their exact lock-pinned
crate versions through `cargo-binstall` with prebuilt-only strategies.

The five tools `wasm-pack`, `wasm-bindgen-cli`, `wasmi_cli`, `cross`, and
`cargo-zigbuild` must use already-built binaries. The lock records SHA-256
checksums for the `cargo-binstall` Linux release archives. All five tools and
`sccache` use the `cargo-binstall` provider with only the release metadata and
QuickInstall binary strategies; source compilation is disabled. The WASM tools
and `sccache` target Linux musl binaries on both supported architectures.
`wasmi_cli` includes a locked `cargo-binstall` URL template for the upstream
archive layout.

Run the updater manually or wait for `.github/workflows/update-lock.yml` to run
weekly. It refreshes exact Cargo crate versions, the `cargo-binstall` release
artifact URLs and checksums, and the Rust overlay npins revision, then opens a
pull request. The normal image CI builds amd64 and arm64 images and checks the installed command
versions before the lock update is merged.

For a local update, install `npins` and run:

```bash
env -u LD_LIBRARY_PATH nix-shell -p npins --run 'python3 scripts/update_rust_tools_lock.py'
python3 scripts/check_rust_tools_lock.py
env -u LD_LIBRARY_PATH nix-shell -p npins --run 'npins -d images/rust/npins verify'
```

The Nix toolchain derivation still builds the explicitly locked stable/nightly
Rust toolchains. `cargo-binstall` installs its exact lock-pinned amd64/arm64
release artifacts. `sccache`, `cross`, and `cargo-zigbuild` install their exact
lock-pinned versions through `cargo-binstall` binary strategies; the remaining
Cargo CLI tools use their lock-pinned versions through `cargo-binstall`.
