#!/usr/bin/env bash
set -Eeuo pipefail

if [[ $# -ne 1 ]]; then
    echo "usage: $0 <tool-lock-key>" >&2
    exit 2
fi

tool="$1"
lock_file="${RUST_TOOLS_LOCK:-/tmp/coding-tooling/rust-tools.lock.json}"
case "$(uname -m)" in
    x86_64|amd64) platform=linux-amd64 ;;
    aarch64|arm64) platform=linux-arm64 ;;
    *) echo "Unsupported artifact architecture: $(uname -m)" >&2; exit 2 ;;
esac

metadata="$(jq -ce --arg tool "$tool" --arg platform "$platform" \
    '.tools[$tool] | select(.provider == "github-release") | .artifacts[$platform]' \
    "$lock_file")"
url="$(jq -er '.url' <<<"$metadata")"
sha256="$(jq -er '.sha256' <<<"$metadata")"
archive_format="$(jq -er '.archive' <<<"$metadata")"
commands="$(jq -er '.binaries[]' <<<"$metadata")"

work_dir="$(mktemp -d)"
trap 'rm -rf "$work_dir"' EXIT
archive="$work_dir/artifact"
curl --fail --location --silent --show-error "$url" --output "$archive"
printf '%s  %s\n' "$sha256" "$archive" | sha256sum --check --status
mkdir "$work_dir/unpacked"
case "$archive_format" in
    tar.gz) tar -xzf "$archive" -C "$work_dir/unpacked" ;;
    tar.xz) tar -xJf "$archive" -C "$work_dir/unpacked" ;;
    *) echo "Unsupported artifact archive format: $archive_format" >&2; exit 2 ;;
esac

install_dir="${RUST_TOOLS_INSTALL_DIR:-/usr/local/bin}"
mkdir -p "$install_dir"
while IFS= read -r command; do
    binary="$(find "$work_dir/unpacked" -type f -name "$command" -perm /111 -print -quit)"
    if [[ -z "$binary" ]]; then
        echo "${tool} artifact does not contain executable ${command}" >&2
        exit 1
    fi
    install -m 0755 "$binary" "$install_dir/$command"
done <<<"$commands"
