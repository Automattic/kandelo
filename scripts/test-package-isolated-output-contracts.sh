#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT=$(git rev-parse --show-toplevel)
source "$REPO_ROOT/scripts/package-test-fixtures.sh"
TEST_ROOT=$(mktemp -d)
TEST_ROOT=$(cd "$TEST_ROOT" && pwd -P)
trap 'chmod -R u+rwX "$TEST_ROOT" 2>/dev/null || true; rm -rf "$TEST_ROOT"' EXIT

fail() {
    echo "test-package-isolated-output-contracts: $*" >&2
    exit 1
}

tree_digest() {
    local root="$1"
    tar cf - -C "$root" . | shasum -a 256 | awk '{print $1}'
}

tcl="$REPO_ROOT/packages/registry/tcl/build-tcl.sh"
grep -F 'ls -lh "$TCLSH"' "$tcl" >/dev/null ||
    fail "Tcl does not inspect the resolver-owned tclsh"
if awk '/if \[ -n "\$\{WASM_POSIX_DEP_OUT_DIR:-\}" \]; then/,/else/' \
    "$tcl" | grep -F '$SCRIPT_DIR/bin/tclsh.wasm' >/dev/null; then
    fail "Tcl resolver mode still reads a checkout-local output"
fi
awk '/if \[ -n "\$\{WASM_POSIX_DEP_OUT_DIR:-\}" \]; then/,/else/' \
    "$tcl" | grep -F 'WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto' \
    >/dev/null || fail "Tcl sealed install lacks explicit fork policy"

php="$REPO_ROOT/packages/registry/php/build-php.sh"
awk '/if \[ -n "\$\{WASM_POSIX_DEP_OUT_DIR:-\}" \]; then/,/else/' \
    "$php" | grep -F 'WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto' \
    >/dev/null || fail "PHP sealed install lacks explicit fork policy"
# PHP 8.5 builds OPcache into CLI and FPM. The prepared PHP runtime test
# checks extension_loaded("Zend OPcache") with php -n.
python3 - "$REPO_ROOT/packages/registry/php/package.toml" <<'PYTHON'
from pathlib import Path
import sys
import tomllib

package = tomllib.loads(Path(sys.argv[1]).read_text())
outputs = {output["wasm"] for output in package["outputs"]}
assert {"php.wasm", "php-fpm.wasm"} <= outputs, "PHP must publish its CLI and FPM executables"
assert "opcache.so" not in outputs, "PHP must not publish OPcache separately"
PYTHON

spidermonkey="$REPO_ROOT/packages/registry/spidermonkey/build-spidermonkey.sh"
grep -F 'if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then' \
    "$spidermonkey" >/dev/null ||
    fail "SpiderMonkey does not publish to resolver output"
grep -F 'install_local_binary spidermonkey "$BIN_DIR/js.wasm" js.wasm' \
    "$spidermonkey" >/dev/null ||
    fail "SpiderMonkey resolver output omits its declared js.wasm"
grep -F 'WASM_POSIX_DEP_WORK_DIR' "$spidermonkey" >/dev/null ||
    fail "SpiderMonkey sealed builds do not use the resolver work root"
grep -F 'WASM_POSIX_DEP_SOURCE_DIR' "$spidermonkey" >/dev/null ||
    fail "SpiderMonkey sealed builds do not use the Formula-owned source"
grep -F 'source "$REPO_ROOT/scripts/package-build-roots.sh"' \
    "$spidermonkey" >/dev/null ||
    fail "SpiderMonkey does not load the verified-source staging contract"
grep -F 'kandelo_package_stage_primary_source spidermonkey' \
    "$spidermonkey" >/dev/null ||
    fail "SpiderMonkey patches the resolver-owned source instead of a caller-owned copy"
grep -F 'WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto' \
    "$spidermonkey" >/dev/null ||
    fail "SpiderMonkey sealed install lacks explicit fork policy auto"
if grep -F 'WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled' \
    "$spidermonkey" >/dev/null; then
    fail "SpiderMonkey build still disables fork instrumentation"
fi

spidermonkey_node="$REPO_ROOT/packages/registry/spidermonkey-node/build-spidermonkey-node.sh"
spidermonkey_node_profile="$REPO_ROOT/packages/registry/spidermonkey-node/build-node-profile.sh"
grep -Fx 'bash "$SCRIPT_DIR/build-node-profile.sh"' "$spidermonkey_node" >/dev/null ||
    fail "SpiderMonkey Node does not delegate to the standard Node profile"
grep -F 'WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto install_local_binary' \
    "$spidermonkey_node_profile" >/dev/null ||
    fail "SpiderMonkey Node install lacks explicit fork policy auto"
if grep -F 'WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled' \
    "$spidermonkey_node" "$spidermonkey_node_profile" >/dev/null; then
    fail "SpiderMonkey Node build still disables fork instrumentation"
fi
for manifest in \
    "$REPO_ROOT/packages/registry/spidermonkey/package.toml" \
    "$REPO_ROOT/packages/registry/spidermonkey-node/package.toml" \
    "$REPO_ROOT/packages/registry/node/package.toml"; do
    grep -F 'fork_instrumentation = "auto"' "$manifest" >/dev/null ||
        fail "$(basename "$(dirname "$manifest")") manifest does not require fork instrumentation"
done

perl="$REPO_ROOT/packages/registry/perl/build-perl.sh"
awk '/if \[ -n "\$\{WASM_POSIX_DEP_OUT_DIR:-\}" \]; then/,/else/' \
    "$perl" | grep -F 'WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto' \
    >/dev/null || fail "Perl sealed install lacks explicit fork policy"

fake_bin="$TEST_ROOT/fake-bin"
mkdir "$fake_bin"
cat >"$fake_bin/curl" <<'SH'
#!/usr/bin/env bash
: >"${KANDELO_UNEXPECTED_CURL:?}"
exit 97
SH
chmod 0755 "$fake_bin/curl"

spidermonkey_work="$TEST_ROOT/spidermonkey-work"
spidermonkey_out="$TEST_ROOT/spidermonkey-out"
mkdir "$spidermonkey_work" "$spidermonkey_out"
spidermonkey_curl="$TEST_ROOT/spidermonkey-curl"
if env \
    PATH="$fake_bin:$PATH" \
    KANDELO_UNEXPECTED_CURL="$spidermonkey_curl" \
    WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
    WASM_POSIX_DEP_WORK_DIR="$spidermonkey_work" \
    WASM_POSIX_DEP_OUT_DIR="$spidermonkey_out" \
    WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
    bash "$spidermonkey" >"$TEST_ROOT/spidermonkey-missing.out" \
        2>"$TEST_ROOT/spidermonkey-missing.err"; then
    fail "SpiderMonkey accepted missing SourceOnly source authority"
fi
grep -E 'spidermonkey source-only resolver (archive|source directory) is empty' \
    "$TEST_ROOT/spidermonkey-missing.err" >/dev/null ||
    fail "SpiderMonkey missing SourceOnly authority did not fail at admission"
[ ! -e "$spidermonkey_curl" ] ||
    fail "SpiderMonkey fetched before rejecting missing SourceOnly authority"
[ -z "$(find "$spidermonkey_work" -mindepth 1 -print -quit)" ] ||
    fail "SpiderMonkey mutated work state before rejecting missing SourceOnly authority"

# Exercise the successful SourceOnly path with a tiny source tree.  The fake
# patch and mach boundaries make a dead staging call, or resetting SRC_DIR to
# the resolver-owned source after staging, fail observably without compiling
# SpiderMonkey again.
spidermonkey_valid_source="$TEST_ROOT/spidermonkey-valid-source"
spidermonkey_valid_work="$TEST_ROOT/spidermonkey-valid-work"
spidermonkey_valid_out="$TEST_ROOT/spidermonkey-valid-out"
spidermonkey_valid_sysroot="$TEST_ROOT/spidermonkey-valid-sysroot"
spidermonkey_valid_libcxx="$TEST_ROOT/spidermonkey-valid-libcxx"
spidermonkey_valid_openssl="$TEST_ROOT/spidermonkey-valid-openssl"
spidermonkey_valid_zlib="$TEST_ROOT/spidermonkey-valid-zlib"
spidermonkey_valid_zstd="$TEST_ROOT/spidermonkey-valid-zstd"
spidermonkey_valid_archive="$TEST_ROOT/spidermonkey-valid.source.tar.xz"
spidermonkey_patch_marker="$TEST_ROOT/spidermonkey-valid-patch"
spidermonkey_mach_marker="$TEST_ROOT/spidermonkey-valid-mach"
mkdir -p \
    "$spidermonkey_valid_source/js/src/shell" \
    "$spidermonkey_valid_work" \
    "$spidermonkey_valid_out" \
    "$spidermonkey_valid_sysroot/lib" \
    "$spidermonkey_valid_libcxx/lib" \
    "$spidermonkey_valid_libcxx/include/c++/v1" \
    "$spidermonkey_valid_openssl/lib" \
    "$spidermonkey_valid_openssl/include" \
    "$spidermonkey_valid_zlib/lib" \
    "$spidermonkey_valid_zlib/include" \
    "$spidermonkey_valid_zstd/lib" \
    "$spidermonkey_valid_zstd/include"
printf 'sealed-source\n' >"$spidermonkey_valid_source/source-marker"
cat >"$spidermonkey_valid_source/mach" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[ "$PWD" = "${KANDELO_EXPECTED_STAGED_SOURCE:?}" ] || exit 91
[ "$(cat source-marker)" = staged-copy ] || exit 92
[ "$(cat "${KANDELO_EXPECTED_SEALED_SOURCE:?}/source-marker")" = sealed-source ] || exit 93
obj_dir="$(sed -n 's/^mk_add_options MOZ_OBJDIR=//p' "${MOZCONFIG:?}")"
[ -n "$obj_dir" ] || exit 94
mkdir -p "$obj_dir/dist/bin"
printf '\000asm\001\000\000\000' >"$obj_dir/dist/bin/js.wasm"
: >"${KANDELO_VALID_MACH_MARKER:?}"
SH
chmod 0555 "$spidermonkey_valid_source/mach"
chmod -R a-w "$spidermonkey_valid_source"
: >"$spidermonkey_valid_archive"
for file in \
    "$spidermonkey_valid_sysroot/lib/libc.a" \
    "$spidermonkey_valid_libcxx/lib/libc++.a" \
    "$spidermonkey_valid_libcxx/lib/libc++abi.a" \
    "$spidermonkey_valid_openssl/lib/libssl.a" \
    "$spidermonkey_valid_openssl/lib/libcrypto.a" \
    "$spidermonkey_valid_zlib/lib/libz.a" \
    "$spidermonkey_valid_zstd/lib/libzstd.a"; do
    : >"$file"
