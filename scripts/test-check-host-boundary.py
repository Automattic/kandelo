#!/usr/bin/env python3
import runpy
from pathlib import Path
import unittest

check = runpy.run_path(str(Path(__file__).with_name("check-host-boundary.py")))

WORKER = """
const HOST_CALLS: ReadonlySet<number> = new Set([
  SYS_FORK, // not SYS_OLD
]);
class Worker {
  #handleSyscallInner(
    channel: Channel,
  ): void {
    if (!HOST_CALLS.has(syscallNr)) return;
    if (syscallNr === ABI_SYSCALLS.Later) return;
  }
  trace() { return SYS_UNRELATED; }
}
"""
SNAPSHOT = {
    "kernel_imports": [
        {"name": "memory", "kind": "memory"},
        {"name": "host_read", "kind": "func", "signature": "(i32) -> (i32)"},
    ],
    "host_intercepted_syscalls": [{"name": "SYS_SPAWN", "number": 500}],
}
LIST = """
[[group]]
name = "All"
needs = "It."
without = "Fails."
[group.imports]
memory = { signature = "memory", why = "Bytes." }
host_read = { signature = "(i32) -> (i32)", why = "Reads." }
[group.calls]
SYS_FORK = "Forks."
SYS_SPAWN = "Spawns."
"ABI_SYSCALLS.Later" = "Waits."
"""


def problems(text):
    entries, found = check["listed"](text)
    return found + check["differences"](entries, check["needed"](SNAPSHOT, WORKER))


class HostBoundaryTests(unittest.TestCase):
    def test_a_complete_list_passes(self):
        self.assertEqual(problems(LIST), [])

    def test_each_mismatch_is_named(self):
        for old, new, expected in (
            ('SYS_FORK = "Forks."\n', "", 'call SYS_FORK: not listed'),
            ('"Reads."', '" "', "import host_read: say what it is for"),
            ("(i32) -> (i32)", "(i64) -> (i32)", "import host_read: is now (i32) -> (i32)"),
            ("[group.calls]", '[group.calls]\nSYS_OLD = "Was."', "call SYS_OLD: the kernel no longer needs it"),
            ('"Fails."', '""', "Group 'All': say something in `without`"),
        ):
            with self.subTest(expected):
                found = problems(LIST.replace(old, new))
                self.assertEqual(len(found), 1, found)
                self.assertIn(expected, found[0])

    def test_the_suggested_line_still_needs_a_reason(self):
        line = 'host_read = { signature = "(i32) -> (i32)", why = "Reads." }\n'
        suggested = problems(LIST.replace(line, ""))[0].splitlines()[-1].strip()
        self.assertEqual(problems(LIST.replace(line, suggested + "\n")), ["import host_read: say what it is for."])


if __name__ == "__main__":
    unittest.main()
