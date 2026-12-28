#!/usr/bin/env python3
"""Check that abi/host-boundary.toml says why the kernel needs each thing it
asks of its host: the imports and host-served calls of abi/snapshot.json, and
the system calls that the JavaScript dispatcher names.

WHY Python: the PR check runs it with what the runner has, without a build."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parent.parent
LIST = "abi/host-boundary.toml"
CALL = re.compile(r"\b(?:ABI_SYSCALLS\.|SYS_)\w+")


def dispatcher_calls(source):
    """The calls named in the dispatcher and in the sets it looks them up in."""
    body = re.search(r"^  #handleSyscallInner\(\n.*?^  }$", source, re.M | re.S)
    if not body:
        raise SystemExit("Cannot find #handleSyscallInner in host/src/kernel-worker.ts; update this check.")
    code = [body[0]]
    for name in re.findall(r"(\w+)\.has\(syscallNr\)", body[0]):
        members = re.search(rf"^const {name}\b.*?;$", source, re.M | re.S)
        if not members:
            raise SystemExit(f"Cannot find the calls in {name}; update this check.")
        code.append(members[0])
    return set(CALL.findall(re.sub(r"//.*", "", "\n".join(code))))


def needed(snapshot, worker_source):
    entries = {f"import {i['name']}": i.get("signature") or i["kind"] for i in snapshot["kernel_imports"]}
    calls = {call["name"] for call in snapshot["host_intercepted_syscalls"]} | dispatcher_calls(worker_source)
    return entries | {f"call {name}": None for name in calls}


def listed(text):
    """The list's entries as {entry: signature}, and what is wrong with it."""
    entries, problems = {}, []
    for group in tomllib.loads(text).get("group", []):
        name = group.get("name", "").strip()
        for key in ("name", "needs", "without"):
            if not group.get(key, "").strip():
                problems.append(f"Group {name!r}: say something in `{key}`.")
        found = [(f"import {key}", value.get("signature"), value.get("why", ""))
                 for key, value in group.get("imports", {}).items()]
        found += [(f"call {key}", None, why) for key, why in group.get("calls", {}).items()]
        for entry, signature, why in found:
            if entry in entries:
                problems.append(f"{entry}: listed twice.")
            if not why.strip():
                problems.append(f"{entry}: say what it is for.")
            entries[entry] = signature
    return entries, problems


def differences(entries, need):
    problems = []
    for entry, signature in sorted(need.items()):
        kind, name = entry.split()
        if entry not in entries:
            line = f'{name} = ""' if kind == "call" else f'{name} = {{ signature = "{signature}", why = "" }}'
            problems.append(f"{entry}: not listed. Can Rust do it instead? If not, add this line to the "
                            f"[group.{kind}s] it belongs to, or to a new group, and say what it is for:\n    {line}")
        elif entries[entry] != signature:
            problems.append(f"{entry}: is now {signature}. Update the signature, and the reason if it changed.")
    problems += [f"{entry}: the kernel no longer needs it. Remove its line."
                 for entry in sorted(entries.keys() - need.keys())]
    return problems


def report_changes(entries):
    """Name what a PR adds in the summary of its check, so that review sees it."""
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    # CI checks out the merge of the PR into its base.
    base = subprocess.run(["git", "show", f"HEAD^1:{LIST}"], cwd=ROOT, capture_output=True, text=True)
    if not summary or base.returncode:
        return
    before, _ = listed(base.stdout)
    changed = sorted(entry for entry, signature in entries.items() if before.get(entry, "") != signature)
    if changed:
        with open(summary, "a") as out:
            print(f"### The kernel needs more from its host\n\nMerging approves what {LIST} says about:\n", file=out)
            print("\n".join(f"- `{entry}`" for entry in changed), file=out)


def main():
    entries, problems = listed((ROOT / LIST).read_text())
    problems += differences(entries, needed(
        json.loads((ROOT / "abi/snapshot.json").read_text()),
        (ROOT / "host/src/kernel-worker.ts").read_text(),
    ))
    report_changes(entries)
    if problems:
        print(f"{LIST} does not match what the kernel needs from its host.\n", file=sys.stderr)
        print("\n".join(problems), file=sys.stderr)
        print('\nSee "Change what the kernel needs from its host" in docs/development-workflow.md.', file=sys.stderr)
        return 1
    print(f"{LIST}: {len(entries)} entries, each with a reason.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
