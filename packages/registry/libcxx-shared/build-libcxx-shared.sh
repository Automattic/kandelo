#!/usr/bin/env bash
# Link libc++.so from the position-independent archives of the libcxx package.
# WHY shell: it only runs the SDK's linker.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
source "$REPO_ROOT/sdk/activate.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$(kandelo_package_make_work_dir libcxx-shared)"
trap 'rm -rf "$WORK_DIR"' EXIT
LIBCXX_DIR="${WASM_POSIX_DEP_LIBCXX_DIR:?the libcxx package is required}"
cd "$WORK_DIR"

# Both archives have the unwinder.
cp "$LIBCXX_DIR/lib/libc++abi-pic.a" libc++abi.a
chmod u+w libc++abi.a
wasm32posix-ar t "$LIBCXX_DIR/lib/libc++-pic.a" | LC_ALL=C sort > members
wasm32posix-ar t libc++abi.a | LC_ALL=C sort | LC_ALL=C comm -12 members - > both
xargs wasm32posix-ar d libc++abi.a < both

# With the C driver, which adds no C++ runtime of its own. libc++abi hides
# __gxx_personality_wasm0(), which the unwinder object in each C++ library calls.
wasm32posix-cc -shared -O2 -o libc++.so -Wl,-soname,libc++.so.1 -Wl,--kandelo-table-bound-dynsym \
    -Wl,--export=__gxx_personality_wasm0 \
    -Wl,--whole-archive "$LIBCXX_DIR/lib/libc++-pic.a" libc++abi.a -Wl,--no-whole-archive

# Nothing else has the C++ runtime. Weak functions are imported as well as
# defined, so compare the names that the objects need and define. libc has
# __cxa_atexit().
wasm32posix-nm -u "$LIBCXX_DIR/lib/libc++-pic.a" libc++abi.a 2>/dev/null |
    awk '$1 == "U" && $2 ~ /^(_Z|__cxa_|_Unwind_|__gxx_|__dynamic_cast)/ {print $2}' | LC_ALL=C sort -u > needed
wasm32posix-nm --defined-only "$LIBCXX_DIR/lib/libc++-pic.a" libc++abi.a 2>/dev/null |
    awk 'NF == 3 {print $3}' | LC_ALL=C sort -u > defined
LC_ALL=C comm -23 needed defined | grep -vx __cxa_atexit > missing || true
if [ -s missing ]; then
    echo "libc++.so would lack these parts of the C++ runtime:" >&2
    cat missing >&2
    exit 1
fi

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary libcxx-shared libc++.so libcxx-shared.so
