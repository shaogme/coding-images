#!/usr/bin/env bash
set -Eeuo pipefail

if [[ $# -ne 2 ]]; then
    echo "usage: $0 <build-target> <required-command>" >&2
    exit 2
fi

target="$1"
required_command="$2"
repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
repo_prefix="${REPO_PREFIX:-ghcr.io/shaogme/coding-images}"
image="${repo_prefix}/${target}:latest"
container="coding-images-test-${target//\//-}-$$"
engine_container="coding-images-engine-${target//\//-}-$$"
engine_image="ghcr.io/shaogme/nixos-dockers/podman:${NIXOS_DOCKERS_VERSION:-latest}"
socket_volume="coding-images-test-socket-${target//\//-}-$$"
data_volume="coding-images-test-data-${target//\//-}-$$"
compose_file="$repo_root/images/podman/docker-compose.yml"
compose_project="coding-images-podman-compose-$$"
compose_command=()

compose() {
    "${compose_command[@]}" \
        --project-name "$compose_project" \
        --file "$compose_file" \
        "$@"
}

cleanup() {
    local status=$?
    docker rm -f "$container" >/dev/null 2>&1 || true
    docker rm -f "$engine_container" >/dev/null 2>&1 || true
    docker volume rm -f "$socket_volume" "$data_volume" >/dev/null 2>&1 || true
    exit "$status"
}
trap cleanup EXIT

command -v docker >/dev/null
command -v bash >/dev/null

docker_run() {
    docker run --pull=never "$@"
}

if [[ "${REUSE_IMAGE:-0}" == 1 ]]; then
    echo "==> reusing local image ${image}"
    docker image inspect "$image" >/dev/null 2>&1 || {
        echo "local image not found: ${image}; build it with scripts/build_local.sh ${target}" >&2
        exit 1
    }
else
    echo "==> building ${image} and its local ancestors"
    (
        cd "$repo_root"
        REPO_PREFIX="$repo_prefix" "$repo_root/scripts/build_local.sh" "$target"
    )
fi

echo "==> checking Docker metadata"
entrypoint="$(docker image inspect --format '{{json .Config.Entrypoint}}' "$image")"
[[ "$entrypoint" == '["/usr/bin/container-init","run","--"]' ]] || {
    echo "unexpected entrypoint for ${image}: ${entrypoint}" >&2
    exit 1
}

docker_run --rm --entrypoint /bin/sh "$image" -c '
    test ! -e /bin/entrypoint.sh
    test -x /usr/bin/container-init
    test -x /usr/bin/dev-env
    test "$PWD" = /workspace
'

echo "==> checking the image tool through the default handoff"
tool_environment=()
if [[ "$target" == podman ]]; then
    # The remote CLI only needs a valid remote transport to report its version;
    # no engine is started by this smoke test.
    tool_environment+=(
        --env CONTAINER_HOST=ssh://test@localhost
        --env DOCKER_HOST=ssh://test@localhost
    )
fi
tool_output="$(docker_run --rm \
        --env RUN_AS_ROOT=1 \
        "${tool_environment[@]}" \
        "$image" /bin/sh -c "command -v ${required_command} && ${required_command} --version" 2>&1)" || {
    echo "$tool_output" >&2
    exit 1
}
grep -F "$required_command" <<<"$tool_output"

if [[ "$target" == common ]]; then
    echo "==> checking common Nix profile tools and excluded CLIs"
    docker_run --rm --env RUN_AS_ROOT=1 "$image" /bin/sh -c '
        for tool in python node pnpm yarn jq rg gh; do
            command -v "$tool" >/dev/null || exit 1
        done
        for tool in codex claude opencode agy devbox mise rustc rustup npins; do
            if command -v "$tool" >/dev/null 2>&1; then
                echo "unexpected preinstalled command: $tool" >&2
                exit 1
            fi
        done
    '
fi

echo "==> checking the resolved environment and bootstrap plan"
plan="$(docker_run --rm --entrypoint /usr/bin/container-init "$image" plan --json)"
grep -Fq '"actions"' <<<"$plan"
grep -Fq '"handoff"' <<<"$plan"
environment="$(docker_run --rm --entrypoint /usr/bin/container-init "$image" run -- /usr/bin/dev-env print --format json)"
grep -Fq '"PATH"' <<<"$environment"
grep -Fq '"NIX_PATH"' <<<"$environment"

if [[ "$target" == rust-common ]]; then
    grep -Fq '"RUSTC_WRAPPER"' <<<"$environment"
    if grep -Fq '"CARGO_INCREMENTAL"' <<<"$environment"; then
        echo "CARGO_INCREMENTAL must be unset while sccache is enabled" >&2
        exit 1
    fi
    grep -Fq '"CARGO_TARGET_DIR"' <<<"$environment"
    grep -Fq '"CARGO_HOME":"/data/cargo"' <<<"$environment"
    grep -Fq '"RUSTUP_HOME":"/data/rustup"' <<<"$environment"
    grep -Fq '"SCCACHE_DIR"' <<<"$environment"
    docker_run --rm --env RUN_AS_ROOT=1 "$image" /bin/sh -c '
        cargo +nightly --version | grep -i nightly
        for tool in cargo-binstall sccache cargo-expand cargo-nextest cargo-deny; do
            command -v "$tool" >/dev/null || exit 1
        done
        test "$RUSTUP_HOME" = /data/rustup
        test "$CARGO_HOME" = /data/cargo
        test "$RUSTUP_HOME" != "$CARGO_HOME"
        rustup --version
        host="$(rustc -vV | while read key value; do if [ "$key" = host: ]; then printf "%s\n" "$value"; fi; done)"
        toolchain_list="$(rustup toolchain list 2>&1)"
        printf "%s\n" "$toolchain_list"
        case "$toolchain_list" in
            *"auto-installed"*|*"syncing channel updates"*|*"downloading"*)
                echo "rustup toolchain list unexpectedly resolved or downloaded a toolchain" >&2
                exit 1
                ;;
        esac
        printf "%s\n" "$toolchain_list" | grep -E "^stable-${host}([[:space:]]|$)"
        printf "%s\n" "$toolchain_list" | grep -E "^nightly-${host}([[:space:]]|$)"
        rustup run stable rustc --version | grep -F "$(rustc +stable --version)"
        rustc +stable --version | grep -v nightly
        rustup component list --installed --toolchain stable | grep -F rustfmt
        rustup component list --installed --toolchain nightly | grep -F miri
        if cargo-miri --version; then
            echo "default stable selection must not find nightly Miri" >&2
            exit 1
        fi
        rustup run nightly cargo-miri --version
        rustup target list --installed --toolchain stable
        rustup target list --installed --toolchain nightly
        isolated_cargo_home="$(mktemp -d)"
        if CARGO_HOME="$isolated_cargo_home" cargo miri --version; then
            echo "default stable selection must not find nightly Miri" >&2
            exit 1
        fi
        CARGO_HOME="$isolated_cargo_home" cargo +nightly miri --version
        if CARGO_HOME="$isolated_cargo_home" RUSTUP_TOOLCHAIN=stable cargo miri --version; then
            echo "explicit stable selection must not fall back to nightly Miri" >&2
            exit 1
        fi
        rm -rf "$isolated_cargo_home"
    '

    echo "==> checking Compose-compatible sccache disable inputs"
    disabled_environment="$(docker_run --rm \
        --env SCCACHE_DISABLE=1 \
        --env ENABLE_SCCACHE=1 \
        --entrypoint /usr/bin/container-init \
        "$image" run -- /usr/bin/dev-env print --format json)"
    if grep -Fq '"RUSTC_WRAPPER"' <<<"$disabled_environment"; then
        echo "RUSTC_WRAPPER must be unset when SCCACHE_DISABLE=1" >&2
        exit 1
    fi

    legacy_disabled_environment="$(docker_run --rm \
        --env ENABLE_SCCACHE=0 \
        --entrypoint /usr/bin/container-init \
        "$image" run -- /usr/bin/dev-env print --format json)"
    if grep -Fq '"RUSTC_WRAPPER"' <<<"$legacy_disabled_environment"; then
        echo "RUSTC_WRAPPER must be unset when ENABLE_SCCACHE=0" >&2
        exit 1
    fi

    overridden_environment="$(docker_run --rm \
        --env CARGO_INCREMENTAL=1 \
        --env CARGO_TARGET_DIR=/tmp/rust-target \
        --env SCCACHE_DIR=/tmp/sccache \
        --env SCCACHE_DISABLE=1 \
        --entrypoint /usr/bin/container-init \
        "$image" run -- /usr/bin/dev-env print --format json)"
    grep -Fq '"CARGO_INCREMENTAL":"1"' <<<"$overridden_environment"
    grep -Fq '"CARGO_TARGET_DIR":"/tmp/rust-target"' <<<"$overridden_environment"
    grep -Fq '"SCCACHE_DIR":"/tmp/sccache"' <<<"$overridden_environment"
fi

if [[ "$target" == rust-wasm ]]; then
    docker_run --rm --env RUN_AS_ROOT=1 "$image" /bin/sh -c '
        target_libdir="$(rustc --print target-libdir --target wasm32-unknown-unknown)"
        test -d "$target_libdir"
        for tool in wasm-pack wasm-bindgen wasm-bindgen-test-runner wasmi; do
            command -v "$tool" >/dev/null || exit 1
        done
    '
fi

profile=""
case "$target" in
    rust-common) profile=rust-common ;;
    rust-wasm) profile=rust-wasm ;;
    rust-cross) profile=rust-cross ;;
    qemu-rust-common) profile=qemu-rust-common ;;
    qemu-rust-cross) profile=qemu-rust-cross ;;
