#!/usr/bin/env python3
import runpy
from pathlib import Path
import unittest

selector = runpy.run_path(str(Path(__file__).with_name("ci-pr-checks.py")))


def checks(*paths):
    matrix, unmatched = selector["select"](paths)
    return {item["check"]: item["arguments"] for item in matrix}, unmatched


class SelectionTests(unittest.TestCase):
    def test_docs_do_not_select_runtime(self):
        self.assertEqual(checks("docs/architecture.md"), ({}, []))
        self.assertEqual(checks("docs-site/index.md"), ({"docs": []}, []))

    def test_changed_crate_and_interface(self):
        self.assertEqual(checks("crates/shared/src/lib.rs")[0], {
            "abi": [], "package-inputs": [], "rust": ["wasm-posix-shared"],
        })

    def test_package_input_and_unknown_path(self):
        selected, unmatched = checks("scripts/package-build-roots.sh", "unknown.txt")
        self.assertEqual(selected, {"package-inputs": []})
        self.assertEqual(unmatched, ["unknown.txt"])

    def test_workflow_checks_itself(self):
        path = ".github/workflows/targeted-pr-checks.yml"
        matrix, unmatched = selector["select"]([path])
        self.assertEqual(matrix, [
            {"check": "selector", "name": "Test PR check selection", "arguments": []},
            {"check": "workflow", "name": "Lint GitHub Actions workflows", "arguments": [path]},
        ])
        self.assertEqual(unmatched, [])


if __name__ == "__main__":
    unittest.main()
