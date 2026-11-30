#!/usr/bin/env python3
"""Validate the shared Rust tool version lock and its immutable dependencies."""

import json
import re
import sys
from pathlib import Path
from urllib.parse import urlparse


ROOT = Path(__file__).resolve().parent.parent
LOCK_PATH = ROOT / "tooling/rust-tools.lock.json"
SOURCES_PATH = ROOT / "images/rust/npins/sources.json"
SEMVER = re.compile(r"\d+\.\d+\.\d+\Z")
REVISION = re.compile(r"[0-9a-f]{40}\Z")
SHA256 = re.compile(r"[0-9a-f]{64}\Z")
NIGHTLY = re.compile(r"nightly-\d{4}-\d{2}-\d{2}\Z")
REQUIRED_TOOLS = {
    "cargo-binstall",
    "sccache",
    "cargo-deny",
    "cargo-nextest",
    "cargo-edit",
    "cargo-sweep",
    "cargo-geiger",
    "cargo-audit",
    "flamegraph",
    "samply",
    "cargo-show-asm",
    "cargo-expand",
    "cargo-bloat",
    "wasm-pack",
    "wasm-bindgen-cli",
    "wasmi_cli",
    "cross",
    "cargo-zigbuild",
}
PREBUILT_TOOLS = {
    "cargo-binstall": "github-release",
    "sccache": "cargo-binstall",
    "wasm-pack": "cargo-binstall",
    "wasm-bindgen-cli": "cargo-binstall",
    "wasmi_cli": "cargo-binstall",
    "cross": "cargo-binstall",
    "cargo-zigbuild": "cargo-binstall",
}
PREBUILT_CARGO_TOOLS = set(PREBUILT_TOOLS) - {"cargo-binstall"}
MUSL_TARGET_TOOLS = {"sccache", "wasm-pack", "wasm-bindgen-cli", "wasmi_cli"}
FORBIDDEN_TOOLS = {"codex", "claude-code", "opencode", "antigravity-cli", "devbox"}
FORBIDDEN_SOURCE_PINS = {
    "cargo-binstall",
    "sccache",
    "wasm-pack",
    "wasm-bindgen",
    "wasmi",
    "cross",
    "cargo-zigbuild",
}
BINARY_STRATEGIES = {"crate-meta-data", "quick-install"}


def fail(message: str) -> None:
    print(f"Rust tools lock: {message}", file=sys.stderr)
    raise SystemExit(1)


def load_json(path: Path) -> dict:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        fail(f"cannot read {path.relative_to(ROOT)}: {error}")


def validate_source(name: str, revision: str, pins: dict) -> None:
    if name not in pins:
        fail(f"missing npins source {name!r}")
    pinned_revision = pins[name].get("revision")
    if not REVISION.fullmatch(str(pinned_revision)):
        fail(f"npins source {name!r} does not use an immutable Git revision")
    if pinned_revision != revision:
        fail(f"source revision mismatch for {name!r}: lock={revision}, npins={pinned_revision}")


def validate_artifact(name: str, platform: str, artifact: dict, commands: list[str], version: str, tag: str) -> None:
    url = str(artifact.get("url", ""))
    sha256 = str(artifact.get("sha256", ""))
    if urlparse(url).scheme != "https" or urlparse(url).netloc != "github.com":
        fail(f"{name} {platform} must use an HTTPS GitHub release URL")
    if not SHA256.fullmatch(sha256):
        fail(f"{name} {platform} must declare a pinned SHA-256 digest")
    if artifact.get("archive") not in {"tar.gz", "tar.xz"}:
        fail(f"{name} {platform} uses an unsupported archive format")
    asset_commands = artifact.get("binaries")
    if not isinstance(asset_commands, list) or not asset_commands:
        fail(f"{name} {platform} must declare executable names in its archive")
    if set(asset_commands) != set(commands):
        fail(f"{name} {platform} archive binaries must match the commands declared by the tool")
    expected_asset = str(artifact.get("asset", "")).format(version=version, tag=tag)
    if Path(urlparse(url).path).name != expected_asset:
        fail(f"{name} {platform} URL does not match its expected release asset name")


