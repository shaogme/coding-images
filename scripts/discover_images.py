#!/usr/bin/env python3
"""Discover runtime image topology and emit dependency-closure metadata."""

import argparse
import json
import os
import sys
from pathlib import Path


IMAGE_DEPENDENCY_GRAPH = {
    "common": {"stage": 0, "runtime_parent": None},
    "podman": {"stage": 1, "runtime_parent": "common"},
    "npins-common": {"stage": 1, "runtime_parent": "common"},
    "rust-common": {"stage": 2, "runtime_parent": "podman"},
    "qemu-common": {"stage": 2, "runtime_parent": "podman"},
    "npins-rust": {"stage": 3, "runtime_parent": "rust-common"},
    "rust-wasm": {"stage": 3, "runtime_parent": "rust-common"},
    "rust-cross": {"stage": 3, "runtime_parent": "rust-common"},
    "qemu-rust-common": {"stage": 3, "runtime_parent": "qemu-common"},
    "qemu-rust-cross": {"stage": 4, "runtime_parent": "qemu-rust-common"},
}


def runtime_chain(image_name: str) -> list[str]:
    """Return runtime ancestors in parent-to-child order, including image."""
    chain: list[str] = []
    current: str | None = image_name
    while current:
        chain.append(current)
        current = IMAGE_DEPENDENCY_GRAPH.get(current, {}).get("runtime_parent")
    chain.reverse()
    return chain


def get_ancestors(image_name: str) -> list[str]:
    """Return runtime ancestors in cache import order, followed by base."""
    chain = runtime_chain(image_name)
    return list(reversed(chain[:-1])) + ["base"]


def matches_target(image_name: str, rel_path: str, target: str) -> bool:
    return target in ("all", "*", "") or target in (image_name, rel_path.lower())


def discover_images(images_dir: str, target_filter: str = "all") -> list[dict]:
    images_path = Path(images_dir).resolve()
    if not images_path.is_dir():
        print(f"Error: Images directory '{images_dir}' not found.", file=sys.stderr)
        sys.exit(1)

    target = (target_filter or "all").strip().lower()
    repo_root = Path(__file__).resolve().parent.parent
    discovered: dict[str, dict] = {}
    for dockerfile in sorted(images_path.rglob("Dockerfile")):
        docker_dir = dockerfile.parent
        context_dir = docker_dir.parent if docker_dir.name == "docker" else docker_dir
        rel_path = context_dir.relative_to(images_path).as_posix()
        if rel_path == ".":
            continue
        image_name = rel_path.replace("/", "-").lower()
        if image_name in discovered:
            continue

        dep = IMAGE_DEPENDENCY_GRAPH.get(image_name, {"stage": 0, "runtime_parent": None})
        chain = runtime_chain(image_name)
        try:
            rel_context = context_dir.relative_to(repo_root).as_posix()
            rel_dockerfile = dockerfile.relative_to(repo_root).as_posix()
        except ValueError:
            rel_context = context_dir.as_posix()
            rel_dockerfile = dockerfile.as_posix()
        parent = dep["runtime_parent"]
        discovered[image_name] = {
            "image_name": image_name,
            "context": rel_context,
            "dockerfile": rel_dockerfile,
            "rel_path": rel_path,
            "stage": dep["stage"],
            "parent": parent,
            "runtime_parent": parent or "base",
            "runtime_ancestors": json.dumps(get_ancestors(image_name)),
            "ancestors": json.dumps(get_ancestors(image_name)),
            "build_closure": json.dumps(chain, separators=(",", ":")),
        }

    requested = [
        name for name, image in discovered.items()
        if matches_target(name, image["rel_path"], target)
    ]
    if not requested:
        return []

    closure: set[str] = set()
    for target_name in requested:
        closure.update(runtime_chain(target_name))
    return sorted(
        (discovered[name] for name in closure),
        key=lambda image: (image["stage"], image["image_name"]),
    )


def get_staged_matrices(images: list[dict]) -> dict[int, list[dict]]:
    stages: dict[int, list[dict]] = {stage: [] for stage in range(5)}
    for image in images:
        stages.setdefault(image.get("stage", 0), []).append(image)
    return stages


def main() -> None:
    parser = argparse.ArgumentParser(description="Discover Coding Images runtime topology.")
    parser.add_argument("-d", "--images-dir", default=os.environ.get("IMAGES_DIR", "images"))
    parser.add_argument("-t", "--target", default=os.environ.get("TARGET_IMAGE", "all"))
    parser.add_argument("-f", "--format", choices=["matrix", "json", "names", "stages"], default="matrix")
    parser.add_argument("--github-output", nargs="?", const=os.environ.get("GITHUB_OUTPUT", ""))
    args = parser.parse_args()

    images = discover_images(args.images_dir, args.target)
    if not images:
        print(f"Error: No images found matching target '{args.target}'.", file=sys.stderr)
        sys.exit(1)
    staged = get_staged_matrices(images)
    print(f"Discovered {len(images)} image(s): {[image['image_name'] for image in images]}", file=sys.stderr)

    matrix_json = json.dumps({"include": images}, separators=(",", ":"))
    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as output:
            output.write(f"matrix={matrix_json}\n")
            output.write(f"image_names={json.dumps([image['image_name'] for image in images], separators=(',', ':'))}\n")
            output.write(f"count={len(images)}\n")
            for stage in range(5):
                stage_json = json.dumps({"include": staged.get(stage, [])}, separators=(",", ":"))
                output.write(f"stage_{stage}={stage_json}\n")
                output.write(f"has_stage_{stage}={'true' if staged.get(stage) else 'false'}\n")
                output.write(f"count_stage_{stage}={len(staged.get(stage, []))}\n")

    if args.format == "matrix":
        print(matrix_json)
    elif args.format == "stages":
        print(json.dumps({stage: {"include": entries} for stage, entries in staged.items()}, indent=2))
    elif args.format == "json":
        print(json.dumps(images, indent=2))
    else:
        print("\n".join(image["image_name"] for image in images))


if __name__ == "__main__":
    main()