done
spidermonkey_valid_sysroot_before="$(tree_digest "$spidermonkey_valid_sysroot")"
cat >"$fake_bin/patch" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
dest=""
dry_run=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        -d) shift; dest="${1:-}" ;;
        --dry-run) dry_run=1 ;;
    esac
    shift
done
[ "$dest" = "${KANDELO_EXPECTED_STAGED_SOURCE:?}" ] || exit 95
[ "$(cat "${KANDELO_EXPECTED_SEALED_SOURCE:?}/source-marker")" = sealed-source ] || exit 96
# The tiny source tree has no upstream files. Model a clean patch without
# changing the marker on the dry run.
if [ "$dry_run" -eq 0 ]; then
    printf 'staged-copy\n' >"$dest/source-marker"
    : >"${KANDELO_VALID_PATCH_MARKER:?}"
fi
SH
chmod 0755 "$fake_bin/patch"
env \
    PATH="$fake_bin:$PATH" \
    KANDELO_EXPECTED_SEALED_SOURCE="$spidermonkey_valid_source" \
    KANDELO_EXPECTED_STAGED_SOURCE="$spidermonkey_valid_work/spidermonkey-source" \
    KANDELO_VALID_PATCH_MARKER="$spidermonkey_patch_marker" \
    KANDELO_VALID_MACH_MARKER="$spidermonkey_mach_marker" \
    WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
    WASM_POSIX_DEP_WORK_DIR="$spidermonkey_valid_work" \
    WASM_POSIX_DEP_OUT_DIR="$spidermonkey_valid_out" \
    WASM_POSIX_DEP_SOURCE_DIR="$spidermonkey_valid_source" \
    WASM_POSIX_DEP_SOURCE_ARCHIVE="$spidermonkey_valid_archive" \
    WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
    WASM_POSIX_SYSROOT="$spidermonkey_valid_sysroot" \
    WASM_POSIX_DEP_LIBCXX_DIR="$spidermonkey_valid_libcxx" \
    WASM_POSIX_DEP_OPENSSL_DIR="$spidermonkey_valid_openssl" \
    WASM_POSIX_DEP_ZLIB_DIR="$spidermonkey_valid_zlib" \
    WASM_POSIX_DEP_LIBZSTD_DIR="$spidermonkey_valid_zstd" \
    bash "$spidermonkey" >"$TEST_ROOT/spidermonkey-valid.out" \
        2>"$TEST_ROOT/spidermonkey-valid.err" || {
        cat "$TEST_ROOT/spidermonkey-valid.err" >&2
        fail "SpiderMonkey valid SourceOnly staging fixture failed"
    }
[ -f "$spidermonkey_patch_marker" ] ||
    fail "SpiderMonkey valid path did not reach the staged-source patch boundary"
[ -f "$spidermonkey_mach_marker" ] ||
    fail "SpiderMonkey valid path did not build from the staged source"
[ "$(cat "$spidermonkey_valid_source/source-marker")" = sealed-source ] ||
    fail "SpiderMonkey valid path mutated the resolver-owned source"
[ "$(cat "$spidermonkey_valid_work/spidermonkey-source/source-marker")" = staged-copy ] ||
    fail "SpiderMonkey valid path did not mutate its caller-owned source copy"
[ -f "$spidermonkey_valid_out/js.wasm" ] ||
    fail "SpiderMonkey valid SourceOnly path did not publish its declared output"
[ ! -e "$spidermonkey_valid_out/node.wasm" ] ||
    fail "SpiderMonkey valid SourceOnly path published another package's output"
spidermonkey_valid_sysroot_after="$(tree_digest "$spidermonkey_valid_sysroot")"
[ "$spidermonkey_valid_sysroot_after" = "$spidermonkey_valid_sysroot_before" ] ||
    fail "SpiderMonkey SourceOnly build mutated its shared SDK sysroot"
spidermonkey_private_sysroot="$(find "$spidermonkey_valid_work" -mindepth 1 -maxdepth 1 \
    -type d -name '.kandelo-spidermonkey-sysroot.*' -print -quit)"
[ -n "$spidermonkey_private_sysroot" ] ||
    fail "SpiderMonkey SourceOnly build did not create a work-owned private sysroot"
[ -L "$spidermonkey_private_sysroot/lib/libc++.a" ] ||
    fail "SpiderMonkey private sysroot omitted the libcxx overlay"
[ -L "$spidermonkey_private_sysroot/lib/libssl.a" ] ||
    fail "SpiderMonkey private sysroot omitted the OpenSSL overlay"
[ -L "$spidermonkey_private_sysroot/lib/libz.a" ] ||
    fail "SpiderMonkey private sysroot omitted the zlib overlay"

perl_work="$TEST_ROOT/perl-work"
perl_out="$TEST_ROOT/perl-out"
perl_source="$TEST_ROOT/perl-source"
perl_git="$TEST_ROOT/perl-cross"
perl_archive="$TEST_ROOT/perl.tar.gz"
mkdir "$perl_work" "$perl_out" "$perl_source" "$perl_git"
: >"$perl_archive"
for perl_case in missing mismatch; do
    perl_curl="$TEST_ROOT/perl-$perl_case-curl"
    perl_args=(
        PATH="$fake_bin:$PATH"
        KANDELO_UNEXPECTED_CURL="$perl_curl"
        WASM_POSIX_RESOLUTION_POLICY=source-only-v1
        WASM_POSIX_DEP_WORK_DIR="$perl_work"
        WASM_POSIX_DEP_OUT_DIR="$perl_out"
        WASM_POSIX_DEP_SOURCE_DIR="$perl_source"
        WASM_POSIX_DEP_SOURCE_ARCHIVE="$perl_archive"
        WASM_POSIX_DEP_TARGET_ARCH=wasm32
    )
    if [ "$perl_case" = mismatch ]; then
        perl_args+=(
            WASM_POSIX_BUILD_GIT_PERL_CROSS_DIR="$perl_git"
            WASM_POSIX_BUILD_GIT_PERL_CROSS_COMMIT=0000000000000000000000000000000000000000
        )
    fi
    if env "${perl_args[@]}" bash "$perl" \
        >"$TEST_ROOT/perl-$perl_case.out" \
        2>"$TEST_ROOT/perl-$perl_case.err"; then
        fail "Perl accepted $perl_case SourceOnly perl-cross authority"
    fi
    grep -F 'Perl SourceOnly requires the exact perl_cross Git input' \
        "$TEST_ROOT/perl-$perl_case.err" >/dev/null ||
        fail "Perl $perl_case Git input did not fail at admission"
    [ ! -e "$perl_curl" ] ||
        fail "Perl fetched before rejecting $perl_case Git input authority"
done

# A small successful sealed install binds Perl's explicit `auto` policy to the
# real install call.  If the assignment is detached or moved to an irrelevant
# command, install-local-binary rejects the otherwise-valid fixture Wasm.
perl_valid_work="$TEST_ROOT/perl-valid-work"
perl_valid_out="$TEST_ROOT/perl-valid-out"
perl_valid_git="$TEST_ROOT/perl-valid-cross"
perl_valid_sysroot="$TEST_ROOT/perl-valid-sysroot"
perl_valid_repo="$TEST_ROOT/perl-valid-repo"
perl_policy_marker="$TEST_ROOT/perl-valid-policy"
perl_fixture_version="$(awk -F '"' '/^version[[:space:]]*=/ { print $2; exit }' \
    "$REPO_ROOT/packages/registry/perl/package.toml")"
[ -n "$perl_fixture_version" ] || fail "Perl manifest has no version"
mkdir -p \
    "$perl_valid_work/source" "$perl_valid_out" "$perl_valid_git" \
    "$perl_valid_sysroot/lib" \
    "$perl_valid_repo/packages/registry/perl" "$perl_valid_repo/scripts" \
    "$perl_valid_repo/sdk" "$perl_valid_repo/images/vfs/scripts"
cp "$perl" "$perl_valid_repo/packages/registry/perl/build-perl.sh"
package_test_copy_recipe "$REPO_ROOT" "$perl_valid_repo" perl
cp "$REPO_ROOT/images/vfs/scripts/create-deterministic-zip.sh" \
    "$perl_valid_repo/images/vfs/scripts/"
cat >"$perl_valid_repo/sdk/activate.sh" <<'SH'
#!/usr/bin/env bash
:
SH
cat >"$perl_valid_repo/scripts/install-local-binary.sh" <<'SH'
#!/usr/bin/env bash
source "${KANDELO_REAL_INSTALL_SCRIPT:?}"
eval "$(declare -f install_local_binary | sed \
    '1s/install_local_binary/_kandelo_real_install_local_binary/')"
install_local_binary() {
    if [ "${WASM_POSIX_INSTALL_FORK_INSTRUMENTATION:-}" != auto ]; then
        echo "fixture: Perl install did not bind fork policy auto" >&2
        return 98
    fi
    : >"${KANDELO_PERL_POLICY_MARKER:?}"
    _kandelo_real_install_local_binary "$@"
}
SH
printf '\000asm\001\000\000\000' >"$perl_valid_work/source/perl"
: >"$perl_valid_work/source/config.sh"
: >"$perl_valid_sysroot/lib/libc.a"
cat >"$fake_bin/make" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[ -f ./perl ] || exit 97
# The real recipe now publishes its installed standard library as well as
# perl.wasm. Model that install in the caller's work root and let the real ZIP
# builder package it; do not skip the recipe's runtime-output validation.
if [ "${1:-}" = install.perl ]; then
    stage=""
    for arg in "$@"; do
        case "$arg" in DESTDIR=*) stage="${arg#DESTDIR=}" ;; esac
    done
    [ "$stage" = "$WASM_POSIX_DEP_WORK_DIR/install-stage" ] || exit 96
    archlib="$stage/usr/lib/perl5/${WASM_POSIX_DEP_VERSION:?}/fixture-arch"
    mkdir -p "$archlib"
    printf 'package XSLoader; 1;\n' > "$archlib/XSLoader.pm"
    # The recipe also publishes Perl's own tools and requires shasum.
    mkdir -p "$stage/usr/bin"
    printf '#!/usr/bin/perl\n' > "$stage/usr/bin/shasum"
fi
exit 0
SH
chmod 0755 "$fake_bin/make"
cat >"$fake_bin/wasm32posix-cc" <<'SH'
#!/usr/bin/env bash
exit 0
SH
chmod 0755 "$fake_bin/wasm32posix-cc"
env \
    PATH="$fake_bin:$PATH" \
    KANDELO_REAL_INSTALL_SCRIPT="$REPO_ROOT/scripts/install-local-binary.sh" \
    KANDELO_PERL_POLICY_MARKER="$perl_policy_marker" \
    WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
    WASM_POSIX_DEP_WORK_DIR="$perl_valid_work" \
    WASM_POSIX_DEP_OUT_DIR="$perl_valid_out" \
    WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
    WASM_POSIX_DEP_VERSION="$perl_fixture_version" \
    WASM_POSIX_SYSROOT="$perl_valid_sysroot" \
    WASM_POSIX_BUILD_GIT_PERL_CROSS_DIR="$perl_valid_git" \
    WASM_POSIX_BUILD_GIT_PERL_CROSS_COMMIT=0cc3a1c5432cab8f121f7a629f61893713e7d27a \
    bash "$perl_valid_repo/packages/registry/perl/build-perl.sh" \
        >"$TEST_ROOT/perl-valid.out" \
        2>"$TEST_ROOT/perl-valid.err" || {
        cat "$TEST_ROOT/perl-valid.out" >&2
        cat "$TEST_ROOT/perl-valid.err" >&2
        fail "Perl valid SourceOnly fork-policy fixture failed"
    }