def main() -> None:
    lock = load_json(LOCK_PATH)
    source_set = load_json(SOURCES_PATH)
    if lock.get("schemaVersion") != 1:
        fail("unsupported schemaVersion")
    pins = source_set.get("pins", {})
    if FORBIDDEN_SOURCE_PINS & pins.keys():
        fail(f"source-built pins remain for prebuilt tools: {', '.join(sorted(FORBIDDEN_SOURCE_PINS & pins.keys()))}")

    toolchains = lock.get("toolchains", {})
    if set(toolchains) != {"stable", "nightly"}:
        fail("toolchains must contain exactly stable and nightly")
    stable = toolchains["stable"]
    nightly = toolchains["nightly"]
    if not SEMVER.fullmatch(str(stable.get("version"))):
        fail("stable toolchain version must be an exact semver")
    if not NIGHTLY.fullmatch(str(nightly.get("version"))):
        fail("nightly toolchain version must be date pinned")
    for channel in (stable, nightly):
        if channel.get("sourcePin") != "rust-overlay":
            fail("both toolchains must use the pinned rust-overlay source")
        validate_source("rust-overlay", channel.get("sourceRevision", ""), pins)
        if not isinstance(channel.get("components"), list) or not isinstance(channel.get("targets"), list):
            fail("toolchain components and targets must be arrays")

    tools = lock.get("tools", {})
    missing = REQUIRED_TOOLS - tools.keys()
    if missing:
        fail(f"missing required tools: {', '.join(sorted(missing))}")
    if FORBIDDEN_TOOLS & tools.keys():
        fail(f"forbidden preinstalled tools are present: {', '.join(sorted(FORBIDDEN_TOOLS & tools.keys()))}")

    commands: set[str] = set()
    for name, tool in tools.items():
        version = str(tool.get("version", ""))
        if not SEMVER.fullmatch(version):
            fail(f"{name} version must be an exact semver")
        provider = tool.get("provider")
        if name in PREBUILT_TOOLS and provider != PREBUILT_TOOLS[name]:
            fail(f"{name} must use prebuilt artifacts via {PREBUILT_TOOLS[name]}")
        if provider == "nix-source":
            pin_name = tool.get("sourcePin")
            source_ref = str(tool.get("sourceRef", ""))
            revision = str(tool.get("sourceRevision", ""))
            if not source_ref or source_ref.lower() in {"latest", "stable", "nightly", "master", "main"}:
                fail(f"{name} sourceRef must identify an exact release or commit")
            validate_source(pin_name, revision, pins)
            if not tool.get("package"):
                fail(f"{name} must declare its Cargo workspace package")
        elif provider == "cargo-binstall":
            if not tool.get("crate"):
                fail(f"{name} must declare a Cargo crate name")
            if name in PREBUILT_CARGO_TOOLS:
                strategies = set(tool.get("strategies", []))
                if strategies != BINARY_STRATEGIES:
                    fail(f"{name} must restrict cargo-binstall to prebuilt artifact strategies")
            if name in MUSL_TARGET_TOOLS:
                if tool.get("targetLibc") != "musl":
                    fail(f"{name} must use the upstream musl binary target")
            if name == "wasmi_cli":
                binstall = tool.get("binstall", {})
                expected_binstall = {
                    "pkgUrl": "https://github.com/wasmi-labs/wasmi/releases/download/v{version}/wasmi-v{version}-{target-arch}-{target-libc}-full.tar.xz",
                    "pkgFmt": "txz",
                    "binDir": "wasmi-v{version}-{target-arch}-{target-libc}-full/{bin}",
                }
                if binstall != expected_binstall:
                    fail("wasmi_cli must declare the official musl release layout for cargo-binstall")
        elif provider == "github-release":
            if not tool.get("artifactRepository") or not tool.get("releaseTag"):
                fail(f"{name} must identify its exact upstream release")
            artifacts = tool.get("artifacts", {})
            if set(artifacts) != {"linux-amd64", "linux-arm64"}:
                fail(f"{name} must lock both linux-amd64 and linux-arm64 artifacts")
            for platform, artifact in artifacts.items():
                validate_artifact(
                    name, platform, artifact, tool.get("commands", []), version, str(tool["releaseTag"])
                )
        else:
            fail(f"unsupported provider for {name}: {provider!r}")
        tool_commands = tool.get("commands")
        if not isinstance(tool_commands, list) or not tool_commands:
            fail(f"{name} must declare at least one installed command")
        if name == "cargo-show-asm" and tool_commands != ["cargo-asm"]:
            fail("cargo-show-asm must declare its installed cargo-asm executable")
        for command in tool_commands:
            if command in commands:
                fail(f"duplicate command name: {command}")
            commands.add(command)

    print(f"Validated {len(tools)} locked Rust tools and {len(pins)} npins sources.")


if __name__ == "__main__":
    main()
