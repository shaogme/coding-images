#!/usr/bin/env python3
"""Refresh Rust tool versions, pinned release artifacts, and Rust source pins."""

import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parent.parent
LOCK_PATH = ROOT / "tooling/rust-tools.lock.json"
SOURCES_PATH = ROOT / "images/rust/npins/sources.json"
NPINS_DIR = ROOT / "images/rust/npins"
SEMVER = re.compile(r"^(\d+)\.(\d+)\.(\d+)$")
STABLE_RUST_VERSION = re.compile(r"^(\d+\.\d+\.\d+)(?:\s+\([^()]*\))?$")


def fail(message: str) -> None:
    print(f"Rust lock updater: {message}", file=sys.stderr)
    raise SystemExit(1)


def curl(url: str, *, json_output: bool = True) -> object:
    command = ["curl", "--fail", "--location", "--silent", "--show-error"]
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if "api.github.com/" in url:
        command += ["--header", "Accept: application/vnd.github+json", "--header", "User-Agent: coding-images-lock-updater"]
        if token:
            command += ["--header", f"Authorization: Bearer {token}"]
    elif "crates.io/api/" in url:
        command += ["--header", "User-Agent: coding-images-lock-updater (https://github.com/shaogme/coding-images)"]
    result = subprocess.run(command + [url], check=True, capture_output=True, text=not json_output)
    if not json_output:
        return result.stdout
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError as error:
        fail(f"invalid JSON from {url}: {error}")


def semver_key(version: str) -> tuple[int, int, int] | None:
    match = SEMVER.fullmatch(version)
    if not match:
        return None
    return tuple(int(part) for part in match.groups())


def stable_rust_version(channel_version: str) -> str:
    match = STABLE_RUST_VERSION.fullmatch(channel_version)
    if not match or semver_key(match.group(1)) is None:
        fail(f"invalid stable Rust version from channel metadata: {channel_version!r}")
    return match.group(1)


def latest_crate_version(crate: str) -> str:
    response = curl(f"https://crates.io/api/v1/crates/{crate}")
    versions = response.get("versions", [])
    stable = [version["num"] for version in versions if not version.get("yanked") and semver_key(version["num"]) is not None]
    if not stable:
        fail(f"no stable semver release found for crate {crate}")
    return max(stable, key=semver_key)


def latest_release(repository: str) -> dict:
    release = curl(f"https://api.github.com/repos/{repository}/releases/latest")
    if not isinstance(release, dict) or not release.get("tag_name"):
        fail(f"no latest GitHub release found for {repository}")
    return release


def version_from_tag(tag: str) -> str:
    version = tag[1:] if tag.startswith("v") else tag
    if semver_key(version) is None:
        fail(f"release tag is not an exact stable semver: {tag}")
    return version


def update_github_artifacts(name: str, tool: dict) -> bool:
    release = latest_release(tool["artifactRepository"])
    tag = release["tag_name"]
    version = version_from_tag(tag)
    assets = {asset["name"]: asset for asset in release.get("assets", [])}
    changed = tool.get("version") != version or tool.get("releaseTag") != tag
    tool["version"] = version
    tool["releaseTag"] = tag
    for platform, artifact in tool["artifacts"].items():
        asset_name = artifact["asset"].format(tag=tag, version=version)
        asset = assets.get(asset_name)
        if asset is None:
            fail(f"{name} {tag} release is missing {asset_name}")
        digest = asset.get("digest", "")
        if not digest.startswith("sha256:"):
            fail(f"{name} release asset has no GitHub SHA-256 digest: {asset_name}")
        url = asset.get("browser_download_url")
        if not url:
            fail(f"{name} release asset has no download URL: {asset_name}")
        sha256 = digest.removeprefix("sha256:")
        changed |= artifact.get("url") != url or artifact.get("sha256") != sha256
        artifact["url"] = url
        artifact["sha256"] = sha256
    return changed


def refresh_source_pin(name: str, tool: dict, pins: dict) -> bool:
    source_name = tool["sourcePin"]
    pin = pins.get(source_name)
    if pin is None:
        fail(f"missing npins source for {name}: {source_name}")
    repository = tool.get("repository")
    if not repository:
        repo = pin.get("repository", {})
        if repo.get("type") != "GitHub":
            fail(f"{name} source is not a GitHub repository")
        repository = f"{repo['owner']}/{repo['repo']}"
        tool["repository"] = repository
    release = latest_release(repository)
    tag = release["tag_name"]
    version = version_from_tag(tag)
    changed = tool.get("version") != version or tool.get("sourceRef") != tag
    if changed:
        owner, repo = repository.split("/", 1)
        subprocess.run(
            ["npins", "-d", str(NPINS_DIR), "add", "github", "--at", tag, owner, repo],
            check=True,
            cwd=ROOT,
        )
        tool["version"] = version
        tool["sourceRef"] = tag
    return changed


def update_rust_channels(toolchains: dict) -> bool:
    changed = False
    stable_text = curl("https://static.rust-lang.org/dist/channel-rust-stable.toml", json_output=False)
    nightly_text = curl("https://static.rust-lang.org/dist/channel-rust-nightly.toml", json_output=False)
    stable = tomllib.loads(stable_text)
    nightly = tomllib.loads(nightly_text)
    stable_version = stable_rust_version(stable["pkg"]["rust"]["version"])
    nightly_date = nightly["date"]
    expected_nightly = f"nightly-{nightly_date}"
    changed |= toolchains["stable"].get("version") != stable_version
    changed |= toolchains["nightly"].get("version") != expected_nightly
    toolchains["stable"]["version"] = stable_version
    toolchains["nightly"]["version"] = expected_nightly
    return changed


def main() -> None:
    lock = json.loads(LOCK_PATH.read_text(encoding="utf-8"))
    sources = json.loads(SOURCES_PATH.read_text(encoding="utf-8"))
    pins = sources.get("pins", {})
    changed = False

    subprocess.run(["npins", "-d", str(NPINS_DIR), "update", "rust-overlay"], check=True, cwd=ROOT)
    changed |= update_rust_channels(lock["toolchains"])

    for name, tool in lock["tools"].items():
        provider = tool.get("provider")
        if provider == "nix-source":
            changed |= refresh_source_pin(name, tool, pins)
        elif provider == "github-release":
            changed |= update_github_artifacts(name, tool)
        elif provider == "cargo-binstall":
            latest = latest_crate_version(tool["crate"])
            changed |= tool.get("version") != latest
            tool["version"] = latest

    updated_sources = json.loads(SOURCES_PATH.read_text(encoding="utf-8"))
    updated_pins = updated_sources.get("pins", {})
    for channel in lock["toolchains"].values():
        revision = updated_pins["rust-overlay"]["revision"]
        changed |= channel.get("sourceRevision") != revision
        channel["sourceRevision"] = revision
    for tool in lock["tools"].values():
        if tool.get("provider") == "nix-source":
            revision = updated_pins[tool["sourcePin"]]["revision"]
            changed |= tool.get("sourceRevision") != revision
            tool["sourceRevision"] = revision

    if changed:
        LOCK_PATH.write_text(json.dumps(lock, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print("Updated tooling/rust-tools.lock.json and the corresponding npins sources.")
    else:
        print("Rust tool and source locks are already current.")


if __name__ == "__main__":
    main()
