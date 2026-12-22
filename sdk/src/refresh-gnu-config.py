"""Add Kandelo recognition to the GNU config scripts in a private source tree.

[SDK-WORKAROUND: gnu-config] (docs/sdk-workarounds.md)

Release archives contain different GNU config versions. Keep each release's
other canonicalization and detection rules, and apply the same Kandelo cases
until the bundled copies recognize the platform upstream.

Kandelo's GNU system type is `<arch>-unknown-kandelo-musl`: the kernel and the
C library, as GNU config names Linux systems `linux-gnu` and `linux-musl`.
Autoconf and gnulib tell a musl libc only from a type matching `*-musl*`.
config.sub also accepts the older `<arch>-unknown-kandelo` and the short forms.
"""

import os
from pathlib import Path
import stat
import sys
import tempfile


MARKER = b"# Kandelo GNU config support\n"
KANDELO_CASES = {
    "config.sub": b"""if [ "$#" = 1 ]; then
    case "$1" in
        wasm32-kandelo | wasm32-unknown-kandelo | wasm32-kandelo-musl | wasm32-unknown-kandelo-musl | \\
        wasm64-kandelo | wasm64-unknown-kandelo | wasm64-kandelo-musl | wasm64-unknown-kandelo-musl)
            printf '%s-unknown-kandelo-musl\\n' "${1%%-*}"
            exit 0 ;;
    esac
fi
""",
    "config.guess": b"""if [ "$#" = 0 ] && [ "$(uname -s 2>/dev/null)" = Kandelo ]; then
    kandelo_machine=$(uname -m 2>/dev/null)
    case "$kandelo_machine" in
        wasm32 | wasm64)
            printf '%s-unknown-kandelo-musl\\n' "$kandelo_machine"
            exit 0 ;;
    esac
fi
""",
}


def refresh(path: Path, support: bytes) -> None:
    mode = path.lstat().st_mode
    if not stat.S_ISREG(mode):
        return
    original = path.read_bytes()
    shebang, newline, body = original.partition(b"\n")
    if not shebang.startswith(b"#!") or not newline:
        return
    if MARKER in body or b"Free Software Foundation" not in body[:1024]:
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as output:
        temporary = Path(output.name)
    try:
        temporary.write_bytes(shebang + newline + MARKER + support + b"\n" + body)
        temporary.chmod(stat.S_IMODE(mode))
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


def refresh_tree(root: Path) -> None:
    for directory, _, files in os.walk(root):
        for name in KANDELO_CASES.keys() & files:
            refresh(Path(directory) / name, KANDELO_CASES[name])


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: refresh-gnu-config.py SOURCE-DIRECTORY")
    source = Path(sys.argv[1]).resolve(strict=True)
    if not source.is_dir():
        sys.exit(f"not a source directory: {source}")
    refresh_tree(source)
