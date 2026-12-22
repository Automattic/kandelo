#!/usr/bin/env bash
set -euo pipefail

# Build CPython for Kandelo through the package/resolver contract.
#
# A direct developer build uses this package directory for scratch and mirrors
# outputs into local-binaries. Resolver and package callers provide isolated,
# caller-owned work/output directories; in that mode this script does not write
# generated state into the reviewed checkout or its local-binaries mirror.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
source "$REPO_ROOT/sdk/activate.sh"
PYTHON_VERSION="$WASM_POSIX_DEP_VERSION"

PYTHON_MAJOR_MINOR="$(printf '%s\n' "$PYTHON_VERSION" | awk -F. '{print $1 "." $2}')"
SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"
PACKAGE_NAME="${WASM_POSIX_DEP_NAME:-cpython}"
TARGET_ARCH="${WASM_POSIX_DEP_TARGET_ARCH:-wasm32}"

case "$TARGET_ARCH" in
    wasm32) ;;
    *)
        echo "ERROR: CPython currently supports only wasm32 (got $TARGET_ARCH)" >&2
        exit 2
        ;;
esac

WORK_DIR="${WASM_POSIX_DEP_WORK_DIR:-$SCRIPT_DIR}"
OUT_DIR="${WASM_POSIX_DEP_OUT_DIR:-$SCRIPT_DIR/bin}"
SRC_DIR="$WORK_DIR/cpython-src"
SOURCE_MARKER="$SRC_DIR/.kandelo-cpython-version"
HOST_BUILD_DIR="$WORK_DIR/cpython-host-build"
CROSS_BUILD_DIR="$WORK_DIR/cpython-cross-build"
RUNTIME_STAGE="$WORK_DIR/python-runtime-stage"
DOWNLOAD_DIR="$WORK_DIR/downloads"
SOURCE_SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot}"
GUEST_PREFIX="${WASM_POSIX_DEP_GUEST_PREFIX:-/usr}"
STABLE_SOURCE="/usr/src/cpython-${PYTHON_VERSION}"

mkdir -p "$WORK_DIR" "$OUT_DIR" "$DOWNLOAD_DIR"

# Worktree-local SDK on PATH (no global npm link required).
# shellcheck source=/dev/null

for tool in wasm32posix-cc wasm32posix-ar wasm-objdump; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "ERROR: required CPython build tool is unavailable: $tool" >&2
        exit 1
    fi
done

if [ ! -f "$SOURCE_SYSROOT/lib/libc.a" ]; then
    echo "ERROR: sysroot not found at $SOURCE_SYSROOT. Run scripts/build-musl.sh first." >&2
    exit 1
fi

# CPython's WASI configure path names three empty emulation archives. A sealed
# publisher exposes the reviewed sysroot read-only, so augment a private copy
# rather than mutating that trusted input.
SYSROOT="$SOURCE_SYSROOT"
if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ]; then
    SYSROOT="$WORK_DIR/cpython-sysroot"
    rm -rf "$SYSROOT"
    mkdir -p "$SYSROOT"
    cp -a "$SOURCE_SYSROOT/." "$SYSROOT/"
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
        export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
        export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
    fi
fi
export WASM_POSIX_SYSROOT="$SYSROOT"

for lib in \
    libwasi-emulated-signal.a \
    libwasi-emulated-getpid.a \
    libwasi-emulated-process-clocks.a; do
    if [ ! -f "$SYSROOT/lib/$lib" ]; then
        wasm32posix-ar rcs "$SYSROOT/lib/$lib"
    fi
done

# Resolver-provided dependency roots are authoritative. Direct builds may ask
# the resolver, but Formula builds must never rediscover undeclared state.
ZLIB_PREFIX="${WASM_POSIX_DEP_ZLIB_DIR:-}"
if [ -z "$ZLIB_PREFIX" ]; then
    HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
    echo "==> Resolving zlib through the package resolver..."
    ZLIB_PREFIX="$(
        cd "$REPO_ROOT"
        cargo run -p xtask --target "$HOST_TARGET" --quiet -- build-deps resolve zlib
    )"
fi
if [ ! -f "$ZLIB_PREFIX/lib/libz.a" ]; then
    echo "ERROR: zlib dependency is missing lib/libz.a: $ZLIB_PREFIX" >&2
    exit 1
fi
echo "==> zlib at $ZLIB_PREFIX"

