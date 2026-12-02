#!/usr/bin/env bash
set -Eeuo pipefail

if [[ $# -ne 1 ]]; then
    echo "usage: $0 <build-context>" >&2
    exit 2
fi

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
CONTEXT="$1"
mkdir -p "$CONTEXT"
CONTEXT="$(cd -- "$CONTEXT" && pwd)"

OUTPUT="$(nix build --impure --no-link --print-out-paths \
    --file "$ROOT/tooling/rust-tool/rust-tool.nix" rust-tool)"
STAGING="$CONTEXT/.build-tooling"
mkdir -p "$STAGING"
install -m 0755 "$OUTPUT/bin/rust-tool" "$STAGING/rust-tool"
install -m 0644 "$ROOT/tooling/rust-tools.toml" "$STAGING/rust-tools.toml"
install -m 0644 "$ROOT/tooling/rust-tools.lock.json" "$STAGING/rust-tools.lock.json"
"$STAGING/rust-tool" --config "$STAGING/rust-tools.toml" \
    --lock "$STAGING/rust-tools.lock.json" lock check