esac
if [[ -n "$profile" ]]; then
    docker_run --rm --env RUN_AS_ROOT=1 "$image" /bin/sh -c \
        "/tmp/coding-tooling/rust-tool verify --config /tmp/coding-tooling/rust-tools.toml --lock /tmp/coding-tooling/rust-tools.lock.json --profile $profile --prefix /usr/local --rustup-home /data/rustup"
    docker_run --rm --env RUN_AS_ROOT=1 "$image" /bin/sh -c '
        case "$(uname -m)" in
            x86_64) host=x86_64-unknown-linux-gnu ;;
            aarch64) host=aarch64-unknown-linux-gnu ;;
            *) exit 1 ;;
        esac
        test "$RUSTUP_HOME" = /data/rustup
        test "$CARGO_HOME" = /data/cargo
        test "$RUSTUP_HOME" != "$CARGO_HOME"
        rustup toolchain list | grep -F "stable-$host"
        rustup toolchain list | grep -F "nightly-$host"
        rustup run stable rustc --version
        cargo +nightly --version | grep -i nightly
    '
fi

if [[ "$target" == rust-common || "$target" == qemu-rust-common ]]; then
    docker_run --rm --env RUN_AS_ROOT=1 "$image" /bin/sh -c '
        target_libdir="$(rustc --print target-libdir --target wasm32-unknown-unknown)"
        test ! -e "$target_libdir"
    '