READLINE_PREFIX="${WASM_POSIX_DEP_READLINE_DIR:-}"
if [ -z "$READLINE_PREFIX" ]; then
    HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
    echo "==> Resolving readline through the package resolver..."
    READLINE_PREFIX="$(
        cd "$REPO_ROOT"
        cargo run -p xtask --target "$HOST_TARGET" --quiet -- build-deps resolve readline
    )"
fi
if [ ! -f "$READLINE_PREFIX/lib/libreadline.a" ]; then
    echo "ERROR: readline dependency is missing lib/libreadline.a: $READLINE_PREFIX" >&2
    exit 1
fi
echo "==> readline at $READLINE_PREFIX"

NCURSES_PREFIX="${WASM_POSIX_DEP_NCURSES_DIR:-}"
if [ -z "$NCURSES_PREFIX" ]; then
    HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
    echo "==> Resolving ncurses through the package resolver..."
    NCURSES_PREFIX="$(
        cd "$REPO_ROOT"
        cargo run -p xtask --target "$HOST_TARGET" --quiet -- build-deps resolve ncurses
    )"
fi
for lib in libtinfow.a libncursesw.a libpanelw.a; do
    if [ ! -f "$NCURSES_PREFIX/lib/$lib" ]; then
        echo "ERROR: ncurses dependency is missing lib/$lib: $NCURSES_PREFIX" >&2
        exit 1
    fi
done
echo "==> ncurses at $NCURSES_PREFIX"

SQLITE_PREFIX="${WASM_POSIX_DEP_SQLITE_DIR:-}"
if [ -z "$SQLITE_PREFIX" ]; then
    HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
    echo "==> Resolving sqlite through the package resolver..."
    SQLITE_PREFIX="$(
        cd "$REPO_ROOT"
        cargo run -p xtask --target "$HOST_TARGET" --quiet -- build-deps resolve sqlite
    )"
fi
if [ ! -f "$SQLITE_PREFIX/lib/libsqlite3.a" ]; then
    echo "ERROR: sqlite dependency is missing lib/libsqlite3.a: $SQLITE_PREFIX" >&2
    exit 1
fi
echo "==> sqlite at $SQLITE_PREFIX"

if [ -d "$SRC_DIR" ] && [ "$(cat "$SOURCE_MARKER" 2>/dev/null || true)" != "$PYTHON_VERSION" ]; then
    echo "==> CPython source version changed; discarding stale caller-owned builds..."
    rm -rf "$SRC_DIR" "$HOST_BUILD_DIR" "$CROSS_BUILD_DIR" "$RUNTIME_STAGE"
fi

kandelo_package_stage_primary_source cpython "$SRC_DIR" "$WORK_DIR"

# Upstream's WASI target assumes no processes. Kandelo's libc exposes real
# fork/exec; enable the ordinary subprocess module using those capabilities.
if ! grep -q "Kandelo uses the WASI configure target" "$SRC_DIR/Lib/subprocess.py"; then
    kandelo_package_git_apply_patch "$SRC_DIR" "$SCRIPT_DIR/posix-subprocess.patch"
fi
# Upstream's WASI target also declares fcntl, pwd, grp, mmap, termios,
# resource, syslog, _multiprocessing, _posixshmem and curses unavailable
# ("WASI SDK 15.0 does not support file locking, mmap, and more"; pwd and
# grp are stubs there). Kandelo's libc provides those interfaces, so
# configure's usual checks decide the modules instead. Meson needs fcntl
# for its build-directory lock and pwd for `meson install` as root.
if ! grep -q "Kandelo's POSIX libc provides file locking" "$SRC_DIR/configure"; then
    kandelo_package_git_apply_patch "$SRC_DIR" "$SCRIPT_DIR/posix-libc-modules.patch"
fi

printf '%s\n' "$PYTHON_VERSION" > "$SOURCE_MARKER"

BUILD_TRIPLET="$("$SRC_DIR/config.guess")"
if [ -z "$BUILD_TRIPLET" ]; then
    echo "ERROR: CPython config.guess returned an empty native build triplet" >&2
    exit 1
fi

