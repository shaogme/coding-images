ARG RUNTIME_PARENT_IMAGE=ghcr.io/shaogme/coding-images/rust-common:latest
FROM ${RUNTIME_PARENT_IMAGE} AS runtime
ARG TARGETARCH

WORKDIR /workspace

# The base image's FHS library path can shadow npins' pinned dependencies.
RUN set -eu; \
    nix profile add nixpkgs#npins; \
    npins_path="$(command -v npins)"; \
    test -n "$npins_path"; \
    npins_binary="$(readlink -f "$npins_path")"; \
    test -x "$npins_binary"; \
    mkdir -p /usr/local/bin; \
    printf '#!/bin/sh\nunset LD_LIBRARY_PATH\nexec "%s" "$@"\n' \
        "$npins_binary" > /usr/local/bin/npins; \
    chmod 0755 /usr/local/bin/npins; \
    /usr/local/bin/npins --version