fi

if [[ "$target" == rust-cross || "$target" == qemu-rust-cross ]]; then
    cross_environment="$environment"
    grep -Fq '"CROSS_CONTAINER_ENGINE":"podman"' <<<"$cross_environment"
    docker_run --rm --env RUN_AS_ROOT=1 "$image" /bin/sh -c 'command -v cross cargo-zigbuild zig >/dev/null'
fi

echo "==> checking non-root identity handoff"
docker_run --rm "$image" /bin/sh -c '
    test "$HOME" = /home/dev
    test "$USER" = dev
    test "$LOGNAME" = dev
    test "$(id -u)" = 1000
    test "$(id -g)" = 1000
    test "$(stat -c %u:%g /home/dev)" = "1000:1000"
    test "$(stat -c %U /home/dev)" = dev
    for directory in .config .local .cache .cargo; do
        test "$(stat -c %a "/home/dev/$directory")" = 700
        test "$(stat -c %u:%g "/home/dev/$directory")" = "1000:1000"
    done
    test "$(readlink /home/dev/.codex)" = /data/coding-config/codex
    test "$(readlink /home/dev/.config/opencode)" = /data/coding-config/opencode
'

if [[ -n "$profile" ]]; then
    docker_run --rm "$image" /bin/sh -c '
        test "$RUSTUP_HOME" = /data/rustup
        test -r "$RUSTUP_HOME"
        test ! -w "$RUSTUP_HOME"
    '
fi

echo "==> checking root identity handoff"
docker_run --rm --env RUN_AS_ROOT=1 "$image" /bin/sh -c '
    test "$HOME" = /root
    test "$USER" = root
    test "$(id -u)" = 0
    test "$(id -g)" = 0
    test "$(stat -c %u:%g /root)" = "0:0"
    test "$(stat -c %U /root)" = root
    test "$(stat -c %a /root)" = 700
    for directory in .config .local .cache .cargo; do
        test "$(stat -c %a "/root/$directory")" = 700
        test "$(stat -c %u:%g "/root/$directory")" = "0:0"
    done
    test "$(readlink /root/.codex)" = /data/coding-config/codex
    test "$(readlink /root/.config/opencode)" = /data/coding-config/opencode
'

if [[ -n "$profile" ]]; then
    docker_run --rm --env RUN_AS_ROOT=1 "$image" /bin/sh -c '
        test "$RUSTUP_HOME" = /data/rustup
        test -r "$RUSTUP_HOME"
        test -w "$RUSTUP_HOME"
    '
fi

echo "==> checking deployment and docker exec"
docker_run --detach --name "$container" --env RUN_AS_ROOT=1 "$image" /bin/sh -c 'sleep 300' >/dev/null
doctor_output="$(docker exec "$container" /usr/bin/dev-env doctor --json)"
grep -Fq '"ok": true' <<<"$doctor_output"
docker exec "$container" /usr/bin/dev-env exec -- /bin/bash -lc 'test -n "$PATH" && test -n "$NIX_PATH"' >/dev/null
docker exec "$container" /bin/sh -c 'test "$(stat -c %u:%g /root)" = "0:0" && test "$(stat -c %U /root)" = root' >/dev/null

echo "Docker test passed: ${image}"