# CPython's cross build runs native generators. Build those from the same
# verified source under the caller-owned work root.
if [ ! -x "$HOST_BUILD_DIR/python" ] && [ ! -x "$HOST_BUILD_DIR/python.exe" ]; then
    echo "==> Building native CPython generators ($BUILD_TRIPLET)..."
    mkdir -p "$HOST_BUILD_DIR"
    (
        cd "$HOST_BUILD_DIR"
        CONFIG_SITE=/dev/null \
        py_cv_module__ctypes=n/a \
        py_cv_module__ctypes_test=n/a \
        py_cv_module__bz2=n/a \
        py_cv_module__dbm=n/a \
        py_cv_module_readline=n/a \
        py_cv_module_zlib=n/a \
        "$SRC_DIR/configure" \
            --prefix="$HOST_BUILD_DIR/install" \
            --without-ensurepip \
            --disable-test-modules
        make -j"${WASM_POSIX_BUILD_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu)}"
    )
fi

if [ -x "$HOST_BUILD_DIR/python.exe" ]; then
    HOST_PYTHON="$HOST_BUILD_DIR/python.exe"
else
    HOST_PYTHON="$HOST_BUILD_DIR/python"
fi
"$HOST_PYTHON" --version

PREFIX_MAPS="-ffile-prefix-map=$SRC_DIR=$STABLE_SOURCE"
PREFIX_MAPS="$PREFIX_MAPS -fdebug-prefix-map=$SRC_DIR=$STABLE_SOURCE"
PREFIX_MAPS="$PREFIX_MAPS -fmacro-prefix-map=$SRC_DIR=$STABLE_SOURCE"
PREFIX_MAPS="$PREFIX_MAPS -ffile-prefix-map=$WORK_DIR=/usr/src/kandelo-build/cpython"
PREFIX_MAPS="$PREFIX_MAPS -fdebug-prefix-map=$WORK_DIR=/usr/src/kandelo-build/cpython"
PREFIX_MAPS="$PREFIX_MAPS -fmacro-prefix-map=$WORK_DIR=/usr/src/kandelo-build/cpython"
PREFIX_MAPS="$PREFIX_MAPS -ffile-prefix-map=$REPO_ROOT=/usr/src/kandelo"
PREFIX_MAPS="$PREFIX_MAPS -fdebug-prefix-map=$REPO_ROOT=/usr/src/kandelo"
PREFIX_MAPS="$PREFIX_MAPS -fmacro-prefix-map=$REPO_ROOT=/usr/src/kandelo"

# Upstream's WASI target also turns pymalloc off unless asked (configure.ac:
# "default to yes except for wasm32-emscripten and wasm32-wasi"). Every
# small object is then a libc allocation, and musl's mallocng maps and
# unmaps its groups as they fill and empty; on Kandelo each of those is a
# kernel round trip. Kandelo's libc has anonymous mmap, so pymalloc's
# arenas (256 KiB on a 32-bit target, taken with mmap and returned with
# munmap) work as they do on other POSIX targets. --with-pymalloc below
# restores the default every non-WebAssembly target gets.
echo "==> Configuring CPython for wasm32-posix..."
mkdir -p "$CROSS_BUILD_DIR"
if [ ! -f "$CROSS_BUILD_DIR/Makefile" ]; then
    (
        cd "$CROSS_BUILD_DIR"
        WASM_POSIX_SDK_CONFIG_SITE="$REPO_ROOT/sdk/config.site" \
        CONFIG_SITE="$SCRIPT_DIR/config.site-wasm32-posix" \
        PKG_CONFIG_PATH="$ZLIB_PREFIX/lib/pkgconfig:$SQLITE_PREFIX/lib/pkgconfig" \
        CC=wasm32posix-cc \
        CXX=wasm32posix-c++ \
        AR=wasm32posix-ar \
        RANLIB=wasm32posix-ranlib \
        NM=wasm32posix-nm \
        STRIP=wasm32posix-strip \
        PKG_CONFIG=wasm32posix-pkg-config \
        LIBREADLINE_CFLAGS="-I$READLINE_PREFIX/include" \
        LIBREADLINE_LIBS="-L$READLINE_PREFIX/lib -L$NCURSES_PREFIX/lib -lreadline -lhistory -ltinfow" \
        CURSES_CFLAGS="-I$NCURSES_PREFIX/include" \
        CURSES_LIBS="-L$NCURSES_PREFIX/lib -lncursesw -ltinfow" \
        PANEL_CFLAGS="-I$NCURSES_PREFIX/include" \
        PANEL_LIBS="-L$NCURSES_PREFIX/lib -lpanelw" \
        py_cv_module__ssl=n/a \
        py_cv_module__hashlib=n/a \
        py_cv_module__decimal=n/a \
        py_cv_module__ctypes=n/a \
        py_cv_module__ctypes_test=n/a \
        py_cv_module__bz2=n/a \
        py_cv_module__lzma=n/a \
        py_cv_module__tkinter=n/a \
        py_cv_module__dbm=n/a \
        py_cv_module__gdbm=n/a \
        "$SRC_DIR/configure" \
            --host=wasm32-unknown-wasi \
            --build="$BUILD_TRIPLET" \
            --with-build-python="$HOST_PYTHON" \
            --without-ensurepip \
            --disable-test-modules \
            --disable-shared \
            --without-mimalloc \
            --with-pymalloc \
            --with-suffix=.wasm \
            --with-readline=readline \
            --prefix="$GUEST_PREFIX" \
            CFLAGS="-O2 -gline-tables-only -fdebug-compilation-dir=$STABLE_SOURCE $PREFIX_MAPS -D_WASI_EMULATED_SIGNAL -D_WASI_EMULATED_PROCESS_CLOCKS" \
            CPPFLAGS="-I$ZLIB_PREFIX/include -I$READLINE_PREFIX/include -I$SQLITE_PREFIX/include" \
            LDFLAGS="-L$ZLIB_PREFIX/lib -L$READLINE_PREFIX/lib -L$NCURSES_PREFIX/lib -L$SQLITE_PREFIX/lib"
    )
