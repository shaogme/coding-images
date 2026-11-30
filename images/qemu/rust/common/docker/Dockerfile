# syntax=docker/dockerfile:1.7
ARG RUNTIME_PARENT_IMAGE=ghcr.io/shaogme/coding-images/qemu-common:latest

FROM ${RUNTIME_PARENT_IMAGE} AS runtime

WORKDIR /workspace

COPY .build-tooling /tmp/coding-tooling

RUN set -eu; \
    nix profile add \
        nixpkgs#openssl \
        nixpkgs#valgrind \
        nixpkgs#gdb \
        nixpkgs#lldb \
        nixpkgs#llvmPackages.llvm \
        nixpkgs#perf \
        nixpkgs#elfutils; \
    toolchains="$(nix build --impure --no-link --print-out-paths --file /tmp/coding-tooling/rust.nix -A toolchains)"; \
    cargo_binstall="$(nix build --impure --no-link --print-out-paths --file /tmp/coding-tooling/rust.nix -A cargoBinstall)"; \
    sccache="$(nix build --impure --no-link --print-out-paths --file /tmp/coding-tooling/rust.nix -A sccache)"; \
    nix profile add "$toolchains" "$cargo_binstall" "$sccache"; \
    export BINSTALL_NO_CONFIRM=true BINSTALL_DISABLE_TELEMETRY=true; \
    cargo_crates="$(jq -r '.tools | to_entries[] | select(.value.provider == "cargo-binstall") | "\(.value.crate)@\(.value.version)"' /tmp/coding-tooling/rust-tools.lock.json)"; \
    printf '%s\n' "$cargo_crates" | while IFS= read -r crate; do \
        cargo-binstall --strategies crate-meta-data,quick-install --root /usr/local "$crate"; \
    done; \
    stable="$(jq -r '.toolchains.stable.version' /tmp/coding-tooling/rust-tools.lock.json)"; \
    rustc --version | grep -F "$stable"; \
    cargo +nightly --version | grep -i nightly; \
    cargo-binstall -V | grep -F "$(jq -r '.tools["cargo-binstall"].version' /tmp/coding-tooling/rust-tools.lock.json)"; \
    sccache --version | grep -F "$(jq -r '.tools.sccache.version' /tmp/coding-tooling/rust-tools.lock.json)"; \
    jq -r '.tools | to_entries[] | select(.value.provider == "cargo-binstall") | [.key, .value.version, (.value.commands | join(","))] | @tsv' /tmp/coding-tooling/rust-tools.lock.json | \
    while IFS="$(printf '\t')" read -r name version commands; do \
        IFS=,; \
        for command in $commands; do \
            "$command" --version | grep -F "$version"; \
        done; \
        unset IFS; \
    done

COPY .config/dev-env.toml /etc/dev-env/profiles.d/40-coding-images-qemu-rust.toml
RUN rm -f /etc/dev-env/default-profile && printf 'coding-images-qemu-rust\n' > /etc/dev-env/default-profile
