# syntax=docker/dockerfile:1.7
ARG RUNTIME_PARENT_IMAGE=ghcr.io/shaogme/coding-images/qemu-rust-common:latest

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
    cargo_binstall="$(command -v cargo-binstall)"; \
    nix profile add nixpkgs#zig; \
    export BINSTALL_NO_CONFIRM=true BINSTALL_DISABLE_TELEMETRY=true; \
    jq -r '.tools | to_entries[] | select(.key == "cross" or .key == "cargo-zigbuild") | [.value.crate, .value.version] | @tsv' /tmp/coding-tooling/rust-tools.lock.json | \
    while IFS="$(printf '\t')" read -r crate version; do \
        "$cargo_binstall" --strategies crate-meta-data,quick-install --root /usr/local "$crate@$version" </dev/null; \
    done; \
    jq -r '.tools | to_entries[] | select(.key == "cross" or .key == "cargo-zigbuild") | [.key, .value.version, (.value.commands | join(","))] | @tsv' /tmp/coding-tooling/rust-tools.lock.json | \
    while IFS="$(printf '\t')" read -r name version commands; do \
        IFS=,; \
        for command in $commands; do \
            check_version "$command" "$version" "$command" --version; \
        done; \
        unset IFS; \
    done

COPY .config/dev-env.toml /etc/dev-env/profiles.d/50-coding-images-qemu-rust-cross.toml
RUN rm -f /etc/dev-env/default-profile && printf 'coding-images-qemu-rust-cross\n' > /etc/dev-env/default-profile