[ -f "$perl_valid_out/perl.wasm" ] ||
    fail "Perl valid SourceOnly path did not publish perl.wasm"
[ -f "$perl_policy_marker" ] ||
    fail "Perl valid SourceOnly install did not execute with fork policy auto"
[ -s "$perl_valid_out/perl-runtime.zip" ] ||
    fail "Perl valid SourceOnly path did not publish its runtime archive"
[ "$(python3.14 -c 'import sys, zipfile; sys.stdout.buffer.write(zipfile.ZipFile(sys.argv[1]).read(sys.argv[2]))' \
    "$perl_valid_out/perl-runtime.zip" \
    "lib/perl5/$perl_fixture_version/fixture-arch/XSLoader.pm")" = \
    'package XSLoader; 1;' ] ||
    fail "Perl runtime archive omitted the installed fixture module"

msmtpd="$REPO_ROOT/packages/registry/msmtpd/build-msmtpd.sh"
msmtpd_source='https://snapshot.debian.org/archive/debian/20251129T142942Z/pool/main/m/msmtp/msmtp_1.8.32.orig.tar.xz'
grep -F 'kandelo_package_load_source_metadata "$SCRIPT_DIR"' \
    "$msmtpd" >/dev/null ||
    fail "msmtpd build does not accept its immutable manifest-owned source"
grep -F 'url = "'"$msmtpd_source"'"' \
    "$REPO_ROOT/packages/registry/msmtpd/package.toml" >/dev/null ||
    fail "msmtpd manifest does not use its immutable source snapshot"

mariadb="$REPO_ROOT/packages/registry/mariadb/build-mariadb.sh"
awk '/if \[ -n "\$\{WASM_POSIX_DEP_OUT_DIR:-\}" \]; then/,/else/' \
    "$mariadb" | grep -F 'WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto' \
    >/dev/null || fail "MariaDB sealed install lacks explicit fork policy"
grep -F 'PCRE2_PREFIX="${WASM_POSIX_DEP_PCRE2_DIR:-}"' "$mariadb" >/dev/null ||
    fail "MariaDB cannot consume the exact pcre2 bottle prefix"
grep -F '"$PCRE2_PREFIX/lib/libpcre2-8.a"' "$mariadb" >/dev/null ||
    fail "MariaDB does not validate the pcre2 bottle library"
grep -F '"$PCRE2_PREFIX/include/pcre2posix.h"' "$mariadb" >/dev/null ||
    fail "MariaDB does not validate the pcre2 bottle headers"
grep -F 'MARIADB_VFS_SOURCE_ROLES' "$mariadb" >/dev/null ||
    fail "MariaDB does not expose source roles to a sealed Formula build"
grep -F 'PCRE2_SOURCE_DIR="$(kandelo_package_source_dependency_dir pcre2-source)"' \
    "$mariadb" >/dev/null ||
    fail "MariaDB SourceOnly build bypasses its resolver-injected pcre2 source"

# MariaDB must cross-compile against a work-owned private sysroot. Exercise the
# real recipe up to its cross-CMake boundary while the configure fixture
# removes libc++ from the selected SDK seed. The private projection must retain
# libc++ and the shared seed must not receive package headers or libraries.
mariadb_fixture="$TEST_ROOT/mariadb-private-sysroot"
mariadb_repo="$mariadb_fixture/repo"
mariadb_recipe="$mariadb_repo/packages/registry/mariadb"
mariadb_source="$mariadb_fixture/source"
mariadb_work="$mariadb_fixture/work"
mariadb_out="$mariadb_fixture/out"
mariadb_seed="$mariadb_fixture/sysroot"
mariadb_libcxx="$mariadb_fixture/libcxx"
mariadb_openssl="$mariadb_fixture/openssl"
mariadb_pcre2="$mariadb_fixture/pcre2-source"
mariadb_ncurses="$mariadb_fixture/ncurses-source"
mariadb_fake_bin="$mariadb_fixture/fake-bin"
mkdir -p \
    "$mariadb_recipe" \
    "$mariadb_repo/scripts" \
    "$mariadb_repo/sdk/cmake" \
    "$mariadb_source" \
    "$mariadb_work/source" \
    "$mariadb_work/source/mysys" \
    "$mariadb_work/source/scripts" \
    "$mariadb_work/host-build/extra" \
    "$mariadb_work/host-build/scripts" \
    "$mariadb_work/host-build/dbug" \
    "$mariadb_work/host-build/sql" \
    "$mariadb_work/cross-build" \
    "$mariadb_out" \
    "$mariadb_seed/lib" \
    "$mariadb_seed/include/c++/v1" \
    "$mariadb_libcxx/lib" \
    "$mariadb_libcxx/include/c++/v1" \
    "$mariadb_openssl/lib" \
    "$mariadb_openssl/include/openssl" \
    "$mariadb_pcre2/src" \
    "$mariadb_ncurses" \
    "$mariadb_fake_bin"
cp "$mariadb" "$mariadb_recipe/build-mariadb.sh"
package_test_copy_recipe "$REPO_ROOT" "$mariadb_repo" mariadb
cp -R "$REPO_ROOT/sdk/cmake/." "$mariadb_repo/sdk/cmake/"
printf '__wasm32__\n' >"$mariadb_work/source/mysys/my_gethwaddr.c"
printf 'system tables\n' \
    >"$mariadb_work/source/scripts/mysql_system_tables.sql"
printf 'system table data\n' \
    >"$mariadb_work/source/scripts/mysql_system_tables_data.sql"
for sql_fixture in fill_help_tables mysql_performance_tables mysql_test_data_timezone mysql_test_db; do
    printf 'fixture %s\n' "$sql_fixture" >"$mariadb_work/source/scripts/$sql_fixture.sql"
done
: >"$mariadb_seed/lib/libc.a"
printf 'seed atomic\n' >"$mariadb_seed/include/c++/v1/atomic"
: >"$mariadb_libcxx/lib/libc++.a"
: >"$mariadb_libcxx/lib/libc++abi.a"
: >"$mariadb_openssl/include/openssl/ssl.h"
: >"$mariadb_openssl/lib/libssl.a"
: >"$mariadb_openssl/lib/libcrypto.a"
printf 'private atomic\n' >"$mariadb_libcxx/include/c++/v1/atomic"
printf 'cached-sysroot=%s\n' "$mariadb_seed" \
    >"$mariadb_work/cross-build/CMakeCache.txt"
: >"$mariadb_pcre2/CMakeLists.txt"
: >"$mariadb_pcre2/src/pcre2posix.h"
cat >"$mariadb_ncurses/configure" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
for arg in "$@"; do
    case "$arg" in
        --prefix=*) printf '%s\n' "${arg#--prefix=}" >install-prefix ;;
    esac
done
test -s install-prefix
SH
: >"$mariadb_work/host-build/import_executables.cmake"
for helper in \
    extra/comp_err scripts/comp_sql dbug/factorial \
    sql/gen_lex_hash sql/gen_lex_token; do
    : >"$mariadb_work/host-build/$helper"
    chmod 0755 "$mariadb_work/host-build/$helper"
done

cat >"$mariadb_fake_bin/bison" <<'SH'
#!/usr/bin/env bash
exit 0
SH
cat >"$mariadb_fake_bin/cmake" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
expected_toolchain="-DCMAKE_TOOLCHAIN_FILE=${EXPECTED_MARIADB_TOOLCHAIN:?}"
if [[ " $* " != *" $expected_toolchain "* ]] || [ ! -f "${expected_toolchain#*=}" ]; then
    echo "fixture: missing the worktree SDK toolchain in $PWD" >&2
    exit 72
fi
if [ "$1" = "${EXPECTED_MARIADB_PCRE2_SOURCE:?}" ]; then
    : >pcre2.h
    : >"${OBSERVED_PCRE2_CONFIGURE:?}"
    exit 0
fi
[ -f "${OBSERVED_PCRE2_CONFIGURE:?}" ] || exit 72
openssl="${WASM_POSIX_DEP_OPENSSL_DIR:?}"
for flag in -DWITH_SSL=system -DCONC_WITH_SSL=OPENSSL \
    "-DOPENSSL_ROOT_DIR=$openssl" "-DOPENSSL_INCLUDE_DIR=$openssl/include" \
    "-DOPENSSL_SSL_LIBRARY=$openssl/lib/libssl.a" \
    "-DOPENSSL_CRYPTO_LIBRARY=$openssl/lib/libcrypto.a"; do
    if [[ " $* " != *" $flag "* ]]; then
        echo "fixture: missing MariaDB target OpenSSL setting $flag" >&2
        exit 72
    fi
done
# A competing build can remove the shared headers before CMake reads them.
# Trigger that mutation at the cross-configure boundary after sysroot staging.
rm -rf -- "${EXPECTED_MARIADB_SEED:?}/include/c++/v1"
if [ -e "${EXPECTED_MARIADB_CROSS_BUILD:?}/CMakeCache.txt" ]; then
    echo "fixture: MariaDB reused its stale cross CMake cache" >&2
    exit 78
fi
case "${WASM_POSIX_SYSROOT:?}/" in
    "${EXPECTED_MARIADB_WORK:?}/.kandelo-mariadb-sysroot."*/) ;;
    *) exit 74 ;;
esac
[ "$WASM_POSIX_SYSROOT" != "${EXPECTED_MARIADB_SEED:?}" ] || exit 75
[ -f "$WASM_POSIX_SYSROOT/include/c++/v1/atomic" ] || exit 76
[ -f "$WASM_POSIX_SYSROOT/lib/libpcre2-8.a" ] || exit 76
[ -f "$WASM_POSIX_SYSROOT/lib/libtinfow.a" ] || exit 76
printf 'configured-sysroot=%s\n' "$WASM_POSIX_SYSROOT" \
    >"$EXPECTED_MARIADB_CROSS_BUILD/CMakeCache.txt"
