# syntax=docker/dockerfile:1.7
ARG RUNTIME_PARENT_IMAGE=ghcr.io/shaogme/coding-images/qemu-common:latest

FROM ${RUNTIME_PARENT_IMAGE} AS runtime

WORKDIR /workspace

COPY .build-tooling /tmp/coding-tooling

RUN set -eu; \
    check_version() { \
        program="$1"; expected="$2"; shift 2; \
        output="$("$@")" || { status=$?; printf 'Version probe for %s failed with status %s\n' "$program" "$status" >&2; return "$status"; }; \
        actual="$(printf '%s\n' "$output" | grep -Eo '(^|[^[:alnum:].])v?[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?([^[:alnum:].]|$)' | head -n 1 | sed -E 's/^[^0-9]*//; s/[^0-9A-Za-z.+-]*$//')"; \
        if [ "$actual" != "$expected" ]; then \
            printf 'Version mismatch for %s: expected %s, got %s\n' "$program" "$expected" "${actual:-unrecognized}" >&2; \
            return 1; \
        fi; \
    }; \
    check_nightly_date() { \
        expected_date="$1"; output="$(cargo +nightly --version)"; \
        case "$output" in *nightly*) : ;; *) printf 'Expected nightly Cargo, got: %s\n' "$output" >&2; return 1 ;; esac; \
        if ! printf '%s\n' "$output" | grep -Eq "(^|[^0-9])${expected_date}([^0-9]|$)"; then \
            printf 'Expected nightly date %s, got: %s\n' "$expected_date" "$output" >&2; \
            return 1; \
        fi; \
    }; \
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
    check_version rustc "$stable" rustc --version; \
    nightly_date="$(jq -r '.toolchains.nightly.version | sub("^nightly-"; "")' /tmp/coding-tooling/rust-tools.lock.json)"; \
    check_nightly_date "$nightly_date"; \
    check_version cargo-binstall "$(jq -r '.tools["cargo-binstall"].version' /tmp/coding-tooling/rust-tools.lock.json)" cargo-binstall -V; \
    jq -r '.tools | to_entries[] | select(.value.provider == "cargo-binstall" and (.key != "wasm-pack" and .key != "wasm-bindgen-cli" and .key != "wasmi_cli" and .key != "cross" and .key != "cargo-zigbuild")) | [.key, .value.version, (.value.commands | join(","))] | @tsv' /tmp/coding-tooling/rust-tools.lock.json | \
    while IFS="$(printf '\t')" read -r name version commands; do \
        IFS=,; \
        case "$name" in \
            cargo-edit) \
                check_version "$name" "$version" cargo upgrade --version; \
                for command in $commands; do command -v "$command" >/dev/null; done ;; \
            cargo-bloat) \
                check_version "$name" "$version" cargo bloat --version; \
                command -v cargo-bloat >/dev/null ;; \
            *) \
                for command in $commands; do \
                    check_version "$command" "$version" "$command" --version; \
                done ;; \
        esac; \
        unset IFS; \
    done

COPY .config/dev-env.toml /etc/dev-env/profiles.d/40-coding-images-qemu-rust.toml
RUN rm -f /etc/dev-env/default-profile && printf 'coding-images-qemu-rust\n' > /etc/dev-env/default-profile
