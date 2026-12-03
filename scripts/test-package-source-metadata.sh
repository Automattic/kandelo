#!/usr/bin/env bash
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
test_root="$(mktemp -d)"
test_root="$(cd "$test_root" && pwd -P)"
trap 'chmod -R u+w "$test_root"; rm -rf "$test_root"' EXIT
fail() { echo "test-package-source-metadata: $*" >&2; exit 1; }
mkdir -p "$test_root/recipe" "$test_root/work" "$test_root/out" "$test_root/source"
cat > "$test_root/recipe/package.toml" <<'TOML'
version = "release-one"
[source]
provider = "archive"
url = "https://example.invalid/source.tar.gz"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
TOML
unset WASM_POSIX_DEP_VERSION WASM_POSIX_DEP_SOURCE_URL WASM_POSIX_DEP_SOURCE_SHA256
kandelo_package_load_source_metadata "$test_root/recipe"
[ "$WASM_POSIX_DEP_VERSION" = release-one ] || fail 'standalone version did not come from metadata'
if printenv WASM_POSIX_DEP_VERSION >/dev/null; then fail 'standalone metadata leaked into child recipes'; fi
WASM_POSIX_DEP_VERSION=wrong-release
if kandelo_package_load_source_metadata "$test_root/recipe" 2>/dev/null; then fail 'accepted a conflicting resolver release'; fi
unset WASM_POSIX_DEP_VERSION
kandelo_package_load_source_metadata "$test_root/recipe"
printf 'verified\n' > "$test_root/source/marker"
chmod -R a-w "$test_root/source"
printf 'archive evidence\n' > "$test_root/archive"
export WASM_POSIX_RESOLUTION_POLICY=source-only-v1
export WASM_POSIX_DEP_SOURCE_DIR="$test_root/source"
export WASM_POSIX_DEP_SOURCE_ARCHIVE="$test_root/archive"
export WASM_POSIX_DEP_WORK_DIR="$test_root/work"
export WASM_POSIX_DEP_OUT_DIR="$test_root/out"
mkdir "$test_root/work/source"
printf 'old release\n' > "$test_root/work/source/marker"
kandelo_package_stage_primary_source fixture "$test_root/work/source" "$test_root/work"
[ "$(cat "$test_root/work/source/marker")" = verified ] || fail 'reused a stale private source tree'
[ -w "$test_root/work/source/marker" ] || fail 'private copy is not writable'
[ ! -w "$test_root/source/marker" ] || fail 'made verified input writable'
if kandelo_package_stage_primary_source fixture "$test_root/source" "$test_root/work" 2>/dev/null; then fail 'accepted source/work overlap'; fi
[ "$(cat "$test_root/source/marker")" = verified ] || fail 'modified verified input'
export WASM_POSIX_DEP_K_617578_SRC_DIR="$test_root/source"
mkdir "$test_root/work/aux"
printf 'stale auxiliary input\n' > "$test_root/work/aux/marker"
kandelo_package_stage_source_dependency aux "$test_root/work/aux" "$test_root/work"
[ "$(cat "$test_root/work/aux/marker")" = verified ] || fail 'reused stale auxiliary source'
if kandelo_package_stage_source_dependency aux "$test_root/source" "$test_root/work" 2>/dev/null; then
    fail 'accepted auxiliary source/work overlap'
fi

# Registry-wide guard against restoring a second primary-source identity.
python3 - "$REPO_ROOT" <<'PY'
from pathlib import Path
import re
import sys
import tomllib

metadata_read = re.compile(r"\$\{?WASM_POSIX_DEP_(?:VERSION|SOURCE_URL|SOURCE_SHA256)\b")


def loads_metadata(text, helper, loader):
    source = re.search(
        rf'^[ \t]*source "\$[A-Za-z_][A-Za-z_0-9]*/scripts/{re.escape(helper)}"[ \t]*$',
        text, re.MULTILINE,
    )
    call = re.search(rf"^[ \t]*{loader}[ \t]+", text, re.MULTILINE)
    read = metadata_read.search(text)
    return source and call and read and source.start() < call.start() < read.start()


root = Path(sys.argv[1])
direct_loader = "kandelo_package_load_source_metadata"
man_loader = "kandelo_man_pages_stage_source"
man_helper = (root / "scripts/install-package-man-pages.sh").read_text()
man_stage_source = man_helper.split(f"{man_loader}() {{\n", 1)[1].split("\n}", 1)[0]
assert loads_metadata(
    man_stage_source, "package-build-roots.sh", direct_loader,
), f"{man_loader} must load the manifest before reading source metadata"

for manifest in sorted((root / "packages/registry").glob("*/package.toml")):
    recipe = tomllib.loads(manifest.read_text())
    if recipe.get("source", {}).get("provider", "archive") != "archive":
        continue
    script = recipe.get("build", {}).get("script_path")
    if not script:
        continue
    text = (root / script).read_text()
    assert not re.search(r"\$\{WASM_POSIX_DEP_(?:VERSION|SOURCE_URL|SOURCE_SHA256):-", text), \
        f"{script}: source metadata must come from package.toml"
    if metadata_read.search(text):
        assert loads_metadata(
            text, "package-build-roots.sh", direct_loader,
        ) or loads_metadata(
            text, "install-package-man-pages.sh", man_loader,
        ), f"{script}: load source metadata before reading it"
PY
echo 'test-package-source-metadata: ok'