printf '%s\n' "$WASM_POSIX_SYSROOT" >"${OBSERVED_MARIADB_SYSROOT:?}"
exit 0
SH
cat >"$mariadb_fake_bin/make" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
case " $* " in
  *" install "*)
    prefix="$(cat install-prefix)"
    mkdir -p "$prefix/include/ncursesw" "$prefix/lib"
    : >"$prefix/include/ncursesw/curses.h"
    : >"$prefix/lib/libtinfow.a"
    ;;
  *" pcre2-8-static pcre2-posix-static "*)
    : >libpcre2-8.a
    : >libpcre2-posix.a
    ;;
  *" mariadbd "*)
    mkdir -p sql/share/english sql/share/french
    printf 'fixture mariadbd\n' >sql/mariadbd.wasm
    printf 'fixture English messages\n' >sql/share/english/errmsg.sys
    printf 'fixture French messages\n' >sql/share/french/errmsg.sys
    ;;
  *" mariadb "*)
    mkdir -p client
    printf 'fixture mariadb\n' >client/mariadb.wasm
    ;;
  *" mariadb-test "*)
    mkdir -p client
    printf 'fixture mysqltest\n' >client/mariadb-test.wasm
    ;;
  *" mariadb-admin "*)
    mkdir -p scripts
    printf 'fixture GIS bootstrap SQL\n' >scripts/maria_add_gis_sp_bootstrap.sql
    printf 'fixture upgrade SQL\n' >scripts/mysql_fix_privilege_tables.sql
    for target in "$@"; do
        case "$target" in
            -j*) continue ;;
            mariadb-tzinfo-to-sql) directory=sql ;;
            my_print_defaults|perror|replace) directory=extra ;;
            aria_chk|aria_pack) directory=storage/maria ;;
            myisam_ftdump|myisamchk|myisamlog|myisampack) directory=storage/myisam ;;
            my_safe_process) directory=mysql-test/lib/My/SafeProcess ;;
            mariadb-client-test) directory=tests ;;
            mariadb-admin|mariadb-binlog|mariadb-check|mariadb-conv|mariadb-dump|mariadb-import|mariadb-plugin|mariadb-show|mariadb-slap|mariadb-upgrade)
                directory=client ;;
            *) exit 79 ;;
        esac
        mkdir -p "$directory"
        printf 'fixture %s\n' "$target" >"$directory/$target.wasm"
    done
    ;;
  *" mariadb-client-test "*)
    mkdir -p tests
    printf 'fixture client test\n' >tests/mariadb-client-test.wasm
    printf 'fixture client test plugin\n' >tests/qa_auth_client.so
    ;;
  *) [ -f install-prefix ] || exit 79 ;;
esac
SH
cat >"$mariadb_repo/scripts/install-local-binary.sh" <<'SH'
#!/usr/bin/env bash
install_local_binary() {
    [ "${WASM_POSIX_INSTALL_LOCAL_MIRROR:-}" = 0 ] || return 80
    cp "$2" "${WASM_POSIX_DEP_OUT_DIR:?}/$3"
}
install_local_runtime_file() {
    [ "${WASM_POSIX_INSTALL_LOCAL_MIRROR:-}" = 0 ] || return 81
    mkdir -p "${WASM_POSIX_DEP_OUT_DIR:?}/$(dirname "$3")"
    cp "$2" "$WASM_POSIX_DEP_OUT_DIR/$3"
}
SH
chmod 0755 \
    "$mariadb_ncurses/configure" \
    "$mariadb_fake_bin/bison" \
    "$mariadb_fake_bin/cmake" \
    "$mariadb_fake_bin/make"

set +e
env \
    PATH="$mariadb_fake_bin:$PATH" \
    EXPECTED_MARIADB_TOOLCHAIN="$mariadb_repo/sdk/cmake/kandelo-toolchain.cmake" \
    EXPECTED_MARIADB_PCRE2_SOURCE="$mariadb_pcre2" \
    OBSERVED_PCRE2_CONFIGURE="$mariadb_fixture/pcre2-configured" \
    EXPECTED_MARIADB_WORK="$mariadb_work" \
    EXPECTED_MARIADB_CROSS_BUILD="$mariadb_work/cross-build" \
    EXPECTED_MARIADB_SEED="$mariadb_seed" \
    OBSERVED_MARIADB_SYSROOT="$mariadb_fixture/observed-sysroot" \
    WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
    WASM_POSIX_DEP_NAME=mariadb \
    WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
    WASM_POSIX_DEP_WORK_DIR="$mariadb_work" \
    WASM_POSIX_DEP_OUT_DIR="$mariadb_out" \
    WASM_POSIX_DEP_SOURCE_DIR="$mariadb_source" \
    WASM_POSIX_DEP_LIBCXX_DIR="$mariadb_libcxx" \
    WASM_POSIX_DEP_OPENSSL_DIR="$mariadb_openssl" \
    WASM_POSIX_DEP_K_70637265322D736F75726365_SRC_DIR="$mariadb_pcre2" \
    WASM_POSIX_DEP_K_6E6375727365732D736F75726365_SRC_DIR="$mariadb_ncurses" \
    WASM_POSIX_SYSROOT="$mariadb_seed" \
    bash "$mariadb_recipe/build-mariadb.sh" \
        >"$mariadb_fixture/stdout" 2>"$mariadb_fixture/stderr"
mariadb_status=$?
set -e
[ "$mariadb_status" -eq 0 ] || {
    cat "$mariadb_fixture/stdout" >&2
    cat "$mariadb_fixture/stderr" >&2
    fail "MariaDB cross build did not retain libcxx in a work-owned private sysroot"
}
for runtime_member in \
    mariadb-admin.wasm mariadb-binlog.wasm mariadb-check.wasm \
    mariadb-client-test.wasm qa_auth_client.so mariadb-conv.wasm mariadb-dump.wasm mariadb-import.wasm mariadb-plugin.wasm mariadb-show.wasm mariadb-slap.wasm \
    aria_chk.wasm aria_pack.wasm my_safe_process.wasm myisam_ftdump.wasm myisamchk.wasm \
    myisamlog.wasm myisampack.wasm perror.wasm replace.wasm \
    share/mysql/fill_help_tables.sql share/mysql/maria_add_gis_sp_bootstrap.sql \
    share/mysql/mysql_fix_privilege_tables.sql share/mysql/mysql_performance_tables.sql \
    share/mysql/mysql_test_data_timezone.sql share/mysql/mysql_test_db.sql \
    mariadb-tzinfo-to-sql.wasm mariadb-upgrade.wasm my_print_defaults.wasm \
    share/mysql/mysql_system_tables.sql \
    share/mysql/mysql_system_tables_data.sql; do
    [ -f "$mariadb_out/$runtime_member" ] ||
        fail "MariaDB resolver output omitted declared runtime member $runtime_member"
done
[ "$(unzip -p "$mariadb_out/mariadb-errmsg.zip" english/errmsg.sys)" = "fixture English messages" ] ||
    fail "MariaDB message archive omitted its generated English catalog"
[ "$(unzip -p "$mariadb_out/mariadb-errmsg.zip" french/errmsg.sys)" = "fixture French messages" ] ||
    fail "MariaDB message archive omitted its generated French catalog"
mariadb_observed_sysroot="$(cat "$mariadb_fixture/observed-sysroot")"
[ "$(cat "$mariadb_observed_sysroot/include/c++/v1/atomic")" = \
    'private atomic' ] ||
    fail "MariaDB private sysroot did not retain declared libcxx contents"
grep -F "configured-sysroot=$mariadb_observed_sysroot" \
    "$mariadb_work/cross-build/CMakeCache.txt" >/dev/null ||
    fail "MariaDB cross CMake cache did not bind the private sysroot"
if grep -F "$mariadb_seed" \
    "$mariadb_work/cross-build/CMakeCache.txt" >/dev/null; then
    fail "MariaDB cross CMake cache retained the shared sysroot"
fi
[ ! -e "$mariadb_seed/include/c++/v1" ] ||
    fail "MariaDB fixture did not remove the shared libcxx headers"
for shared_path in \
    "$mariadb_seed/lib/libc++.a" \
    "$mariadb_seed/lib/libc++abi.a" \
    "$mariadb_seed/lib/libpcre2-8.a" \
    "$mariadb_seed/include/pcre2.h"; do
    [ ! -e "$shared_path" ] ||
        fail "MariaDB build mutated shared sysroot path $shared_path"
done

# Nano must consume the resolver's declared source, work, output, and ncurses
# roots. Exercise the real recipe in a miniature checkout: any nested resolver
# or source download is trapped, and the fake build mutates only the staged
# source below WORK before publishing the declared artifact below OUT.
nano_fixture="$TEST_ROOT/nano-source-only"
nano_repo="$nano_fixture/repo"
nano_recipe="$nano_repo/packages/registry/nano"
nano_source="$nano_fixture/source"
nano_work="$nano_fixture/work"
nano_out="$nano_fixture/out"
nano_ncurses="$nano_fixture/ncurses"
nano_fake_bin="$nano_fixture/fake-bin"
mkdir -p \
    "$nano_recipe" \
    "$nano_repo/scripts" \
    "$nano_repo/sdk" \
    "$nano_repo/sysroot/lib" \
    "$nano_source/src" \
    "$nano_work" \
    "$nano_out" \
    "$nano_ncurses/lib" \
    "$nano_fake_bin"
cp "$REPO_ROOT/packages/registry/nano/build-nano.sh" "$nano_recipe/build-nano.sh"
package_test_copy_recipe "$REPO_ROOT" "$nano_repo" nano
: >"$nano_repo/sysroot/lib/libc.a"
: >"$nano_ncurses/lib/libncursesw.a"
: >"$nano_ncurses/lib/libtinfow.a"
: >"$nano_fixture/source.tar.xz"

cat >"$nano_repo/sdk/activate.sh" <<'SH'
#!/usr/bin/env bash
export KANDELO_FIXTURE_SDK_ACTIVATED=1
SH
cat >"$nano_repo/scripts/install-local-binary.sh" <<'SH'
#!/usr/bin/env bash
install_local_binary() {
    test "$1" = nano
    test "$3" = nano.wasm
    test "${WASM_POSIX_INSTALL_LOCAL_MIRROR:-}" = 0
    test "${WASM_POSIX_INSTALL_FORK_INSTRUMENTATION:-}" = auto
    cp "$2" "${WASM_POSIX_DEP_OUT_DIR:?}/$3"
}
SH
cat >"$nano_source/configure" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
test "${KANDELO_FIXTURE_SDK_ACTIVATED:-}" = 1
test "$PWD" = "${EXPECTED_NANO_BUILD_DIR:?}"
if [ "${NCURSESW_CFLAGS:-}" != \
     "-I${EXPECTED_NANO_NCURSES_PREFIX:?}/include" ]; then
    echo "fixture: Nano configure lost resolver ncurses include flags" >&2
    exit 72
fi
if [ "${NCURSESW_LIBS:-}" != \
     "-L${EXPECTED_NANO_NCURSES_PREFIX:?}/lib -lncursesw -ltinfow" ]; then
    echo "fixture: Nano configure lost resolver ncurses library flags" >&2
    exit 73
