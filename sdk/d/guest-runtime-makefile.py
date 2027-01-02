#!/usr/bin/env python3
"""Write a Makefile that rebuilds DRuntime and Phobos inside Kandelo.

LDC's runtime CMake project selects the sources and flags for the target.
CMake and Ninja do not run in the guest, so sdk/d/lib.sh configures that
project on the build machine and passes its command list
(`ninja -t commands druntime-ldc phobos2-ldc`) here. This script maps each
build-machine path to its guest path and writes one make target per
compile command, then the archive commands.

Every absolute path in the result must be a guest path. A command this
script does not recognise, or a build-machine path left after mapping,
stops the build rather than running something else in the guest.
"""

import argparse
import shlex
import sys
from pathlib import PurePosixPath

GUEST_PREFIXES = ("/build/", "/deps/", "/usr/", "/bin/")


def fail(message):
    print(f"guest-runtime-makefile: {message}", file=sys.stderr)
    sys.exit(1)


def parse_pair(text, option):
    host, sep, guest = text.partition("=")
    if not sep or not host.startswith("/") or not guest.startswith("/"):
        fail(f"{option} takes <build-machine path>=<guest path>, not {text!r}")
    return host.rstrip("/"), guest.rstrip("/")


def map_word(word, maps):
    for host, guest in maps:
        if word == host or word.startswith(host + "/"):
            return guest + word[len(host):]
        for flag in ("-I", "-od=", "-I="):
            if word.startswith(flag + host):
                return flag + map_word(word[len(flag):], maps)
    return word


def translate(argv, maps, compiler, workdir):
    """Translate one '&&'-separated command into guest shell words."""
    steps, step = [], []
    for word in argv + ["&&"]:
        if word != "&&":
            step.append(word)
            continue
        if step:
            steps.append(step)
        step = []

    out, cwd, kind, outputs = [], None, None, []
    for step in steps:
        tool = step[0]
        if tool == ":":
            continue
        if tool == "cd":
            cwd = map_word(step[1], maps)
            continue
        if tool.endswith("/cmake") and step[1:3] == ["-E", "rm"]:
            out.append(["rm"] + step[3:])
            continue
        if tool.endswith("/cmake") and step[1:3] == ["-E", "touch"]:
            out.append(["touch"] + step[3:])
            continue
        if tool == compiler[0]:
            kind = "d"
            words = [compiler[1]] + [map_word(w, maps) for w in step[1:]]
            outputs += [w[len("-od="):] for w in words if w.startswith("-od=")]
            out.append(words)
            continue
        if PurePosixPath(tool).name == "wasm32-kandelo-cc":
            kind = "c"
            words = ["wasm32-kandelo-cc"] + [
                map_word(w, maps) for w in step[1:] if not w.startswith("--sysroot=")
            ]
            outputs.append(words[words.index("-o") + 1])
            out.append(words)
            continue
        if tool in ("wasm32-kandelo-ar", "wasm32-kandelo-ranlib"):
            kind = "ar"
            if tool == "wasm32-kandelo-ar":
                outputs.append(step[2])
            out.append([tool] + step[1:])
            continue
        fail(f"unrecognised command {shlex.join(step)[:300]}")

    if kind is None:
        fail(f"command with no compile or archive step: {shlex.join(argv)[:300]}")
    shell = " && ".join(shlex.join(words) for words in out)
    shell = f"cd {shlex.quote(cwd or workdir)} && {shell}"
    for word in shlex.split(shell):
        if word.startswith("/") and not word.startswith(GUEST_PREFIXES):
            fail(f"build-machine path left in a guest command: {word}")
        for host, _ in maps:
            if host in word:
                fail(f"build-machine path left in a guest command: {word}")
    return kind, shell, outputs


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--commands", required=True, help="ninja -t commands output")
    parser.add_argument("--map", action="append", default=[], metavar="HOST=GUEST")
    parser.add_argument("--compiler", required=True, metavar="HOST=GUEST",
                        help="build-machine ldc2 and the guest ldc2 that replaces it")
    parser.add_argument("--workdir", required=True,
                        help="guest path of the CMake build directory (Ninja's working directory)")
    parser.add_argument("--output", required=True)
    args = parser.parse_args()

    maps = sorted((parse_pair(m, "--map") for m in args.map), key=lambda m: -len(m[0]))
    compiler = parse_pair(args.compiler, "--compiler")

    compiles, archives, dirs = [], [], set()
    with open(args.commands, encoding="utf-8") as stream:
        for line in stream:
            if not line.strip():
                continue
            kind, shell, outputs = translate(shlex.split(line), maps, compiler, args.workdir)
            for output in outputs:
                path = PurePosixPath(output)
                if not path.is_absolute():
                    path = PurePosixPath(args.workdir) / path
                dirs.add(str(path if kind == "d" else path.parent))
            (archives if kind == "ar" else compiles).append(shell)
    if not any("libdruntime-ldc.a" in a for a in archives) or not any("libphobos2-ldc.a" in a for a in archives):
        fail("the command list does not archive both libdruntime-ldc.a and libphobos2-ldc.a")

    # D compiles are the long ones; list them first so make -j starts them first.
    compiles.sort(key=lambda shell: 0 if " -c --output-o " in shell else 1)
    lines = [
        "# Generated by sdk/d/guest-runtime-makefile.py from LDC's runtime build.",
        ".PHONY: all dirs" + "".join(f" compile-{i}" for i in range(len(compiles))),
        "all: " + " ".join(f"compile-{i}" for i in range(len(compiles))),
    ]
    for shell in archives:
        lines.append("\t" + shell.replace("$", "$$"))
    lines.append("dirs:")
    lines.append("\tmkdir -p " + " ".join(shlex.quote(d) for d in sorted(dirs)))
    for i, shell in enumerate(compiles):
        lines.append(f"compile-{i}: dirs")
        lines.append("\t" + shell.replace("$", "$$"))
    with open(args.output, "w", encoding="utf-8") as stream:
        stream.write("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
