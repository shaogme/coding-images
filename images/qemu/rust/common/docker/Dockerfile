# syntax=docker/dockerfile:1.7
ARG RUNTIME_PARENT_IMAGE=ghcr.io/shaogme/coding-images/qemu-common:latest

FROM ${RUNTIME_PARENT_IMAGE} AS runtime

WORKDIR /workspace

COPY .build-tooling /tmp/coding-tooling

RUN set -eu; \
    nix profile add \
        nixpkgs#coreutils \
        nixpkgs#curl \
        nixpkgs#findutils \
        nixpkgs#gnutar \
        nixpkgs#gzip \
        nixpkgs#jq; \
    nix profile add \
        nixpkgs#openssl \
        nixpkgs#valgrind \
        nixpkgs#gdb \
        nixpkgs#lldb \
        nixpkgs#llvmPackages.llvm \
        nixpkgs#perf \
        nixpkgs#elfutils; \
    toolchains="$(nix build --impure --no-link --print-out-paths --file /tmp/coding-tooling/rust.nix toolchains)"; \
    nix profile add "$toolchains"; \
    /tmp/coding-tooling/install-artifact.sh cargo-binstall; \
    export BINSTALL_NO_CONFIRM=true BINSTALL_DISABLE_TELEMETRY=true; \
    cargo_crates="$(jq -r '.tools | to_entries[] | select(.value.provider == "cargo-binstall" and (.key != "wasm-pack" and .key != "wasm-bindgen-cli" and .key != "wasmi_cli" and .key != "cross" and .key != "cargo-zigbuild")) | [.value.crate, .value.version, ((.value.strategies // ["crate-meta-data", "quick-install"]) | join(",")), (.value.targetLibc // "")] | @tsv' /tmp/coding-tooling/rust-tools.lock.json)"; \
    printf '%s\n' "$cargo_crates" | while IFS="$(printf '\t')" read -r crate version strategies target_libc; do \
        if [ -n "$target_libc" ]; then \
            case "$(uname -m)" in x86_64|amd64) target_arch=x86_64 ;; aarch64|arm64) target_arch=aarch64 ;; *) echo "Unsupported target architecture: $(uname -m)" >&2; exit 2 ;; esac; \
            cargo-binstall --target "${target_arch}-unknown-linux-${target_libc}" --strategies "$strategies" --root /usr/local "${crate}@${version}"; \
        else \
            cargo-binstall --strategies "$strategies" --root /usr/local "${crate}@${version}"; \
        fi; \
    done; \
    stable="$(jq -r '.toolchains.stable.version' /tmp/coding-tooling/rust-tools.lock.json)"; \
    rustc --version | grep -F "$stable"; \
    cargo +nightly --version | grep -i nightly; \
    cargo-binstall -V | grep -F "$(jq -r '.tools["cargo-binstall"].version' /tmp/coding-tooling/rust-tools.lock.json)"; \
    jq -r '.tools | to_entries[] | select(.value.provider == "cargo-binstall" and (.key != "wasm-pack" and .key != "wasm-bindgen-cli" and .key != "wasmi_cli" and .key != "cross" and .key != "cargo-zigbuild")) | [.key, .value.version, (.value.commands | join(","))] | @tsv' /tmp/coding-tooling/rust-tools.lock.json | \
    while IFS="$(printf '\t')" read -r name version commands; do \
        IFS=,; \
        for command in $commands; do \
            "$command" --version | grep -F "$version"; \
        done; \
        unset IFS; \
    done

COPY .config/dev-env.toml /etc/dev-env/profiles.d/40-coding-images-qemu-rust.toml
RUN rm -f /etc/dev-env/default-profile && printf 'coding-images-qemu-rust\n' > /etc/dev-env/default-profile
