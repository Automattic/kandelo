#!/usr/bin/env python3
"""Check that a linked program reaches the GPU only through kandelo-gl.

Usage: check-kgpu-gl-imports.py [--no-gpu] [--extensions FILE] PROGRAM.wasm

Rust GPU slice 6, ruling H1. A GL program linked against the kandelo-gl
package passes only if:

- its one kgpu import is kandelo.kgpu.v2.__kandelo_kgpu_v2, the Rust
  driver's entry point;
- no import names GL or EGL (an old-stack host_gl_* or egl* import, or a
  GL function left for the host to supply);
- every other import module is env, kernel, or a registered program
  extension that is not a kgpu version (abi/program-extensions.json:
  stack, klog, stat cache, memory groups). kandelo.kgpu.v1 and any
  unregistered module are refused.

With --no-gpu the program must have no kgpu import at all, and still no GL
or EGL import (a program in a moved package that draws nothing, such as
freeciv-server).

Prints one verdict line. Exit status 0 if the rule holds, 1 if it does not,
2 for a usage error or a file that is not a WebAssembly module.
"""

import argparse
import json
import os
import re
import sys

KGPU_MODULE = "kandelo.kgpu.v2"
KGPU_ENTRY = "__kandelo_kgpu_v2"
KGPU_PREFIX = "kandelo.kgpu."
GL_NAME = re.compile(r"(^|[._])e?gl", re.IGNORECASE)


class NotWasm(Exception):
    pass


def imports(data):
    """The (module, field) pairs of a module's import section."""
    if data[:8] != b"\0asm\1\0\0\0":
        raise NotWasm("not a wasm module")

    def leb(at):
        value = shift = 0
        while True:
            if at >= len(data):
                raise NotWasm("truncated LEB128")
            byte = data[at]
            at += 1
            value |= (byte & 0x7F) << shift
            shift += 7
            if byte < 0x80:
                return value, at

    def name(at):
        n, at = leb(at)
        if at + n > len(data):
            raise NotWasm("truncated name")
        return data[at:at + n].decode(), at + n

    def byte(at):
        if at >= len(data):
            raise NotWasm("truncated module")
        return data[at]

    at, found = 8, []
    while at < len(data):
        section, at = data[at], at + 1
        size, at = leb(at)
        if at + size > len(data):
            raise NotWasm(f"section {section} runs past the end of the module")
        if section == 2:
            count, p = leb(at)
            for _ in range(count):
                module, p = name(p)
                field, p = name(p)
                kind, p = byte(p), p + 1
                if kind == 0:  # function: type index
                    _, p = leb(p)
                elif kind == 1:  # table: reftype, limits
                    p += 1
                    flags, p = leb(p)
                    _, p = leb(p)
                    if flags & 1:
                        _, p = leb(p)
                elif kind == 2:  # memory: limits
                    flags, p = leb(p)
                    _, p = leb(p)
                    if flags & 1:
                        _, p = leb(p)
                elif kind == 3:  # global: valtype, mutability
                    p += 2
                elif kind == 4:  # tag: attribute, type index
                    p += 1
                    _, p = leb(p)
                else:
                    raise NotWasm(f"unknown import kind {kind}")
                found.append((module, field))
        at += size
    return found


def verdict(pairs, registered, no_gpu):
    """None if the rule holds, else the reason it does not."""
    allowed = {"env", "kernel"} | {m for m in registered if not m.startswith(KGPU_PREFIX)}
    if not no_gpu:
        allowed.add(KGPU_MODULE)
    modules = {module for module, _ in pairs}
    problems = []
    bad = sorted(modules - allowed)
    if bad:
        problems.append("modules " + ", ".join(bad) + (" (no kgpu import is allowed)" if no_gpu else ""))
    gl = sorted(f"{m}.{f}" for m, f in pairs if GL_NAME.search(f) and m != KGPU_MODULE)
    if gl:
        problems.append("GL or EGL imports " + ", ".join(gl))
    if not no_gpu:
        kgpu = sorted(f"{m}.{f}" for m, f in pairs if m == KGPU_MODULE)
        if kgpu != [f"{KGPU_MODULE}.{KGPU_ENTRY}"]:
            problems.append("kgpu imports [" + ", ".join(kgpu) + f"], expected only {KGPU_MODULE}.{KGPU_ENTRY}")
    return "; ".join(problems) or None


def main(argv):
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--no-gpu", action="store_true", help="require no kgpu import at all")
    parser.add_argument("--extensions", default=os.path.join(root, "abi", "program-extensions.json"),
                        help="program-extension registry (default: abi/program-extensions.json)")
    parser.add_argument("program")
    args = parser.parse_args(argv)
    program = os.path.basename(args.program)
    try:
        with open(args.program, "rb") as f:
            pairs = imports(f.read())
        with open(args.extensions) as f:
            registered = {e["module"] for e in json.load(f)["extensions"]}
    except (OSError, NotWasm, ValueError, KeyError) as error:
        print(f"{program}: cannot check imports: {error}", file=sys.stderr)
        return 2
    reason = verdict(pairs, registered, args.no_gpu)
    if reason:
        print(f"{program}: GPU imports are not the Rust driver's: {reason}", file=sys.stderr)
        return 1
    if args.no_gpu:
        print(f"{program}: {len(pairs)} imports; no GPU import")
    else:
        print(f"{program}: {len(pairs)} imports; GPU only through {KGPU_MODULE}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
