#!/usr/bin/env python3
"""Select small PR checks from a complete base-to-head Git diff."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parent.parent
SELF_PATHS = {
    ".github/workflows/targeted-pr-checks.yml",
    "scripts/ci-pr-checks.py",
    "scripts/ci-pr-check.sh",
    "scripts/test-ci-pr-checks.py",
}
CHANGELOG_TOOL_PATHS = {
    ".github/workflows/changelog-check.yml",
    ".github/workflows/changelog-prepare.yml",
    ".github/workflows/changelog-publish.yml",
    ".github/workflows/targeted-pr-checks.yml",
    "cliff.toml",
    "flake.lock",
    "flake.nix",
    "rust-toolchain.toml",
    "scripts/changelog",
    "scripts/changelog-tool",
    "scripts/ci-pr-check.sh",
    "scripts/dev-shell-run.sh",
    "scripts/dev-shell.sh",
    "towncrier.toml",
}

CHECK_NAMES = {
    "browser-unit": "Run browser app unit tests",
    "changelog": "Verify changelog rendering and publication",
    "crate-lists": "Check that packages build from all the crates they need",
    "docs": "Build the documentation site",
    "graphics-native": "Run the native tests of the graphics libraries",
    "host": "Type-check the JavaScript host",
    "host-boundary": "Check that each thing the kernel needs from its host has a reason",
    "image-size": "Check what the file list of an image costs",
    "libc-shared": "Check what libc.so needs from a program",
    "libc-shared-programs": "Run programs with libc.so",
    "package-inputs": "Validate package TOML",
    "proxy-unit": "Run CORS proxy unit tests",
    "rust": "Check or test affected Rust crates",
    "sdk": "Test SDK configure defaults",
    "sdk-sandbox-linux": "Test the SDK delegation sandbox on Linux",
    "sdk-sandbox-macos": "Test the SDK delegation sandbox on macOS",
    "selector": "Test PR check selection",
    "shell-syntax": "Check package script syntax",
    "source-tests": "Run the Vitest files that need no build",
    "test-classes": "Check that every Vitest file has an evidence class",
    "workflow": "Lint GitHub Actions workflows",
}
# Checks that need a runner other than ubuntu-24.04.
CHECK_RUNNERS = {"sdk-sandbox-macos": "macos-15"}
# What a delegated SDK tool runs under the sandbox, and the checks' own
# toolchain: the whole SDK driver crate (the sandboxed program; any change
# to it can make a compile need what the policy does not allow), the
# compiler plugin, the Nix shell and Rust that pick the versions, and how
# the checks run. Workspace Cargo files are left out: a kandelo-cc
# dependency change also changes the crate's own Cargo.toml.
SDK_SANDBOX_PREFIXES = ("crates/kandelo-cc/", "sdk/src/plugin/", ".github/actions/setup-nix/")
SDK_SANDBOX_PATHS = {
    "flake.lock", "flake.nix", "rust-toolchain.toml",
    "scripts/ci-pr-check.sh", "scripts/dev-shell.sh", "scripts/dev-shell-run.sh",
    ".github/workflows/targeted-pr-checks.yml",
}
# The Vitest evidence-class registry must list exactly the files Vitest
# collects (scripts/check-vitest-evidence-classes.sh). The suites that run
# that check are not part of per-PR CI, so a test added or removed without
# its row went unnoticed until someone ran them. Select the check whenever a
# file Vitest may collect changes, or the registry, the check or the
# collection rules do. Any ".test." file counts: asking Vitest is cheap, and
# a narrower list here would have to track host/vitest.config.ts.
TEST_CLASSES_PATHS = {
    "host/package.json", "host/package-lock.json", "host/vitest.config.ts",
    "scripts/check-vitest-evidence-classes.sh",
    "scripts/ci-pr-check.sh",
    "scripts/ci-vitest-evidence-classes.tsv",
}
# The Vitest files of class source-only need no kernel, package or image. They
# read files all over the repository, so any change but these can break one.
SOURCE_TESTS_IGNORED = ("docs/", "docs-site/", "changelog.d/", "benchmarks/", ".github/")
# What decides which symbols libc.so needs: libc's sources, the scripts that
# compile them, and the SDK's compiler driver and plugin with their toolchain.
# Without this check, a libc change that libc.so cannot take shows first in a
# full package build, where it stops every image.
LIBC_SHARED_PREFIXES = (
    "libc/", "packages/registry/libc-shared/", "crates/kandelo-cc/", "sdk/src/", ".github/actions/setup-nix/",
)
LIBC_SHARED_PATHS = {
    "flake.lock", "flake.nix", "rust-toolchain.toml",
    "scripts/build-musl.sh", "scripts/calltypes-plugin.sh", "scripts/install-overlay-headers.sh",
    # The names of the functions that libc calls the kernel with are written
    # into generated headers.
    "crates/program-abi/src/program_extensions.rs", "tools/xtask/src/program_extensions.rs",
    "host/scripts/ensure-bindings.mjs", "scripts/prepare-xtask.sh",
    "scripts/ci-pr-check.sh", "scripts/dev-shell.sh", "scripts/dev-shell-run.sh",
    ".github/workflows/targeted-pr-checks.yml",
}
# What also decides whether programs work with libc.so: the rest of its recipe,
# the linker, and the test. The host and the kernel are left out, because they
# change far more often and the full suites run this test, too.
LIBC_SHARED_PROGRAMS_PREFIXES = ("sdk/lld/", "sdk/bin/", "host/test/fixtures/libc-shared/")
LIBC_SHARED_PROGRAMS_PATHS = {
    "host/test/libc-shared.test.ts", "host/test/support/shared-library-computer.ts",
    "scripts/run-wasm-fork-instrument.sh",
}
# What writes an image: the disk format, the file tree that is written, and the
# image builder. No package is needed, so a change to the format shows here and
# not first in a full build of the shell image.
IMAGE_SIZE_PREFIXES = (
    "crates/runtime-core/src/filesystem_tree", "crates/runtime-core/src/kifs_v3",
    "crates/runtime-core/src/rootfs", "crates/runtime-core/src/sdef",
    "tools/xtask/src/vfs_image_build",
)
# Lists of our crates that Cargo does not check: what a recipe copies to build
# one of them for Kandelo, what the kernel embeds, and what the fork
# instrumenter is built from. Per-PR CI builds no package, so a list that misses
# a crate would show only in the next full build. The manifests of all crates
# count: a new dependency makes such a list wrong.
CRATE_LISTS = re.compile(r"""
    Cargo\.toml | (?:crates/[^/]+|sdk/kandelo/[^/]+|tools/xtask)/Cargo\.toml
    | crates/kernel/build/.*
    | packages/registry/[^/]+/(?:build\.toml|.+\.(?:sh|py))
    | tools/xtask/src/(?:(?:build_deps|cargo_closure|stage_crates)\.rs|stage_crates/.*)
    | scripts/(?:ci-pr-check|fork-instrument-tool-input-hash|package-stage-crates)\.sh
