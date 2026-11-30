# syntax=docker/dockerfile:1.7
ARG NIXOS_DOCKERS_VERSION=latest
ARG RUNTIME_PARENT_IMAGE=ghcr.io/shaogme/nixos-dockers/base:${NIXOS_DOCKERS_VERSION}

FROM ${RUNTIME_PARENT_IMAGE} AS runtime

WORKDIR /workspace

RUN nix profile add \
        nixpkgs#gcc \
        nixpkgs#glibc.bin \
        nixpkgs#pkg-config \
        nixpkgs#python3 \
        nixpkgs#nodejs \
        nixpkgs#pnpm \
        nixpkgs#yarn-berry \
        nixpkgs#file \
        nixpkgs#fd \
        nixpkgs#less \
        nixpkgs#wget \
        nixpkgs#zip \
        nixpkgs#unzip \
        nixpkgs#p7zip \
        nixpkgs#zstd \
        nixpkgs#perl \
        nixpkgs#perlPackages.JSON \
        nixpkgs#ruby \
        nixpkgs#iproute2 \
        nixpkgs#iputils \
        nixpkgs#dnsutils \
        nixpkgs#strace \
        nixpkgs#lsof \
        nixpkgs#vim \
        nixpkgs#nano \
        nixpkgs#ncurses \
        nixpkgs#jq \
        nixpkgs#ripgrep \
        nixpkgs#gh \
        nixpkgs#git \
        nixpkgs#curl \
        nixpkgs#bubblewrap \
        nixpkgs#rsync \
        nixpkgs#nixfmt \
        nixpkgs#direnv \
        nixpkgs#nix-direnv

COPY .config/dev-env.toml /etc/dev-env/profiles.d/20-coding-images.toml
RUN rm -f /etc/dev-env/default-profile && printf 'coding-images\n' > /etc/dev-env/default-profile
