# Rust tool versions

`rust-tools.lock.json` is the single product-version manifest for the Rust image
family. Rust toolchains, WASM tools, cross-compilation tools, `sccache`,
`cargo-binstall`, and Cargo CLI utilities read their versions from this file.
`images/rust/npins/sources.json` pins the source revisions used for the Rust
overlay and the source-built bootstrap tools.

The five tools `wasm-pack`, `wasm-bindgen-cli`, `wasmi_cli`, `cross`, and
`cargo-zigbuild` must use already-built binaries. The lock records SHA-256
checksums for the official Linux release archives where available. `cross` and
`cargo-zigbuild` use `cargo-binstall` with only the release metadata and
QuickInstall binary strategies; source compilation is disabled.

Run the updater manually or wait for `.github/workflows/update-lock.yml` to run
weekly. It refreshes exact tool versions, official release artifact URLs and
checksums, and matching npins revisions, then opens a pull request. The normal
image CI builds amd64 and arm64 images and checks the installed command versions
before the lock update is merged.

For a local update, install `npins` and run:

```bash
env -u LD_LIBRARY_PATH nix-shell -p npins --run 'python3 scripts/update_rust_tools_lock.py'
python3 scripts/check_rust_tools_lock.py
env -u LD_LIBRARY_PATH nix-shell -p npins --run 'npins -d images/rust/npins verify'
```

The Nix toolchain derivation still builds the explicitly locked stable/nightly
Rust toolchains. `cargo-binstall` and `sccache` remain fixed source builds; the
other Cargo CLI tools install the exact lock version through `cargo-binstall`.
