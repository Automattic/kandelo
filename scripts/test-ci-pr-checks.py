#!/usr/bin/env python3
import runpy
from pathlib import Path
import unittest

selector = runpy.run_path(str(Path(__file__).with_name("ci-pr-checks.py")))


def checks(*paths):
    matrix, _, unmatched = selector["select"](paths)
    return {item["check"]: item["arguments"] for item in matrix}, unmatched


class SelectionTests(unittest.TestCase):
    def test_docs_do_not_select_runtime(self):
        self.assertEqual(checks("docs/architecture.md"), ({}, []))
        self.assertEqual(checks("docs-site/index.md"), ({"docs": []}, []))
        self.assertEqual(checks("CHANGELOG.md"), ({"docs": []}, []))

    def test_changed_crate_and_interface(self):
        self.assertEqual(checks("crates/shared/src/lib.rs")[0], {
            # The host's TypeScript constants are generated from this crate.
            "host": [], "package-inputs": [], "rust": ["kandelo-shared"], "source-tests": [],
        })

    def test_image_scripts_are_type_checked_with_the_host(self):
        self.assertIn("host", checks("images/vfs/scripts/opcache-fpm.ts")[0])

    def test_khronos_headers_run_their_provenance_check(self):
        for path in (
            "libc/musl-overlay/include/GLES3/gl3.h",
            "libc/musl-overlay/include/EGL/eglplatform.h.patch",
            "libc/musl-overlay/include/khronos-sources.json",
        ):
            self.assertEqual(checks(path)[0].get("rust"), ["xtask"], path)
        self.assertNotIn("rust", checks("libc/musl-overlay/include/stdlib.h")[0])

    def test_writing_an_image_selects_the_size_check(self):
        for path in (
            "crates/runtime-core/src/kifs_v3.rs",
            "crates/runtime-core/src/kifs_v3/namespace.rs",
            "crates/runtime-core/src/filesystem_tree.rs",
            "crates/runtime-core/src/rootfs/image_build.rs",
            "tools/xtask/src/vfs_image_build/image_file.rs",
        ):
            self.assertTrue((Path(selector["ROOT"]) / path).is_file(), path)
            self.assertIn("image-size", checks(path)[0], path)
        self.assertNotIn("image-size", checks("crates/runtime-core/src/signal.rs")[0])

    def test_a_changed_list_of_crates_or_a_new_dependency_is_checked(self):
        for path in (
            "Cargo.toml",
            "crates/wasm-artifact/Cargo.toml",
            "crates/kernel/build/private_module.rs",
            "packages/registry/kandelo-cc/build-kandelo-cc.sh",
            "packages/registry/kandelo-rustc/build.toml",
            "scripts/fork-instrument-tool-input-hash.sh",
            "scripts/package-stage-crates.sh",
            "tools/xtask/src/stage_crates.rs",
        ):
            self.assertTrue((Path(selector["ROOT"]) / path).is_file(), path)
            self.assertIn("crate-lists", checks(path)[0], path)
        for path in ("crates/wasm-artifact/src/facts.rs", "packages/registry/kandelo-cc/package.toml"):
            self.assertNotIn("crate-lists", checks(path)[0], path)

    def test_package_input_and_unknown_path(self):
        selected, unmatched = checks("scripts/package-build-roots.sh", "unknown.txt")
        self.assertEqual(selected, {"package-inputs": [], "source-tests": []})
        self.assertEqual(unmatched, ["unknown.txt"])

    def test_sdk_delegation_sandbox_runs_on_linux_and_macos(self):
        sandbox = {"sdk-sandbox-linux": [], "sdk-sandbox-macos": []}
        libc = {"libc-shared": [], "libc-shared-programs": []}
        self.assertEqual(checks("crates/kandelo-cc/src/delegate/sandbox.rs")[0],
                         {**libc, "rust": ["kandelo-cc"], "source-tests": [], **sandbox})
        self.assertEqual(checks("sdk/src/plugin/KandeloCallTypes.cpp"),
                         ({**libc, "package-inputs": [], "source-tests": [], **sandbox}, []))
        self.assertLessEqual(sandbox.items(), checks("flake.lock")[0].items())
        # Other crates and workspace dependency changes do not select it.
        self.assertNotIn("sdk-sandbox-macos", checks("crates/runtime-core/src/lib.rs")[0])
        self.assertNotIn("sdk-sandbox-macos", checks("Cargo.lock")[0])
        matrix, _, _ = selector["select"](["sdk/src/plugin/build.sh"])
        runners = {item["check"]: item["runner"] for item in matrix}
        self.assertEqual((runners["sdk-sandbox-linux"], runners["sdk-sandbox-macos"]),
                         ("ubuntu-24.04", "macos-15"))

    def test_libc_changes_check_what_the_shared_libc_needs(self):
        # libc/musl is the submodule itself: Git reports it as one path.
        for path in ("libc/musl", "libc/musl-overlay/src/thread/wasm32-kandelo/__unmapself.S",
                     "libc/glue/compiler_rt.c", "scripts/build-musl.sh",
                     "packages/registry/libc-shared/compile-objects.sh",
                     "crates/kandelo-cc/src/flags.rs", "sdk/src/plugin/KandeloCallTypes.cpp"):
            self.assertTrue((Path(selector["ROOT"]) / path).exists(), path)
            selected, unmatched = checks(path)
            self.assertLessEqual({"libc-shared", "libc-shared-programs"}, selected.keys(), path)
            self.assertEqual(unmatched, [])
        # These cannot change what libc.so needs, only whether programs work with it.
        for path in ("sdk/lld/0001-kandelo-dynamic-symbol-index.patch", "sdk/bin/wasm32-kandelo-cc",
                     "host/test/libc-shared.test.ts", "host/test/fixtures/libc-shared/host.c",
                     "host/test/support/shared-library-computer.ts", "scripts/run-wasm-fork-instrument.sh"):
            self.assertTrue((Path(selector["ROOT"]) / path).exists(), path)
            selected, _ = checks(path)
            self.assertIn("libc-shared-programs", selected, path)
            self.assertNotIn("libc-shared", selected, path)
        self.assertTrue({"libc-shared", "libc-shared-programs"}.isdisjoint(
            checks("crates/runtime-core/src/lib.rs")[0]))

    def test_graphics_libraries_run_their_native_tests(self):
        for path in ("libc/glue/libgbm_stub.c", "libc/glue/drm_owned.h", "libc/glue/gbm_window.h",
                     "libc/glue/libwayland-egl.c", "libc/glue/wayland-private-queue.inc",
                     "libc/glue/check-wayland-client-layout.py", "libc/musl-overlay/include/gbm.h",
                     "packages/registry/libwayland/package.toml", "packages/registry/libdrm/package.toml",
                     "tests/graphics/libc/wayland-window.c", "tests/graphics/run-gbm-unit.sh",
                     "scripts/run-graphics-native-tests.sh"):
            self.assertTrue((Path(selector["ROOT"]) / path).is_file(), path)
            self.assertIn("graphics-native", checks(path)[0], path)
        for path in ("libc/glue/compiler_rt.c", "tests/graphics/cts-plan.mjs", "crates/kandelo-gl/src/kgpu.rs"):
            self.assertNotIn("graphics-native", checks(path)[0], path)

    def test_sdk_check_only_uses_configure_inputs(self):
        self.assertIn("sdk", checks("sdk/config.site")[0])
        self.assertIn("sdk", checks("sdk/test/config-site.test.ts")[0])
        self.assertNotIn("sdk", checks("sdk/test/integration.test.ts")[0])

    def test_vitest_files_select_the_evidence_class_check(self):
        # Adding, changing or deleting a test file, and editing the registry
        # or the rules that decide what Vitest collects, all select it.
        for path in ("host/test/new-thing.test.ts", "scripts/new-thing.test.mjs",
                     "packages/registry/vim/test/vim.test.ts",
                     "scripts/ci-vitest-evidence-classes.tsv", "host/vitest.config.ts",
                     "host/package.json", "host/package-lock.json"):
            self.assertIn("test-classes", checks(path)[0], path)
        self.assertNotIn("test-classes", checks("host/src/kernel/driver.ts")[0])
        self.assertNotIn("test-classes", checks("host/test/fixtures/new-thing.c")[0])

    def test_the_files_that_need_no_build_run_for_all_code(self):
        for path in ("host/src/kernel/driver.ts", "crates/runtime-core/src/lib.rs", "packages/registry/zip/build.toml",
                     "images/vfs/scripts/build-kandelo-sdk-zip.sh", "unknown.txt"):
            self.assertIn("source-tests", checks(path)[0], path)
        for path in ("docs/architecture.md", "changelog.d/+example.features", "docs-site/index.md",
                     ".github/workflows/changelog-prepare.yml", "packages/registry/zip/README.md"):
            self.assertNotIn("source-tests", checks(path)[0], path)

    def test_host_boundary_check_covers_what_it_reads(self):
        for path in ("abi/host-boundary.toml", "abi/snapshot.json", "scripts/check-host-boundary.py"):
            selected, unmatched = checks(path)
            self.assertIn("host-boundary", selected, path)
            self.assertEqual(unmatched, [])
        self.assertNotIn("host-boundary", checks("host/src/kernel/driver.ts")[0])

    def test_workflow_checks_itself(self):
        path = ".github/workflows/targeted-pr-checks.yml"
        matrix, matched_paths, unmatched = selector["select"]([path])
        linux = "ubuntu-24.04"
        self.assertEqual(matrix, [
            {"check": "changelog", "name": "Verify changelog rendering and publication",
             "runner": linux, "arguments": []},
            {"check": "graphics-native", "name": "Run the native tests of the graphics libraries",
             "runner": linux, "arguments": []},
            {"check": "libc-shared", "name": "Check what libc.so needs from a program",
             "runner": linux, "arguments": []},
            {"check": "libc-shared-programs", "name": "Run programs with libc.so",
             "runner": linux, "arguments": []},
            {"check": "sdk-sandbox-linux", "name": "Test the SDK delegation sandbox on Linux",
             "runner": linux, "arguments": []},
            {"check": "sdk-sandbox-macos", "name": "Test the SDK delegation sandbox on macOS",
             "runner": "macos-15", "arguments": []},
            {"check": "selector", "name": "Test PR check selection", "runner": linux, "arguments": []},
            {"check": "workflow", "name": "Lint GitHub Actions workflows", "runner": linux, "arguments": [path]},
        ])
        self.assertEqual(matched_paths, {
            "changelog": [path], "graphics-native": [path], "libc-shared": [path], "libc-shared-programs": [path],
            "sdk-sandbox-linux": [path], "sdk-sandbox-macos": [path],
            "selector": [path], "workflow": [path],
        })
        self.assertEqual(unmatched, [])

    def test_changelog_tools_are_selected_for_tooling_changes(self):
        for path in (
            "scripts/changelog",
            "tests/changelog/test_changelog.py",
            "flake.nix",
            ".github/workflows/changelog-prepare.yml",
        ):
            with self.subTest(path=path):
                self.assertIn("changelog", checks(path)[0])
        for path in ("changelog/updates/2026.12.04.md", "changelog.d/+example.features", "CHANGELOG.md"):
            with self.subTest(path=path):
                self.assertNotIn("changelog", checks(path)[0])

    def test_selection_report_shows_matches_and_skips(self):
        paths = [f"docs-site/page-{number}.md" for number in range(6)]
        matrix, matched_paths, unmatched = selector["select"]([*paths, "unknown.txt"])
        report = selector["selection_report"](matrix, matched_paths, unmatched)
        self.assertIn("**Build the documentation site** · Matching changed paths (6)", report)
        self.assertIn('"docs-site/page-0.md"', report)
        self.assertIn("... and 1 more", report)
        self.assertNotIn("docs-site/page-5.md", report)
        self.assertIn("Skipped checks had no eligible changed paths\n\n", report)
        self.assertIn("- Test SDK configure defaults", report)
        self.assertIn('Changed paths without a targeted check (1)\n\n```text\n"unknown.txt"', report)


if __name__ == "__main__":
    unittest.main()
