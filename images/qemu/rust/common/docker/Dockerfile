# syntax=docker/dockerfile:1.7
ARG RUNTIME_PARENT_IMAGE=ghcr.io/shaogme/coding-images/qemu-common:latest

FROM ${RUNTIME_PARENT_IMAGE} AS runtime

WORKDIR /workspace

COPY .build-tooling /tmp/coding-tooling

RUN nix profile add \
        nixpkgs#openssl \
        nixpkgs#valgrind \
        nixpkgs#gdb \
        nixpkgs#lldb \
        nixpkgs#llvmPackages.llvm \
        nixpkgs#perf \
        nixpkgs#elfutils

RUN /tmp/coding-tooling/rust-tool install \
      --config /tmp/coding-tooling/rust-tools.toml \
      --lock /tmp/coding-tooling/rust-tools.lock.json \
      --profile qemu-rust-common \
      --prefix /usr/local \
      --rustup-home /data/rustup \
 && /tmp/coding-tooling/rust-tool verify \
      --config /tmp/coding-tooling/rust-tools.toml \
      --lock /tmp/coding-tooling/rust-tools.lock.json \
      --profile qemu-rust-common \
      --prefix /usr/local \
      --rustup-home /data/rustup

COPY .config/dev-env.toml /etc/dev-env/profiles.d/40-coding-images-qemu-rust.toml
RUN rm -f /etc/dev-env/default-profile && printf 'coding-images-qemu-rust\n' > /etc/dev-env/default-profile