fi
printf 'configured\n' >> fixture-source-state
: >Makefile
SH
printf 'sealed\n' >"$nano_source/fixture-source-state"
chmod 0555 "$nano_source/configure"
chmod 0444 "$nano_source/fixture-source-state"
chmod 0555 "$nano_source" "$nano_source/src"

cat >"$nano_fake_bin/wasm32posix-cc" <<'SH'
#!/usr/bin/env bash
exit 0
SH
cat >"$nano_fake_bin/wasm32posix-configure" <<'SH'
#!/usr/bin/env bash
exec ./configure "$@"
SH
cat >"$nano_fake_bin/make" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
test "$PWD" = "${EXPECTED_NANO_BUILD_DIR:?}"
mkdir -p src
printf '\0asmfixture-nano\n' >src/nano
SH
for trapped_tool in cargo curl; do
    cat >"$nano_fake_bin/$trapped_tool" <<'SH'
#!/usr/bin/env bash
: >"${KANDELO_UNEXPECTED_TOOL:?}"
exit 97
SH
done
chmod 0755 "$nano_repo/sdk/activate.sh" \
    "$nano_repo/scripts/install-local-binary.sh" \
    "$nano_fake_bin/wasm32posix-cc" \
    "$nano_fake_bin/wasm32posix-configure" \
    "$nano_fake_bin/make" \
    "$nano_fake_bin/cargo" \
    "$nano_fake_bin/curl"

nano_source_before="$({
    find "$nano_source" -type f -exec shasum -a 256 {} \;
} | LC_ALL=C sort)"
if ! env \
    PATH="$nano_fake_bin:$PATH" \
    EXPECTED_NANO_BUILD_DIR="$nano_work/nano-src" \
    EXPECTED_NANO_NCURSES_PREFIX="$nano_ncurses" \
    KANDELO_UNEXPECTED_TOOL="$nano_fixture/unexpected-tool" \
    WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
    WASM_POSIX_DEP_NAME=nano \
    WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
    WASM_POSIX_DEP_WORK_DIR="$nano_work" \
    WASM_POSIX_DEP_OUT_DIR="$nano_out" \
    WASM_POSIX_DEP_SOURCE_ARCHIVE="$nano_fixture/source.tar.xz" \
    WASM_POSIX_DEP_SOURCE_DIR="$nano_source" \
    WASM_POSIX_DEP_NCURSES_DIR="$nano_ncurses" \
    bash "$nano_recipe/build-nano.sh" \
        >"$nano_fixture/stdout" 2>"$nano_fixture/stderr"; then
    cat "$nano_fixture/stdout" >&2
    cat "$nano_fixture/stderr" >&2
    fail "Nano SourceOnly build ignored resolver-owned source/work/output roots"
fi
[ ! -e "$nano_fixture/unexpected-tool" ] ||
    fail "Nano SourceOnly build invoked curl or a nested resolver"
[ -f "$nano_out/nano.wasm" ] ||
    fail "Nano SourceOnly build did not publish its declared output"
[ -f "$nano_work/nano-src/fixture-source-state" ] ||
    fail "Nano SourceOnly build did not stage source below resolver work"
grep -F 'configured' "$nano_work/nano-src/fixture-source-state" >/dev/null ||
    fail "Nano SourceOnly build did not configure its mutable staged source"
nano_source_after="$({
    find "$nano_source" -type f -exec shasum -a 256 {} \;
} | LC_ALL=C sort)"
[ "$nano_source_after" = "$nano_source_before" ] ||
    fail "Nano SourceOnly build mutated its sealed resolver source"
[ -z "$(find "$nano_source" -perm -u=w -print -quit)" ] ||
    fail "Nano SourceOnly build made its sealed resolver source writable"
[ ! -e "$nano_recipe/nano-src" ] && [ ! -e "$nano_recipe/bin" ] ||
    fail "Nano SourceOnly build mutated its recipe checkout"
[ ! -e "$nano_repo/local-binaries" ] ||
    fail "Nano SourceOnly build wrote a developer local-binaries mirror"

# SourceOnly cannot discover an undeclared dependency by running a nested
# resolver. Missing direct-dependency injection must fail before any tool runs.
nano_missing_work="$nano_fixture/missing-ncurses-work"
nano_missing_out="$nano_fixture/missing-ncurses-out"
mkdir "$nano_missing_work" "$nano_missing_out"
set +e
env \
    PATH="$nano_fake_bin:$PATH" \
    KANDELO_UNEXPECTED_TOOL="$nano_fixture/unexpected-missing-tool" \
    WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
    WASM_POSIX_DEP_NAME=nano \
    WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
    WASM_POSIX_DEP_WORK_DIR="$nano_missing_work" \
    WASM_POSIX_DEP_OUT_DIR="$nano_missing_out" \
    WASM_POSIX_DEP_SOURCE_ARCHIVE="$nano_fixture/source.tar.xz" \
    WASM_POSIX_DEP_SOURCE_DIR="$nano_source" \
    bash "$nano_recipe/build-nano.sh" \
        >"$nano_fixture/missing.out" 2>"$nano_fixture/missing.err"
nano_missing_status=$?
set -e
[ "$nano_missing_status" -ne 0 ] ||
    fail "Nano SourceOnly build accepted missing declared ncurses injection"
grep -F 'Nano SourceOnly requires resolver-provided ncurses' \
    "$nano_fixture/missing.err" >/dev/null ||
    fail "Nano SourceOnly build did not reject missing ncurses at admission"
[ ! -e "$nano_fixture/unexpected-missing-tool" ] ||
    fail "Nano SourceOnly build nested-resolved or fetched missing ncurses"

grep -F 'depends_on = ["ncurses@6.5"]' \
    "$REPO_ROOT/packages/registry/nano/package.toml" >/dev/null ||
    fail "Nano package metadata omits its direct ncurses@6.5 dependency"

# The resolver owns the OUT_DIR inode. Recipes may populate it, but replacing
# the directory would detach the resolver's no-replace publication authority.
ncurses_fixture="$TEST_ROOT/ncurses-output-root"
ncurses_source="$ncurses_fixture/source"
ncurses_work="$ncurses_fixture/work"
ncurses_out="$ncurses_fixture/out"
ncurses_bin="$ncurses_fixture/bin"
ncurses_archive="$ncurses_fixture/source.tar"
mkdir -p \
    "$ncurses_source" \
    "$ncurses_work/ncurses-host-build/progs" \
    "$ncurses_work/terminfo/x" \
    "$ncurses_work/terminfo-runtime/x" \
    "$ncurses_out" \
    "$ncurses_bin"
: >"$ncurses_archive"
cat >"$ncurses_source/configure" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if inode="$(stat -f '%i' "$WASM_POSIX_DEP_OUT_DIR" 2>/dev/null)"; then
    :
else
    inode="$(stat -c '%i' "$WASM_POSIX_DEP_OUT_DIR")"
fi
test "$inode" = "$EXPECTED_OUT_INODE"
exit 73
SH
chmod +x "$ncurses_source/configure"
for tool in tic infocmp; do
    cat >"$ncurses_work/ncurses-host-build/progs/$tool" <<'SH'
#!/usr/bin/env bash
exit 0
SH
    chmod +x "$ncurses_work/ncurses-host-build/progs/$tool"
done
: >"$ncurses_work/terminfo/x/xterm-256color"
# This fixture stops at cross-configure to inspect output-directory ownership.
# Both prebuilt databases are prerequisites; it does not test tic compilation.
: >"$ncurses_work/terminfo-runtime/x/xterm-256color"
cat >"$ncurses_bin/wasm32posix-cc" <<'SH'
#!/usr/bin/env bash
exit 0
SH
chmod +x "$ncurses_bin/wasm32posix-cc"
if expected_out_inode="$(stat -f '%i' "$ncurses_out" 2>/dev/null)"; then
    :
else
    expected_out_inode="$(stat -c '%i' "$ncurses_out")"
fi
set +e
PATH="$ncurses_bin:$PATH" \
EXPECTED_OUT_INODE="$expected_out_inode" \
WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
WASM_POSIX_DEP_WORK_DIR="$ncurses_work" \
WASM_POSIX_DEP_OUT_DIR="$ncurses_out" \
WASM_POSIX_DEP_SOURCE_ARCHIVE="$ncurses_archive" \
WASM_POSIX_DEP_SOURCE_DIR="$ncurses_source" \
    bash "$REPO_ROOT/packages/registry/ncurses/build-ncurses.sh" \
    >"$ncurses_fixture/stdout" 2>"$ncurses_fixture/stderr"
ncurses_status=$?
set -e
if [ "$ncurses_status" -ne 73 ]; then
    cat "$ncurses_fixture/stderr" >&2
    fail "ncurses replaced or bypassed the resolver-owned output directory"
fi
if actual_out_inode="$(stat -f '%i' "$ncurses_out" 2>/dev/null)"; then
    :
else
    actual_out_inode="$(stat -c '%i' "$ncurses_out")"
fi
[ "$actual_out_inode" = "$expected_out_inode" ] ||
    fail "ncurses replaced the resolver-owned output directory inode"

