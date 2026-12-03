"""Sample the RSS of one benchmark process tree on macOS."""
import argparse
import collections
import json
from pathlib import Path
import subprocess
import sys
import time


def processes():
    lines = subprocess.check_output(["/bin/ps", "-axo", "pid=,ppid=,rss=,comm="], text=True)
    rows = []
    for line in lines.splitlines():
        pid, parent, rss, *command = line.split(maxsplit=3)
        rows.append((int(pid), int(parent), int(rss) * 1024, command[0] if command else ""))
    return rows


def run(command, label, path):
    begin = time.monotonic()
    peaks = collections.Counter()
    max_total = samples = 0
    max_snapshot = []
    # 2026-11-28: Sample a separate measurement run. Process inspection
    # would otherwise compete with the timing run for CPU scheduling.
    with subprocess.Popen(command) as runner:
        while runner.poll() is None:
            next_time = time.monotonic() + 0.25
            children = collections.defaultdict(list)
            for pid, parent, rss, executable in processes():
                children[parent].append((pid, rss, Path(executable).name))
            stack = children[runner.pid].copy()
            selected = []
            while stack:
                pid, rss, executable = stack.pop()
                selected.append((executable, rss))
                stack.extend(children[pid])
            total = sum(rss for _, rss in selected)
            if total > max_total:
                max_total = total
                max_snapshot = selected
            for executable, rss in selected:
                peaks[executable] = max(peaks[executable], rss)
            samples += 1
            time.sleep(max(0, next_time - time.monotonic()))
    result = {"label": label, "descendantPeakBytes": max_total, "peakProcessSnapshot": max_snapshot,
              "peakByExecutable": dict(peaks), "durationSeconds": time.monotonic() - begin,
              "samples": samples, "status": runner.returncode}
    path.write_text(json.dumps(result) + "\n")
    return runner.returncode


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--label", required=True)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if sys.platform != "darwin":
        parser.error("the process sampler requires macOS ps")
    if len(args.command) < 2 or args.command[0] != "--":
        parser.error("supply the benchmark command after --")
    raise SystemExit(run(args.command[1:], args.label, args.output))