fi

# CPython's generated getpath object embeds Makefile VPATH as a literal rather
# than a compiler source path, so prefix-map flags cannot rewrite it. Replace
# only that compile-time macro with the stable reviewed-source identity; leave
# Make's real VPATH untouched so the out-of-tree build still locates sources.
"$HOST_PYTHON" - "$CROSS_BUILD_DIR/Makefile" "$STABLE_SOURCE" <<'PY'
from pathlib import Path
import sys

makefile = Path(sys.argv[1])
stable_source = sys.argv[2]
text = makefile.read_text()
needle = "-DVPATH='\"$(VPATH)\"'"
replacement = f"-DVPATH='\"{stable_source}\"'"
if text.count(needle) == 1 and replacement not in text:
    makefile.write_text(text.replace(needle, replacement))
elif text.count(replacement) != 1:
    raise SystemExit(f"expected exactly one CPython getpath VPATH define in {makefile}")
PY

echo "==> Building CPython wasm32 runtime..."
(
    cd "$CROSS_BUILD_DIR"
    # CPython's generic WASI target forces --stack-first and its own initial
    # memory size through CONFIGURE_LDFLAGS_NODIST. Kandelo's SDK owns the
    # executable memory layout, stack floor, global base, and maximum instead;
    # mixing both contracts is rejected by wasm-ld. Preserve ordinary caller
    # LDFLAGS while dropping only that target-specific generated override.
    make CONFIGURE_LDFLAGS_NODIST= \
        -j"${WASM_POSIX_BUILD_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu)}"
)

RAW_PYTHON="$CROSS_BUILD_DIR/python.wasm"
if [ ! -f "$RAW_PYTHON" ]; then
    RAW_PYTHON="$CROSS_BUILD_DIR/python"
fi
if [ ! -f "$RAW_PYTHON" ]; then
    echo "ERROR: CPython build did not produce python.wasm" >&2
    exit 1
fi

# Do not optimize or instrument here. The output's fork profile in
# package.toml (`pre = "O2"`, `resume`) has the shared installer below run
# wasm-opt -O2 and then fork instrumentation on this link, so the profile,
# not this script, chooses how its forks resume
# (docs/package-management.md, "fork_optimization").
FINAL_PYTHON="$WORK_DIR/python.wasm"
cp "$RAW_PYTHON" "$FINAL_PYTHON"
chmod 0755 "$FINAL_PYTHON"

# Validate the exact bytes that leave the source-build realm.
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/wasm-artifact-guards.sh"
wasm_require_no_legacy_asyncify "$FINAL_PYTHON"
EXPECTED_ABI="$(wasm_current_abi_version "$REPO_ROOT")"
ARTIFACT_ABI="$(wasm_extract_abi_version "$FINAL_PYTHON")"
if [ -z "$EXPECTED_ABI" ] || [ "$ARTIFACT_ABI" != "$EXPECTED_ABI" ]; then
    echo "ERROR: CPython artifact ABI ${ARTIFACT_ABI:-missing} does not match $EXPECTED_ABI" >&2
    exit 1