# SourceOnly recipes share the immutable SDK sysroot as an input, but resolver
# builds must not use it as a mutable dependency staging area. Exercise the
# two legacy compressor recipes at their real post-build installation boundary:
# their declared Wasm output remains resolver-owned while their old shared
# library side effect is suppressed only for resolver invocations.
assert_compressor_sysroot_isolation() {
    local package="$1"
    local fixture="$TEST_ROOT/$package-sysroot-race"
    local repo="$fixture/repo"
    local recipe_dir="$repo/packages/registry/$package"
    local seed="$repo/sysroot"
    local work="$fixture/work"
    local out="$fixture/out"
    local fake_bin="$fixture/fake-bin"
    local recipe="$recipe_dir/build-$package.sh"
    local before after

    mkdir -p "$recipe_dir" "$repo/scripts" "$seed/lib" "$seed/include" \
        "$work" "$out" "$fake_bin"
    package_test_copy_recipe "$REPO_ROOT" "$repo" "$package"
    cat >"$repo/scripts/install-local-binary.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
install_local_binary() {
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
        cp "$2" "$WASM_POSIX_DEP_OUT_DIR/$(basename "$2")"
    fi
}
SH
    chmod 0755 "$repo/scripts/install-local-binary.sh"
    cat >"$fake_bin/wasm32posix-cc" <<'SH'
#!/usr/bin/env bash
exit 0
SH
    cat >"$fake_bin/make" <<'SH'
#!/usr/bin/env bash
exit 0
SH
    chmod 0755 "$fake_bin/wasm32posix-cc" "$fake_bin/make"
    : >"$seed/lib/libc.a"
    printf 'shared SDK seed\n' >"$seed/include/seed.h"

    if [ "$package" = bzip2 ]; then
        mkdir -p "$recipe_dir/bzip2-src"
        printf '\000asm\001\000\000\000' >"$recipe_dir/bzip2-src/bzip2"
        : >"$recipe_dir/bzip2-src/libbz2.a"
        printf 'bzip2 header\n' >"$recipe_dir/bzip2-src/bzlib.h"
        local shared_archive="$seed/lib/libbz2.a"
        local shared_header="$seed/include/bzlib.h"
        local output="$out/bzip2.wasm"
    else
        mkdir -p "$recipe_dir/xz-src/src/xz" \
            "$recipe_dir/xz-src/src/liblzma/.libs" \
            "$recipe_dir/xz-src/src/liblzma/api/lzma"
        : >"$recipe_dir/xz-src/Makefile"
        printf '\000asm\001\000\000\000' >"$recipe_dir/xz-src/src/xz/xz"
        : >"$recipe_dir/xz-src/src/liblzma/.libs/liblzma.a"
        printf 'xz header\n' >"$recipe_dir/xz-src/src/liblzma/api/lzma.h"
        printf 'xz subheader\n' >"$recipe_dir/xz-src/src/liblzma/api/lzma/sub.h"
        local shared_archive="$seed/lib/liblzma.a"
        local shared_header="$seed/include/lzma.h"
        local output="$out/xz.wasm"
    fi

    # Resolver builds stage their source under the caller-owned work root;
    # direct invocations retain the separate package-local fixture above.
    cp -R "$recipe_dir/$package-src" "$fixture/verified-source"
    package_test_verified_source "$fixture/verified-source" "$fixture/source.archive"
    if [ "$package" = xz ]; then
        mkdir -p "$fixture/verified-source/src/common"
        printf '!defined(__wasm__)\n' > "$fixture/verified-source/src/common/mythread.h"
    fi

    before="$(tree_digest "$seed")"
    if ! env \
        PATH="$fake_bin:$PATH" \
        WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
        WASM_POSIX_DEP_NAME="$package" \
        WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
        WASM_POSIX_DEP_WORK_DIR="$work" \
        WASM_POSIX_DEP_OUT_DIR="$out" \
        WASM_POSIX_INSTALL_LOCAL_MIRROR=0 \
        WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled \
        bash "$recipe" >"$fixture/resolver.out" 2>"$fixture/resolver.err"; then
        cat "$fixture/resolver.out" >&2
        cat "$fixture/resolver.err" >&2
        fail "$package resolver fixture failed"
    fi
    after="$(tree_digest "$seed")"
    [ "$after" = "$before" ] ||
        fail "$package resolver build mutated its shared SDK sysroot"
    [ -f "$output" ] ||
        fail "$package resolver build did not publish its declared Wasm output"
    [ ! -e "$shared_archive" ] && [ ! -e "$shared_header" ] ||
        fail "$package resolver build installed its legacy library into the shared sysroot"

    # Direct invocation retains the historical library installation behavior.
    if ! env \
        -u WASM_POSIX_DEP_WORK_DIR \
        -u WASM_POSIX_DEP_OUT_DIR \
        PATH="$fake_bin:$PATH" \
        WASM_POSIX_INSTALL_LOCAL_MIRROR=0 \
        WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled \
        bash "$recipe" >"$fixture/direct.out" 2>"$fixture/direct.err"; then
        cat "$fixture/direct.out" >&2
        cat "$fixture/direct.err" >&2
        fail "$package direct-invocation fixture failed"
    fi
    [ -f "$shared_archive" ] ||
        fail "$package direct invocation stopped installing its shared library"
    [ -f "$shared_header" ] ||
        fail "$package direct invocation stopped installing its shared header"
}

assert_compressor_sysroot_isolation bzip2
assert_compressor_sysroot_isolation xz
unset WASM_POSIX_DEP_SOURCE_DIR WASM_POSIX_DEP_SOURCE_ARCHIVE

# ICU's C++ toolchain projection must be mutable only below the resolver work
# root. Stop at its fetch boundary after the projection so this remains a fast
# behavioral test rather than a second ICU build.
icu_fixture="$TEST_ROOT/icu-sysroot-race"
icu_seed="$icu_fixture/seed"
icu_work="$icu_fixture/work"
icu_out="$icu_fixture/out"
icu_libcxx="$icu_fixture/libcxx"
icu_fake_bin="$icu_fixture/fake-bin"
mkdir -p "$icu_seed/lib" "$icu_seed/include" "$icu_work" "$icu_out" \
    "$icu_libcxx/lib" "$icu_libcxx/include/c++/v1" "$icu_fake_bin"
: >"$icu_seed/lib/libc.a"
printf 'icu shared seed\n' >"$icu_seed/include/seed.h"
: >"$icu_libcxx/lib/libc++.a"
: >"$icu_libcxx/lib/libc++abi.a"
printf 'icu libcxx header\n' >"$icu_libcxx/include/c++/v1/memory"
cat >"$icu_fake_bin/curl" <<'SH'
#!/usr/bin/env bash
: >"${KANDELO_UNEXPECTED_CURL:?}"
exit 97
SH
chmod 0755 "$icu_fake_bin/curl"
icu_before="$(tree_digest "$icu_seed")"
set +e
env \
    PATH="$icu_fake_bin:$PATH" \
    KANDELO_UNEXPECTED_CURL="$icu_fixture/curl-was-called" \
    WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
    WASM_POSIX_DEP_NAME=icu \
    WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
    WASM_POSIX_DEP_WORK_DIR="$icu_work" \
    WASM_POSIX_DEP_OUT_DIR="$icu_out" \
    WASM_POSIX_DEP_LIBCXX_DIR="$icu_libcxx" \
    WASM_POSIX_SYSROOT="$icu_seed" \
    WASM_POSIX_KEEP_BUILD_DIR=1 \
    bash "$REPO_ROOT/packages/registry/icu/build-icu.sh" \
    >"$icu_fixture/stdout" 2>"$icu_fixture/stderr"
icu_status=$?
set -e
[ "$icu_status" -ne 0 ] || fail "ICU fetch-boundary fixture unexpectedly succeeded"
icu_after="$(tree_digest "$icu_seed")"
[ "$icu_after" = "$icu_before" ] ||
    fail "ICU SourceOnly build mutated its shared SDK sysroot"
icu_private_sysroot="$(find "$icu_work" -mindepth 1 -maxdepth 1 \
    -type d -name '.kandelo-icu-sysroot.*' -print -quit)"
[ -n "$icu_private_sysroot" ] ||
    fail "ICU SourceOnly build did not create a work-owned private sysroot"
[ -f "$icu_private_sysroot/lib/libc++.a" ] ||
    fail "ICU private sysroot omitted the libcxx archive"
[ -f "$icu_private_sysroot/include/c++/v1/memory" ] ||
    fail "ICU private sysroot omitted the libcxx headers"

# kandelo-sdk must take its SDK driver, wasm-opt and libdrm from its declared
# dependencies, leave the shared sysroot alone, and publish only its declared
# VFS output. A fake VFS-builder boundary makes those inputs observable
# without building a real VFS.
kandelo_sdk_fixture="$TEST_ROOT/kandelo-sdk-sysroot-race"
kandelo_sdk_repo="$kandelo_sdk_fixture/repo"
kandelo_sdk_recipe_dir="$kandelo_sdk_repo/packages/registry/kandelo-sdk"
kandelo_sdk_seed="$kandelo_sdk_fixture/seed"
kandelo_sdk_work="$kandelo_sdk_fixture/work"
kandelo_sdk_out="$kandelo_sdk_fixture/out"
kandelo_sdk_libcxx="$kandelo_sdk_fixture/libcxx"
kandelo_sdk_libdrm="$kandelo_sdk_fixture/libdrm"
kandelo_sdk_driver="$kandelo_sdk_fixture/kandelo-cc"
kandelo_sdk_binaryen="$kandelo_sdk_fixture/binaryen"
kandelo_sdk_continuation="$kandelo_sdk_fixture/continuation"
kandelo_sdk_profile_runtime="$kandelo_sdk_fixture/profile-runtime"
mkdir -p "$kandelo_sdk_recipe_dir" "$kandelo_sdk_repo/scripts" \
    "$kandelo_sdk_repo/sdk" "$kandelo_sdk_repo/libc/glue" \
    "$kandelo_sdk_repo/images/vfs/scripts" \
    "$kandelo_sdk_seed/lib" "$kandelo_sdk_seed/include" "$kandelo_sdk_work" \
    "$kandelo_sdk_out" "$kandelo_sdk_libcxx/lib" "$kandelo_sdk_libdrm/lib" \
    "$kandelo_sdk_libdrm/include/drm" \
    "$kandelo_sdk_libcxx/include/c++/v1" "$kandelo_sdk_driver" "$kandelo_sdk_binaryen" \
    "$kandelo_sdk_continuation/lib" "$kandelo_sdk_continuation/include" \
    "$kandelo_sdk_profile_runtime/lib"
cp "$REPO_ROOT/packages/registry/kandelo-sdk/build-kandelo-sdk.sh" \
    "$kandelo_sdk_recipe_dir/build-kandelo-sdk.sh"
cp "$REPO_ROOT/scripts/package-build-roots.sh" \
    "$kandelo_sdk_repo/scripts/package-build-roots.sh"
cp "$REPO_ROOT/scripts/musl-output-state.mjs" \
    "$kandelo_sdk_repo/scripts/musl-output-state.mjs"
cp "$REPO_ROOT/images/vfs/scripts/stage-sdk-sysroot.sh" \
    "$kandelo_sdk_repo/images/vfs/scripts/stage-sdk-sysroot.sh"
cat >"$kandelo_sdk_repo/scripts/build-dri-stubs.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[ "$1" = --stage ]
[ "$3" = "${WASM_POSIX_DEP_LIBDRM_DIR:?}" ]
case "$2" in
    "${WASM_POSIX_DEP_WORK_DIR:?}"/.kandelo-kandelo-sdk-sysroot.*) ;;
    *) exit 1 ;;
esac
cp "$3/lib/libdrm.a" "$2/lib/libdrm.a"
cp -R "$3/include/drm" "$2/include/drm"
printf 'staged libgbm\n' >"$2/lib/libgbm.a"
SH
printf 'resolved libdrm archive\n' >"$kandelo_sdk_libdrm/lib/libdrm.a"
printf 'resolved DRM header\n' >"$kandelo_sdk_libdrm/include/drm/drm.h"
cat >"$kandelo_sdk_repo/sdk/activate.sh" <<'SH'
#!/usr/bin/env bash
:
SH
printf 'fake kandelo-cc\n' >"$kandelo_sdk_driver/kandelo-cc.wasm"
printf 'fake wasm-opt\n' >"$kandelo_sdk_binaryen/wasm-opt.wasm"
printf 'continuation library\n' >"$kandelo_sdk_continuation/lib/libkandelo-continuation.a"
printf 'continuation header\n' >"$kandelo_sdk_continuation/include/kandelo-continuation.h"
printf 'profiling runtime\n' >"$kandelo_sdk_profile_runtime/lib/libclang_rt.profile.a"
cat >"$kandelo_sdk_repo/images/vfs/scripts/build-kandelo-sdk-vfs-image.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[ "${KANDELO_SDK_DRIVER:?}" = "${WASM_POSIX_DEP_KANDELO_CC_DIR:?}/kandelo-cc.wasm" ] || exit 91
[ "${KANDELO_SDK_WASM_OPT:?}" = "${WASM_POSIX_DEP_BINARYEN_DIR:?}/wasm-opt.wasm" ] || exit 93
[ "${KANDELO_SDK_LIBCXX_DIR:?}" = "${WASM_POSIX_DEP_LIBCXX_DIR:?}" ] || exit 94
case "${WASM_POSIX_SYSROOT:?}" in
    "${WASM_POSIX_DEP_WORK_DIR:?}"/.kandelo-kandelo-sdk-sysroot.*) ;;
    *) exit 95 ;;