""", re.VERBOSE)
# What the host boundary check reads, the check itself, and how it runs.
HOST_BOUNDARY_PATHS = {
    "abi/host-boundary.toml", "abi/snapshot.json",
    "scripts/check-host-boundary.py", "scripts/test-check-host-boundary.py",
    "scripts/ci-pr-check.sh",
}
# The C that programs link for GBM, DRM files and Wayland, and its native tests.
# No other job runs them, and for weeks two of them did not compile.
GRAPHICS_NATIVE = re.compile(r"""
    libc/glue/(?:drm_|gbm_|libgbm_|libwayland-|wayland-|check-wayland-).*
    | libc/musl-overlay/include/gbm\.h
    | packages/registry/(?:libdrm|libwayland)/.*
    | tests/graphics/(?:libc/.*|run-[^/]*)
    | scripts/(?:ci-pr-check|run-graphics-native-tests)\.sh
    | flake\.lock | \.github/actions/setup-nix/.* | \.github/workflows/targeted-pr-checks\.yml
""", re.VERBOSE)
MAX_PATH_EXAMPLES = 5


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def changed_paths(base, head):
    for sha in (base, head):
        if not re.fullmatch(r"[0-9a-f]{40}", sha):
            raise ValueError(f"Expected a full commit SHA, got {sha!r}")
    common = git("merge-base", base, head).decode().strip()
    # Treat a rename as a deletion and an addition so both owners are checked.
    paths = git("diff", "--no-renames", "--name-only", "-z", common, head)
    return common, [os.fsdecode(path) for path in paths.split(b"\0") if path]


def declared_package_inputs():
    """The files and directories that package recipes list as build inputs."""
    inputs = set()
    for build_toml in sorted((ROOT / "packages/registry").glob("*/build.toml")):
        try:
            values = tomllib.loads(build_toml.read_text()).get("inputs", [])
        except tomllib.TOMLDecodeError as exc:
            raise SystemExit(f"{build_toml}: invalid TOML: {exc}") from exc
        if not isinstance(values, list) or not all(isinstance(value, str) for value in values):
            raise SystemExit(f"{build_toml}: inputs must be an array of strings")
        inputs.update(value.rstrip("/") for value in values if value)
    return inputs


def path_is_under(path, parents):
    return any(path == parent or path.startswith(f"{parent}/") for parent in parents)


def select(paths):
    tasks = set()
    matched_paths = {}
    unmatched = []
    package_inputs = declared_package_inputs()
    for path in paths:
        selected = set()
        if path in SELF_PATHS:
            selected.add(("selector", ""))
        if path == "CHANGELOG.md" or path.startswith("docs-site/"):
            selected.add(("docs", ""))
        if path in CHANGELOG_TOOL_PATHS or path.startswith(
            ("tests/changelog/", ".github/actions/setup-nix/")
        ):
            selected.add(("changelog", ""))
        if (path.startswith(".github/workflows/") and path.endswith((".yml", ".yaml"))
                and (ROOT / path).is_file()):
            selected.add(("workflow", path))
        # The host's TypeScript constants are generated from the crates. The
        # image scripts import the host's code and are checked with it.
        if path.startswith(("host/", "images/", "web-libs/kandelo-session/", "crates/program-abi/", "crates/shared/")):
            selected.add(("host", ""))
        if path.startswith(IMAGE_SIZE_PREFIXES) or path == "scripts/ci-pr-check.sh":
            selected.add(("image-size", ""))
        if CRATE_LISTS.fullmatch(path):
            selected.add(("crate-lists", ""))
        if GRAPHICS_NATIVE.fullmatch(path):
            selected.add(("graphics-native", ""))
        if path in HOST_BOUNDARY_PATHS:
            selected.add(("host-boundary", ""))
        if path.startswith(("apps/browser-demos/", "web-libs/")):
            selected.add(("browser-unit", ""))
        if path in {
            "sdk/config.site", "sdk/test/config-site.test.ts",
            "sdk/package.json", "sdk/package-lock.json",
        }:
            selected.add(("sdk", ""))
        if path.startswith(SDK_SANDBOX_PREFIXES) or path in SDK_SANDBOX_PATHS:
            selected.update({("sdk-sandbox-linux", ""), ("sdk-sandbox-macos", "")})
        if path.startswith(LIBC_SHARED_PREFIXES) or path in LIBC_SHARED_PATHS:
            selected.update({("libc-shared", ""), ("libc-shared-programs", "")})
        if path.startswith(LIBC_SHARED_PROGRAMS_PREFIXES) or path in LIBC_SHARED_PROGRAMS_PATHS:
            selected.add(("libc-shared-programs", ""))
        if path in TEST_CLASSES_PATHS or path.endswith((".test.ts", ".test.mjs")):
            selected.add(("test-classes", ""))
        if path.startswith("apps/spacefast-cors-proxy/"):
            selected.add(("proxy-unit", ""))
        if path in {"package.json", "package-lock.json"}:
            selected.update((lane, "") for lane in ("docs", "host", "browser-unit", "proxy-unit"))
        parts = path.split("/")
        if len(parts) >= 3 and (parts[0] == "crates" or parts[:2] == ["tools", "xtask"]):
            manifest = ROOT.joinpath(*parts[:2], "Cargo.toml")
            if manifest.is_file():
                name = tomllib.loads(manifest.read_text())["package"]["name"]
                if not re.fullmatch(r"[a-zA-Z0-9_-]+", name):
                    raise ValueError(f"Invalid crate name in {manifest}")
                selected.add(("rust", name))
        # The Khronos headers are checked against their provenance manifest
        # by xtask's tests (`khronos_headers`).
        if path == "libc/musl-overlay/include/khronos-sources.json" or path.startswith(tuple(
            f"libc/musl-overlay/include/{d}/" for d in ("GLES2", "GLES3", "EGL", "KHR")
        )):
            selected.add(("rust", "xtask"))
        if path in {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml"}:
            selected.add(("rust", ""))
        if path.startswith("packages/registry/") or path_is_under(path, package_inputs):
            # Parse the current manifests in selection. Shell syntax checks run
            # only on changed recipes, without building the package graph.
            selected.add(("package-inputs", ""))
            if path.startswith("packages/registry/") and path.endswith(".sh") and (ROOT / path).is_file():
                selected.add(("shell-syntax", path))
        if not selected and not path.endswith(".md") and not path.startswith("docs/"):
            unmatched.append(path)
        # After that: these tests are for all paths, so they say nothing about
        # whether somebody thought of this one.
        if not path.startswith(SOURCE_TESTS_IGNORED) and not path.endswith(".md"):
            selected.add(("source-tests", ""))
        for lane in {lane for lane, _ in selected}:
            matched_paths.setdefault(lane, []).append(path)
        tasks.update(selected)
    if ("rust", "") in tasks:
        tasks = {task for task in tasks if task[0] != "rust" or not task[1]}
    # Collapse path-based checks into one job per lane. Inputs stay a JSON
    # array, so names with spaces never turn into separate shell arguments.
    matrix = []
    for lane in sorted({lane for lane, _ in tasks}):
        matrix.append({
            "check": lane,
            "name": CHECK_NAMES[lane],
            "runner": CHECK_RUNNERS.get(lane, "ubuntu-24.04"),
            "arguments": [arg for key, arg in sorted(tasks) if key == lane and arg],
        })
    return matrix, matched_paths, unmatched


def report_paths(paths, limit=None):
    # Quote filenames as data. Escape the legacy runner command prefix for
    # the job log and keep newlines and Markdown fences inside the strings.
    lines = [
        json.dumps(path).replace("##[", r"##\u005b")
        for path in sorted(paths)[:limit]
    ]
    if len(lines) < len(paths):
        lines.append(f"... and {len(paths) - len(lines)} more")
    return "\n".join(["```text", *lines, "```"])


def selection_report(matrix, matched_paths, unmatched):
    sections = ["### PR checks selected"]
    for item in matrix:
        matching = matched_paths[item["check"]]
        sections.append(f"**{item['name']}** · Matching changed paths ({len(matching)})")
        sections.append(report_paths(matching, MAX_PATH_EXAMPLES))
    if not matrix:
        sections.append("Whitespace check only.")
    skipped = [name for lane, name in CHECK_NAMES.items() if lane not in matched_paths]
    if skipped:
        sections.append("### Skipped checks had no eligible changed paths")
        sections.append("\n".join(f"- {name}" for name in skipped))
    if unmatched:
        sections.append(f"### Changed paths without a targeted check ({len(unmatched)})")
        sections.append(report_paths(unmatched))
    return "\n\n".join(sections)


def main():
    base, head = sys.argv[1:]
    common, paths = changed_paths(base, head)
    subprocess.run(
        ["git", "diff", "--check", common, head], cwd=ROOT, check=True,
    )
    matrix, matched_paths, unmatched = select(paths)
    print(json.dumps({"include": matrix}))
    if output := os.environ.get("GITHUB_OUTPUT"):
        with open(output, "a") as out:
            print(f"has_checks={str(bool(matrix)).lower()}", file=out)
            print(f"matrix={json.dumps({'include': matrix})}", file=out)
    report = selection_report(matrix, matched_paths, unmatched)
    print(report, file=sys.stderr)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as out:
            print(report, file=out)


if __name__ == "__main__":
    main()
