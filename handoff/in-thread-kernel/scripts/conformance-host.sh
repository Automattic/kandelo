#!/bin/bash
# libc-test and Open POSIX suites on develop 89068a4dec artifacts with the
# host layer (#2033, pre-#1967-rebase patch) applied, stock kernel.
set -u
cd "$(dirname "$0")/dev-wt"
OUT=../conformance-host; mkdir -p $OUT
git checkout -q -- host docs; git clean -qfd host/src/direct
git apply ../host-89068.patch || { echo "apply failed"; exit 1; }
(cd host && npm run build > ../$OUT/build.log 2>&1) || { echo "host build failed"; exit 1; }
scripts/run-libc-tests.sh > $OUT/libc.log 2>&1; echo "libc exit=$?"
[ "${SKIP_POSIX:-}" ] || { scripts/run-posix-tests.sh > $OUT/posix.log 2>&1; echo "posix exit=$?"; }
scripts/run-sortix-tests.sh --all > $OUT/sortix.log 2>&1; echo "sortix exit=$?"
git checkout -q -- host docs; git clean -qfd host/src/direct
(cd host && npm run build > ../$OUT/build-restore.log 2>&1); echo "restored exit=$?"
