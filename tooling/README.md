# Rust tool manager

当前实现和限制详见 [`rust-tool/README.md`](rust-tool/README.md)。

Edit [`rust-tools.toml`](rust-tools.toml) to change tool versions, toolchain components,
artifact targets, commands, or image profiles. [`rust-tools.lock.json`](rust-tools.lock.json)
is generated and records the selected upstream versions, immutable artifact URLs, binary paths,
crate registry checksums, Rust distribution checksums, and the normalized config digest.

The manager is an independent Cargo workspace under `rust-tool/`. It installs locked tool archives
directly and never invokes `cargo-binstall` or builds a tool from source. `cargo-binstall` remains
available as an ordinary, locked command-line tool. Rustup bootstrap is also locked. Lock schema v4
records immutable Rust distribution manifests and component checksums; installation builds a local
mirror containing only the selected locked archives and makes Rustup install from it. Rust commands
are Rustup proxies, so
`cargo +nightly`, `rustup run stable rustc ...`, and Rustup overrides use Rustup toolchains. The
Rustup home is separate from the persistent user Cargo home at `/data/cargo`.

## Validate and update

Run the workspace gates and validate the checked-in lock without network access:

```bash
cargo fmt --manifest-path tooling/rust-tool/Cargo.toml --all -- --check
cargo clippy --manifest-path tooling/rust-tool/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path tooling/rust-tool/Cargo.toml --workspace --locked
cargo run --manifest-path tooling/rust-tool/Cargo.toml --locked -p rust-tool-cli -- \
  --config tooling/rust-tools.toml --lock tooling/rust-tools.lock.json lock check
cargo cop --all-targets --all-features --workspace
```

Refresh the lock from the config with:

```bash
GH_TOKEN="$(gh auth token)" cargo run --manifest-path tooling/rust-tool/Cargo.toml --locked -p rust-tool-cli -- \
  --config tooling/rust-tools.toml --lock tooling/rust-tools.lock.json lock update
```

The updater uses `GITHUB_TOKEN`, then `GH_TOKEN`, when either is available to reduce GitHub API
rate limits. Public release resolution does not require a token. Tool artifacts are resolved and
downloaded concurrently, with a default limit of 10; set `download-concurrency` in
`rust-tools.toml` to change the limit or use `1` for sequential updates. `lock update --check` performs
the same resolution and checksum checks without writing the lock. A filtered update such as
`--tool sccache --artifact-target x86_64-unknown-linux-musl` preserves other platforms and fails
if it would change that tool's shared version; a full update is required for a version change.

## Build images

[`../scripts/stage_rust_tooling.sh`](../scripts/stage_rust_tooling.sh) is the shared staging
entry point used by local builds and GitHub Actions. On a native amd64 or arm64 machine it builds
the statically linked manager with the Nix derivation in `rust-tool/rust-tool.nix`, validates the
lock, and stages the manager binary, config, and lock into the Docker context's `.build-tooling/`.
Rust Dockerfiles call `rust-tool install` and `rust-tool verify` with the profile for that image.
They pass `--rustup-home /data/rustup`, and Rust dev-env profiles export the same `RUSTUP_HOME` for
root and dev identities.

The Rust profiles are `rust-common`, `rust-wasm`, `rust-cross`, `qemu-rust-common`, and
`qemu-rust-cross`. Rust targets belong only to profiles that declare them, so `wasm32-unknown-unknown`
is installed by `rust-wasm` and not by the common profile. The supported installation hosts are
`x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`.

Miri follows native Rustup selection. The stable default does not include Miri, so `cargo miri`
fails unless the selected toolchain has that component; use `cargo +nightly miri` to select the
configured nightly installation. Rustup exposes Miri through the `cargo-miri` proxy; there is no
standalone `miri` command alias.