esac
case "${KANDELO_SDK_VFS_OUT:?}" in
    "${WASM_POSIX_DEP_OUT_DIR:?}"/*) ;;
    *) exit 92 ;;
esac
mkdir -p "$(dirname "$KANDELO_SDK_VFS_OUT")"
printf 'fake kandelo-sdk VFS\n' >"$KANDELO_SDK_VFS_OUT"
SH
cat >"$kandelo_sdk_repo/scripts/install-local-binary.sh" <<'SH'
#!/usr/bin/env bash
install_local_binary() {
    : >"${KANDELO_UNEXPECTED_LOCAL_MIRROR:?}"
    return 97
}
SH
chmod 0755 "$kandelo_sdk_repo/sdk/activate.sh" \
    "$kandelo_sdk_repo/images/vfs/scripts/build-kandelo-sdk-vfs-image.sh" \
    "$kandelo_sdk_repo/scripts/install-local-binary.sh"
# A core-only sysroot with extra workstation files.
mkdir -p "$kandelo_sdk_seed/include/bits" "$kandelo_sdk_seed/lib/pkgconfig"
for kandelo_sdk_file in include/stdio.h include/bits/alltypes.h \
    include/bits/kandelo_thread_syscalls.h lib/libc.a lib/crt1.o lib/crti.o \
    lib/crtn.o lib/libkandelo-ucontext-unsupported.a lib/libkandelo-mprotect.a; do
    printf 'musl %s\n' "$kandelo_sdk_file" >"$kandelo_sdk_seed/$kandelo_sdk_file"
done
node "$REPO_ROOT/scripts/musl-output-state.mjs" write "$kandelo_sdk_seed" \
    >"$kandelo_sdk_fixture/receipt"
mv "$kandelo_sdk_fixture/receipt" "$kandelo_sdk_seed/.kandelo-musl.outputs.json"
for kandelo_sdk_file in lib/Scrt1.o lib/rcrt1.o lib/libcrypt.a lib/libdl.a \
    lib/libm.a lib/libpthread.a lib/libresolv.a lib/librt.a lib/libutil.a \
    lib/libxnet.a lib/__main_void.o lib/__main_void_adapter.o \
    lib/sigsetjmp_helpers.o lib/wasm_setjmp_rt.o lib/libEGL.a \
    lib/libGLESv2.a lib/pkgconfig/egl.pc lib/pkgconfig/glesv2.pc; do
    printf 'sdk %s\n' "$kandelo_sdk_file" >"$kandelo_sdk_seed/$kandelo_sdk_file"
done
printf 'fixture library\n' >"$kandelo_sdk_seed/lib/libgtk-3.a"
mkdir -p "$kandelo_sdk_seed/include/gtk-3.0/gtk"
printf 'fixture header\n' >"$kandelo_sdk_seed/include/gtk-3.0/gtk/gtk.h"
printf 'stamp\n' >"$kandelo_sdk_seed/.kandelo-musl.input-hash"
: >"$kandelo_sdk_libcxx/lib/libc++.a"
: >"$kandelo_sdk_libcxx/lib/libc++abi.a"
: >"$kandelo_sdk_libcxx/lib/libc++-pic.a"
: >"$kandelo_sdk_libcxx/lib/libc++abi-pic.a"
: >"$kandelo_sdk_libcxx/lib/libunwind-module.a"
printf 'kandelo-sdk libcxx header\n' >"$kandelo_sdk_libcxx/include/c++/v1/memory"
kandelo_sdk_before="$(tree_digest "$kandelo_sdk_seed")"
set +e
env \
    WASM_POSIX_DEP_NAME=kandelo-sdk \
    WASM_POSIX_DEP_WORK_DIR="$kandelo_sdk_work" \
    WASM_POSIX_DEP_OUT_DIR="$kandelo_sdk_out" \
    WASM_POSIX_DEP_LIBCXX_DIR="$kandelo_sdk_libcxx" \
    WASM_POSIX_DEP_LIBDRM_DIR="$kandelo_sdk_libdrm" \
    WASM_POSIX_DEP_KANDELO_CC_DIR="$kandelo_sdk_driver" \
    WASM_POSIX_DEP_BINARYEN_DIR="$kandelo_sdk_binaryen" \
    WASM_POSIX_DEP_KANDELO_CONTINUATION_DIR="$kandelo_sdk_continuation" \
    WASM_POSIX_DEP_CLANG_PROFILE_RUNTIME_DIR="$kandelo_sdk_profile_runtime" \
    WASM_POSIX_SYSROOT="$kandelo_sdk_seed" \
    KANDELO_UNEXPECTED_LOCAL_MIRROR="$kandelo_sdk_fixture/local-mirror-called" \
    bash "$kandelo_sdk_recipe_dir/build-kandelo-sdk.sh" \
    >"$kandelo_sdk_fixture/stdout" 2>"$kandelo_sdk_fixture/stderr"
kandelo_sdk_status=$?
set -e
[ "$kandelo_sdk_status" -eq 0 ] ||
    fail "kandelo-sdk resolver fixture failed before publishing its VFS"
kandelo_sdk_after="$(tree_digest "$kandelo_sdk_seed")"
[ "$kandelo_sdk_after" = "$kandelo_sdk_before" ] ||
    fail "kandelo-sdk resolver build mutated its shared SDK sysroot"
kandelo_sdk_private_sysroot="$(find "$kandelo_sdk_work" -mindepth 1 -maxdepth 1 \
    -type d -name '.kandelo-kandelo-sdk-sysroot.*' -print -quit)"
[ -n "$kandelo_sdk_private_sysroot" ] ||
    fail "kandelo-sdk resolver build did not create a work-owned private sysroot"
# libc++ reaches the image from the declared libcxx directory, which the
# VFS builder receives directly; it is not merged into the staged sysroot.
[ ! -e "$kandelo_sdk_private_sysroot/lib/libc++.a" ] &&
    [ ! -e "$kandelo_sdk_private_sysroot/include/c++" ] ||
    fail "kandelo-sdk private sysroot merged libcxx content"
[ -f "$kandelo_sdk_private_sysroot/lib/libc.a" ] &&
    [ -f "$kandelo_sdk_private_sysroot/lib/libgbm.a" ] &&
    [ -f "$kandelo_sdk_private_sysroot/include/drm/drm.h" ] ||
    fail "kandelo-sdk private sysroot omitted declared SDK sysroot content"
cmp -s "$kandelo_sdk_private_sysroot/lib/libdrm.a" "$kandelo_sdk_libdrm/lib/libdrm.a" ||
    fail "kandelo-sdk did not stage the resolved libdrm archive"
[ -f "$kandelo_sdk_private_sysroot/lib/libkandelo-continuation.a" ] &&
    [ -f "$kandelo_sdk_private_sysroot/include/kandelo-continuation.h" ] ||
    fail "kandelo-sdk did not stage the continuation library"
[ -f "$kandelo_sdk_private_sysroot/lib/libclang_rt.profile.a" ] ||
    fail "kandelo-sdk did not stage the profiling runtime"
[ ! -e "$kandelo_sdk_private_sysroot/lib/libgtk-3.a" ] &&
    [ ! -e "$kandelo_sdk_private_sysroot/include/gtk-3.0" ] &&
    [ ! -e "$kandelo_sdk_private_sysroot/.kandelo-musl.input-hash" ] &&
    [ ! -e "$kandelo_sdk_private_sysroot/.kandelo-musl.outputs.json" ] ||
    fail "kandelo-sdk private sysroot copied undeclared shared-sysroot content"
[ ! -e "$kandelo_sdk_private_sysroot/lib/libc++-pic.a" ] &&
    [ ! -e "$kandelo_sdk_private_sysroot/lib/libc++abi-pic.a" ] ||
    fail "kandelo-sdk private sysroot changed the VFS payload with PIC archives"
[ -f "$kandelo_sdk_out/kandelo-sdk.kandelo-disk" ] ||
    fail "kandelo-sdk resolver build did not publish its declared VFS output"
[ "$(find "$kandelo_sdk_out" -type f | wc -l | tr -d ' ')" = 1 ] ||
    fail "kandelo-sdk resolver output contains undeclared files"
[ ! -e "$kandelo_sdk_recipe_dir/kandelo-sdk.kandelo-disk" ] ||
    fail "kandelo-sdk resolver build wrote checkout-local artifacts"
[ ! -e "$kandelo_sdk_fixture/local-mirror-called" ] ||
    fail "kandelo-sdk resolver build published a local mirror"

# The shared sysroot is read-only input: it must be named canonically and
# stay disjoint from the work, output and source roots.
kandelo_sdk_rejects() {
    local expected="$1" label="$2" sysroot="$3" work="$4" out="$5" source="$6"
    mkdir -p "$work" "$out"
    set +e
    env \
        WASM_POSIX_DEP_NAME=kandelo-sdk \
        WASM_POSIX_DEP_WORK_DIR="$work" \
        WASM_POSIX_DEP_OUT_DIR="$out" \
        WASM_POSIX_DEP_SOURCE_DIR="$source" \
        WASM_POSIX_DEP_LIBCXX_DIR="$kandelo_sdk_libcxx" \
        WASM_POSIX_DEP_LIBDRM_DIR="$kandelo_sdk_libdrm" \
        WASM_POSIX_DEP_KANDELO_CC_DIR="$kandelo_sdk_driver" \
        WASM_POSIX_DEP_BINARYEN_DIR="$kandelo_sdk_binaryen" \
        WASM_POSIX_DEP_KANDELO_CONTINUATION_DIR="$kandelo_sdk_continuation" \
        WASM_POSIX_DEP_CLANG_PROFILE_RUNTIME_DIR="$kandelo_sdk_profile_runtime" \
        WASM_POSIX_SYSROOT="$sysroot" \
        KANDELO_UNEXPECTED_LOCAL_MIRROR="$kandelo_sdk_fixture/local-mirror-called" \
        bash "$kandelo_sdk_recipe_dir/build-kandelo-sdk.sh" \
        >"$kandelo_sdk_fixture/stdout" 2>"$kandelo_sdk_fixture/stderr"
    local status=$?
    set -e
    [ "$status" -ne 0 ] && grep -F "$expected" "$kandelo_sdk_fixture/stderr" >/dev/null ||
        fail "kandelo-sdk accepted $label"
    [ ! -e "$out/kandelo-sdk.kandelo-disk" ] ||
        fail "kandelo-sdk published output for $label"
}
kandelo_sdk_variant="$kandelo_sdk_fixture/variant"
mkdir -p "$kandelo_sdk_variant/out-root" "$kandelo_sdk_variant/source"
ln -s "$kandelo_sdk_fixture" "$kandelo_sdk_variant/fixture-link"
kandelo_sdk_rejects "SDK sysroot must use its canonical path" \
    "a non-canonical sysroot" "$kandelo_sdk_variant/fixture-link/seed" \
    "$kandelo_sdk_variant/work" "$kandelo_sdk_variant/out" ""
cp -R "$kandelo_sdk_seed" "$kandelo_sdk_variant/out-root/sysroot"
kandelo_sdk_rejects "SDK sysroot must not overlap WASM_POSIX_DEP_OUT_DIR" \
    "a sysroot inside its output root" "$kandelo_sdk_variant/out-root/sysroot" \
    "$kandelo_sdk_variant/work" "$kandelo_sdk_variant/out-root" ""
cp -R "$kandelo_sdk_seed" "$kandelo_sdk_variant/source/sysroot"
kandelo_sdk_rejects "SDK sysroot must not overlap WASM_POSIX_DEP_SOURCE_DIR" \
    "a sysroot inside its source root" "$kandelo_sdk_variant/source/sysroot" \
    "$kandelo_sdk_variant/work" "$kandelo_sdk_variant/out" \
    "$kandelo_sdk_variant/source"

# PHP validates all of its declared dependency prefixes before projecting the
# C++ toolchain. Omit SourceOnly source authority so the fixture stops after
# the projection without entering the PHP compiler.
php_fixture="$TEST_ROOT/php-sysroot-race"
php_seed="$php_fixture/seed"
php_work="$php_fixture/work"
php_out="$php_fixture/out"
php_libcxx="$php_fixture/libcxx"
php_fake_bin="$php_fixture/fake-bin"
mkdir -p "$php_seed/lib" "$php_seed/include" "$php_work" "$php_out" \
    "$php_libcxx/lib" "$php_libcxx/include/c++/v1" "$php_fake_bin"
: >"$php_seed/lib/libc.a"
printf 'php shared seed\n' >"$php_seed/include/seed.h"
for lib in libc++.a libc++abi.a libc++-pic.a libc++abi-pic.a; do
    : >"$php_libcxx/lib/$lib"
done
printf 'php libcxx header\n' >"$php_libcxx/include/c++/v1/memory"
for dep in zlib sqlite openssl libxml2 libiconv libzip libcurl icu libpng libjpeg-turbo; do
    mkdir -p "$php_fixture/$dep/lib" "$php_fixture/$dep/include" \
        "$php_fixture/$dep/share"
done
: >"$php_fixture/zlib/lib/libz.a"
: >"$php_fixture/sqlite/lib/libsqlite3.a"
: >"$php_fixture/openssl/lib/libssl.a"
: >"$php_fixture/libxml2/lib/libxml2.a"
: >"$php_fixture/libiconv/lib/libiconv.a"
: >"$php_fixture/libzip/lib/libzip.a"
: >"$php_fixture/libcurl/lib/libcurl.a"
: >"$php_fixture/libpng/lib/libpng16.a"
: >"$php_fixture/libjpeg-turbo/lib/libjpeg.a"
for lib in libicuuc.a libicui18n.a libicuio.a libicudata.a; do
    : >"$php_fixture/icu/lib/$lib"
done
: >"$php_fixture/icu/share/icu.dat"
cat >"$php_fake_bin/curl" <<'SH'
#!/usr/bin/env bash
: >"${KANDELO_UNEXPECTED_CURL:?}"
exit 97
SH
cat >"$php_fake_bin/cargo" <<'SH'
#!/usr/bin/env bash
: >"${KANDELO_UNEXPECTED_CARGO:?}"
exit 97
SH
chmod 0755 "$php_fake_bin/curl" "$php_fake_bin/cargo"
php_before="$(tree_digest "$php_seed")"
set +e
env \
    PATH="$php_fake_bin:$PATH" \
    KANDELO_UNEXPECTED_CURL="$php_fixture/curl-was-called" \
    KANDELO_UNEXPECTED_CARGO="$php_fixture/cargo-was-called" \
    WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
    WASM_POSIX_DEP_NAME=php \
    WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
    WASM_POSIX_DEP_WORK_DIR="$php_work" \
    WASM_POSIX_DEP_OUT_DIR="$php_out" \
    WASM_POSIX_DEP_ZLIB_DIR="$php_fixture/zlib" \
    WASM_POSIX_DEP_SQLITE_DIR="$php_fixture/sqlite" \
    WASM_POSIX_DEP_OPENSSL_DIR="$php_fixture/openssl" \
    WASM_POSIX_DEP_LIBXML2_DIR="$php_fixture/libxml2" \
    WASM_POSIX_DEP_LIBICONV_DIR="$php_fixture/libiconv" \
    WASM_POSIX_DEP_LIBZIP_DIR="$php_fixture/libzip" \
    WASM_POSIX_DEP_LIBCURL_DIR="$php_fixture/libcurl" \
    WASM_POSIX_DEP_ICU_DIR="$php_fixture/icu" \
    WASM_POSIX_DEP_LIBPNG_DIR="$php_fixture/libpng" \
    WASM_POSIX_DEP_LIBJPEG_TURBO_DIR="$php_fixture/libjpeg-turbo" \
    WASM_POSIX_DEP_LIBCXX_DIR="$php_libcxx" \
    WASM_POSIX_SYSROOT="$php_seed" \
    WASM_POSIX_KEEP_BUILD_DIR=1 \
    bash "$REPO_ROOT/packages/registry/php/build-php.sh" \
    >"$php_fixture/stdout" 2>"$php_fixture/stderr"
php_status=$?
set -e
[ "$php_status" -ne 0 ] || fail "PHP source-boundary fixture unexpectedly succeeded"
php_after="$(tree_digest "$php_seed")"
[ "$php_after" = "$php_before" ] ||
    fail "PHP SourceOnly build mutated its shared SDK sysroot"
php_private_sysroot="$(find "$php_work" -mindepth 1 -maxdepth 1 \
    -type d -name '.kandelo-php-sysroot.*' -print -quit)"
[ -n "$php_private_sysroot" ] ||
    fail "PHP SourceOnly build did not create a work-owned private sysroot"
[ -f "$php_private_sysroot/lib/libc++.a" ] ||
    fail "PHP private sysroot omitted the libcxx archive"
[ -f "$php_private_sysroot/include/c++/v1/memory" ] ||
    fail "PHP private sysroot omitted the libcxx headers"

# run.sh invokes PHP directly when its local artifact is absent. That path must
# use the same private sysroot contract even though it has no resolver OUT root.
php_direct_repo="$php_fixture/direct-repo"
php_direct_seed="$php_fixture/direct-seed"
php_direct_tmp="$php_fixture/direct-tmp"
php_direct_tmp_link="$php_fixture/direct-tmp-link"
mkdir -p "$php_direct_repo/packages/registry/php" \
    "$php_direct_repo/scripts" "$php_direct_repo/sdk" \
    "$php_direct_seed/lib" "$php_direct_seed/include" "$php_direct_tmp"
ln -s "$php_direct_tmp" "$php_direct_tmp_link"
cp "$REPO_ROOT/packages/registry/php/build-php.sh" \
    "$php_direct_repo/packages/registry/php/build-php.sh"
package_test_copy_recipe "$REPO_ROOT" "$php_direct_repo" php
cp "$REPO_ROOT/scripts/package-build-roots.sh" \
    "$php_direct_repo/scripts/package-build-roots.sh"
cat >"$php_direct_repo/sdk/activate.sh" <<'SH'
#!/usr/bin/env bash
:
SH
cat >"$php_fake_bin/wasm32posix-cc" <<'SH'
#!/usr/bin/env bash
exit 0
SH
chmod 0755 "$php_fake_bin/wasm32posix-cc"
: >"$php_direct_seed/lib/libc.a"
printf 'php direct shared seed\n' >"$php_direct_seed/include/seed.h"
php_direct_before="$(tree_digest "$php_direct_seed")"
set +e
env \
    PATH="$php_fake_bin:$PATH" \
    TMPDIR="$php_direct_tmp_link" \
    KANDELO_UNEXPECTED_CURL="$php_fixture/direct-curl-was-called" \
    KANDELO_UNEXPECTED_CARGO="$php_fixture/cargo-was-called" \
    WASM_POSIX_DEP_TARGET_ARCH=wasm32 \
    WASM_POSIX_DEP_ZLIB_DIR="$php_fixture/zlib" \
    WASM_POSIX_DEP_SQLITE_DIR="$php_fixture/sqlite" \
    WASM_POSIX_DEP_OPENSSL_DIR="$php_fixture/openssl" \
    WASM_POSIX_DEP_LIBXML2_DIR="$php_fixture/libxml2" \
    WASM_POSIX_DEP_LIBICONV_DIR="$php_fixture/libiconv" \
    WASM_POSIX_DEP_LIBZIP_DIR="$php_fixture/libzip" \
    WASM_POSIX_DEP_LIBCURL_DIR="$php_fixture/libcurl" \
    WASM_POSIX_DEP_ICU_DIR="$php_fixture/icu" \
    WASM_POSIX_DEP_LIBPNG_DIR="$php_fixture/libpng" \
    WASM_POSIX_DEP_LIBJPEG_TURBO_DIR="$php_fixture/libjpeg-turbo" \
    WASM_POSIX_DEP_LIBCXX_DIR="$php_libcxx" \
    WASM_POSIX_SYSROOT="$php_direct_seed" \
    bash "$php_direct_repo/packages/registry/php/build-php.sh" \
    >"$php_fixture/direct-stdout" 2>"$php_fixture/direct-stderr"
php_direct_status=$?
set -e
[ "$php_direct_status" -ne 0 ] ||
    fail "PHP direct fixture unexpectedly passed its controlled source boundary"
[ -f "$php_fixture/direct-curl-was-called" ] ||
    fail "PHP direct fixture did not exercise the ordinary run.sh path"
[ ! -e "$php_fixture/cargo-was-called" ] ||
    fail "PHP sysroot fixtures invoked the dependency resolver"
php_direct_after="$(tree_digest "$php_direct_seed")"
[ "$php_direct_after" = "$php_direct_before" ] ||
    fail "PHP direct build mutated its shared SDK sysroot"

echo "test-package-isolated-output-contracts: PASS"
