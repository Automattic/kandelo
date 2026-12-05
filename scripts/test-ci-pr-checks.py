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
            "package-inputs": [], "rust": ["wasm-posix-shared"],
        })

    def test_package_input_and_unknown_path(self):
        selected, unmatched = checks("scripts/package-build-roots.sh", "unknown.txt")
        self.assertEqual(selected, {"package-inputs": []})
        self.assertEqual(unmatched, ["unknown.txt"])

    def test_sdk_check_only_uses_configure_inputs(self):
        self.assertIn("sdk", checks("sdk/config.site")[0])
        self.assertIn("sdk", checks("sdk/test/config-site.test.ts")[0])
        self.assertNotIn("sdk", checks("sdk/test/integration.test.ts")[0])

    def test_workflow_checks_itself(self):
        path = ".github/workflows/targeted-pr-checks.yml"
        matrix, matched_paths, unmatched = selector["select"]([path])
        self.assertEqual(matrix, [
            {"check": "changelog", "name": "Verify changelog rendering and publication", "arguments": []},
            {"check": "selector", "name": "Test PR check selection", "arguments": []},
            {"check": "workflow", "name": "Lint GitHub Actions workflows", "arguments": [path]},
        ])
        self.assertEqual(matched_paths, {"changelog": [path], "selector": [path], "workflow": [path]})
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
