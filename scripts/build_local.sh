#!/usr/bin/env bash
set -Eeuo pipefail

REPO_PREFIX="${REPO_PREFIX:-ghcr.io/shaogme/coding-images}"
BASE_PARENT_IMAGE_OVERRIDE="${BASE_PARENT_IMAGE_OVERRIDE:-}"
NIXOS_DOCKERS_VERSION="${NIXOS_DOCKERS_VERSION:-latest}"
TARGET="${1:-all}"
BUILD_ENGINE="${BUILD_ENGINE:-docker}"

if ! command -v "$BUILD_ENGINE" >/dev/null 2>&1; then
    echo "Build engine not found: ${BUILD_ENGINE}" >&2
    exit 127
fi

case "$(uname -m)" in
    x86_64|amd64) ARCH=amd64; PLATFORM=linux/amd64 ;;
    aarch64|arm64) ARCH=arm64; PLATFORM=linux/arm64 ;;
    *) echo "Unsupported host architecture: $(uname -m)" >&2; exit 2 ;;
esac

declare -A BUILT_TARGETS=()
declare -A RUNTIME_TAGS=()

echo "========================================================"
echo "  Building Coding Images (Target: ${TARGET})"
echo "  Image Prefix: ${REPO_PREFIX}"
echo "  Architecture: ${ARCH} (${PLATFORM})"
echo "  NixOS Docker version: ${NIXOS_DOCKERS_VERSION}"
echo "========================================================"

ensure_base_tag() {
    local base_tag="local/coding-images/base:${ARCH}"
    if ! "$BUILD_ENGINE" image inspect "$base_tag" >/dev/null 2>&1; then
        local base_parent="${BASE_PARENT_IMAGE_OVERRIDE:-ghcr.io/shaogme/nixos-dockers/base:${NIXOS_DOCKERS_VERSION}}"
        if [[ -z "$BASE_PARENT_IMAGE_OVERRIDE" ]] || ! "$BUILD_ENGINE" image inspect "$base_parent" >/dev/null 2>&1; then
            "$BUILD_ENGINE" pull --platform "$PLATFORM" "$base_parent"
        fi
        "$BUILD_ENGINE" tag "$base_parent" "$base_tag"
    fi
}

stage_rust_tooling() {
    local context="$1"
    local staging="$2/.build-tooling"
    mkdir -p "$staging/npins"
    cp tooling/rust-tools.lock.json "$staging/rust-tools.lock.json"
    cp images/rust/tooling/rust.nix "$staging/rust.nix"
    cp images/rust/tooling/install-artifact.sh "$staging/install-artifact.sh"
    cp images/rust/npins/default.nix images/rust/npins/sources.json "$staging/npins/"
    echo "==> staged shared Rust tool lock and npins source set for ${context}"
}

build_image() {
    local image_name="$1" dockerfile="$2" context="$3" runtime_parent="$4"
    local runtime_tag="${REPO_PREFIX}/${image_name}:latest"
    local staged_context
    staged_context="$(mktemp -d "${TMPDIR:-/tmp}/coding-images-${image_name}.XXXXXX")"
    dockerfile="$(realpath "$dockerfile")"
    python3 - "$context" "$staged_context" <<'PY'
from pathlib import Path
import shutil
import sys

source = Path(sys.argv[1])
destination = Path(sys.argv[2])
shutil.copytree(source, destination, dirs_exist_ok=True, symlinks=True)
PY
    if [[ "$image_name" == rust-* || "$image_name" == qemu-rust-* ]]; then
        stage_rust_tooling "$context" "$staged_context"
    fi
    echo "==> ${image_name}: runtime"
    if ! "$BUILD_ENGINE" build \
        --platform "$PLATFORM" \
        --target runtime \
        --tag "$runtime_tag" \
        --file "$dockerfile" \
        --build-arg "NIXOS_DOCKERS_VERSION=${NIXOS_DOCKERS_VERSION}" \
        --build-arg "RUNTIME_PARENT_IMAGE=${runtime_parent}" \
        "$staged_context"; then
        python3 - "$staged_context" <<'PY'
from pathlib import Path
import shutil
import sys

shutil.rmtree(Path(sys.argv[1]))
PY
        return 1
    fi
    python3 - "$staged_context" <<'PY'
from pathlib import Path
import shutil
import sys

shutil.rmtree(Path(sys.argv[1]))
PY
    RUNTIME_TAGS["$image_name"]="$runtime_tag"
}

build_target() {
    local target="$1"
    [[ "${BUILT_TARGETS[$target]:-}" == 1 ]] && return

    case "$target" in
        common)
            ensure_base_tag
            build_image common images/common/docker/Dockerfile images/common \
                "local/coding-images/base:${ARCH}"
            ;;
        podman)
            build_target common
            build_image podman images/podman/docker/Dockerfile images/podman \
                "${RUNTIME_TAGS[common]}"
            ;;
        npins-common)
            build_target common
            build_image npins-common images/npins/common/docker/Dockerfile images/npins/common \
                "${RUNTIME_TAGS[common]}"
            ;;
        rust-common)
            build_target podman
            build_image rust-common images/rust/common/docker/Dockerfile images/rust/common \
                "${RUNTIME_TAGS[podman]}"
            ;;
        qemu-common)
            build_target podman
            build_image qemu-common images/qemu/common/docker/Dockerfile images/qemu/common \
                "${RUNTIME_TAGS[podman]}"
            ;;
        npins-rust)
            build_target rust-common
            build_image npins-rust images/npins/rust/docker/Dockerfile images/npins/rust \
                "${RUNTIME_TAGS[rust-common]}"
            ;;
        rust-wasm)
            build_target rust-common
            build_image rust-wasm images/rust/wasm/docker/Dockerfile images/rust/wasm \
                "${RUNTIME_TAGS[rust-common]}"
            ;;
        rust-cross)
            build_target rust-common
            build_image rust-cross images/rust/cross/docker/Dockerfile images/rust/cross \
                "${RUNTIME_TAGS[rust-common]}"
            ;;
        qemu-rust-common)
            build_target qemu-common
            build_image qemu-rust-common images/qemu/rust/common/docker/Dockerfile images/qemu/rust/common \
                "${RUNTIME_TAGS[qemu-common]}"
            ;;
        qemu-rust-cross)
            build_target qemu-rust-common
            build_image qemu-rust-cross images/qemu/rust/cross/docker/Dockerfile images/qemu/rust/cross \
                "${RUNTIME_TAGS[qemu-rust-common]}"
            ;;
        all)
            for image in common podman npins-common rust-common qemu-common npins-rust rust-wasm rust-cross qemu-rust-common qemu-rust-cross; do
                build_target "$image"
            done
            ;;
        *)
            echo "Unknown target: $target" >&2
            return 2
            ;;
    esac
    BUILT_TARGETS["$target"]=1
}

build_target "$TARGET"

echo ""
echo "========================================================"
echo "  Build finished successfully for: ${TARGET}"
echo "========================================================"