fi
if ! wasm_imports_kernel_fork "$FINAL_PYTHON"; then
    echo "ERROR: CPython exposes os.fork but the linked runtime does not import kernel.kernel_fork" >&2
    exit 1
fi
# The installer instruments the link and checks the instrumentation.

# Package the complete runtime library, excluding only CPython's upstream test
# suites and generated bytecode. Keep optional-module Python sources: imports
# then report the truthful missing native extension rather than silently hiding
# an otherwise available standard-library package.
rm -rf "$RUNTIME_STAGE"
mkdir -p "$RUNTIME_STAGE/lib/python${PYTHON_MAJOR_MINOR}" "$RUNTIME_STAGE/share/licenses/cpython"
"$HOST_PYTHON" - "$SRC_DIR/Lib" "$RUNTIME_STAGE/lib/python${PYTHON_MAJOR_MINOR}" <<'PY'
from pathlib import Path
import shutil
import sys

source = Path(sys.argv[1])
destination = Path(sys.argv[2])
excluded = {"__pycache__", "test", "tests"}
for path in sorted(source.rglob("*"), key=lambda item: item.as_posix()):
    relative = path.relative_to(source)
    if any(part in excluded for part in relative.parts):
        continue
    target = destination / relative
    if path.is_dir():
        target.mkdir(parents=True, exist_ok=True)
    elif path.is_file() and path.suffix not in {".pyc", ".pyo"}:
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, target)
PY
cp "$SRC_DIR/LICENSE" "$RUNTIME_STAGE/share/licenses/cpython/LICENSE"

# `make install` always creates the extension-module directory
# (DESTSHARED, lib/pythonX.Y/lib-dynload), even when every module is
# built in, as here. CPython's Modules/getpath.py takes that directory as
# the exec_prefix landmark: without it, every launch that does not set
# PYTHONHOME warns "Could not find platform dependent libraries
# <exec_prefix>". Ship the same empty directory upstream installs.
DYNLOAD_DIR="lib/python${PYTHON_MAJOR_MINOR}/lib-dynload"
mkdir -p "$RUNTIME_STAGE/$DYNLOAD_DIR"

RUNTIME_ZIP="$WORK_DIR/python-runtime.zip"
rm -f "$RUNTIME_ZIP"
python3.14 - "$RUNTIME_STAGE" "$RUNTIME_ZIP" "$DYNLOAD_DIR" <<'PY'
from pathlib import Path
import stat
import sys
import zipfile

root = Path(sys.argv[1])
output = Path(sys.argv[2])
dynload = sys.argv[3]
timestamp = (2023, 11, 14, 22, 13, 20)
with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_ZSTANDARD, strict_timestamps=True) as archive:
    # A ZIP carries an empty directory only as an explicit entry.
    info = zipfile.ZipInfo(dynload + "/", date_time=timestamp)
    info.create_system = 3
    info.external_attr = ((stat.S_IFDIR | 0o755) << 16) | 0x10
    info.compress_type = zipfile.ZIP_STORED
    archive.writestr(info, b"")
    for path in sorted((item for item in root.rglob("*") if item.is_file()), key=lambda item: item.as_posix()):
        relative = path.relative_to(root).as_posix()
        info = zipfile.ZipInfo(relative, date_time=timestamp)
        info.create_system = 3
        info.external_attr = (stat.S_IFREG | 0o644) << 16
        info.compress_type = zipfile.ZIP_ZSTANDARD
        info.compress_level = 9
        archive.writestr(info, path.read_bytes())
PY

echo "==> CPython outputs"
ls -lh "$FINAL_PYTHON" "$RUNTIME_ZIP"

# The common installer re-runs artifact policy before mirroring or copying into
# resolver scratch. Both filenames exactly match package.toml outputs.
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary "$PACKAGE_NAME" "$FINAL_PYTHON"
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    cp "$RUNTIME_ZIP" "$OUT_DIR/python-runtime.zip"
    echo "  installed $OUT_DIR/python-runtime.zip (resolver scratch)"
else
    install_local_runtime_file "$PACKAGE_NAME" "$RUNTIME_ZIP"
fi
