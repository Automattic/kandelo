#!/usr/bin/env bash
# Assemble the upstream MariaDB test runner with its checked fixture inputs.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"

suite=curated
if [ "${1:-}" = --all ]; then
  suite=all
  shift
fi
if [ "$#" -ne 0 ]; then
  echo "Usage: build-mariadb-test-vfs-image.sh [--all]" >&2
  exit 2
fi
output="${MARIADB_TEST_VFS_OUT:-$REPO_ROOT/apps/browser-demos/public/mariadb-test.kandelo-disk}"

if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
  xtask=("$WASM_POSIX_XTASK_BIN")
else
  host_target="$(rustc -vV | awk '/^host: / {print $2}')"
  [ -n "$host_target" ] || { echo "ERROR: rustc did not report its host target" >&2; exit 1; }
  xtask=(cargo run --locked --quiet -p xtask --target "$host_target" --)
fi
for package in mariadb bash dash coreutils dinit grep diffutils patch perl-browser-bundle; do
  key="WASM_POSIX_DEP_$(tr '[:lower:]-' '[:upper:]_' <<< "$package")_DIR"
  if [ -z "${!key:-}" ]; then
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
      echo "ERROR: the MariaDB test image recipe requires $key" >&2
      exit 1
    fi
    case "$package" in
      dash) artifact=programs/dash.wasm ;;
      diffutils) artifact=programs/diffutils/diff.wasm ;;
      perl-browser-bundle) artifact=programs/wasm32/perl.zip ;;
      mariadb) artifact=programs/mariadb/mariadbd.wasm ;;
      *) artifact="programs/$package/$package.wasm" ;;
    esac
    if projected="$("$REPO_ROOT/scripts/resolve-binary.sh" "$artifact" 2>/dev/null)"; then
      dependency="$(dirname "$projected")"
      case "$package" in
        mariadb)
          if [ ! -f "$dependency/mysqltest.wasm" ] || [ ! -f "$dependency/mariadb-dump.wasm" ] || \
             [ ! -s "$dependency/mariadb-conv.wasm" ] || [ ! -s "$dependency/mariadb-plugin.wasm" ] || \
             [ ! -s "$dependency/mariadb-errmsg.zip" ] || \
             [ ! -s "$dependency/qa_auth_client.so" ] || \
             [ ! -f "$dependency/share/mysql/mysql_system_tables.sql" ] || \
             [ ! -f "$dependency/share/mysql/mysql_performance_tables.sql" ] || \
             [ ! -f "$dependency/share/mysql/mysql_system_tables_data.sql" ]; then dependency=; fi
          ;;
        dinit)
          if [ ! -f "$dependency/dinitctl.wasm" ]; then dependency=; fi
          ;;
      esac
    else
      dependency=
    fi
    if [ -z "$dependency" ]; then
      dependency="$("${xtask[@]}" build-deps resolve "$package")"
    fi
    export "$key=$dependency"
  fi
done
programs=()
for binding in "bash=$WASM_POSIX_DEP_BASH_DIR/bash.wasm" "dash=$WASM_POSIX_DEP_DASH_DIR/dash.wasm" \
  "coreutils=$WASM_POSIX_DEP_COREUTILS_DIR/coreutils.wasm" "dinit=$WASM_POSIX_DEP_DINIT_DIR/dinit.wasm" \
  "dinitctl=$WASM_POSIX_DEP_DINIT_DIR/dinitctl.wasm" "mariadbd=$WASM_POSIX_DEP_MARIADB_DIR/mariadbd.wasm" \
  "mariadb=$WASM_POSIX_DEP_MARIADB_DIR/mariadb.wasm" "mysqltest=$WASM_POSIX_DEP_MARIADB_DIR/mysqltest.wasm" \
  "grep=$WASM_POSIX_DEP_GREP_DIR/grep.wasm" "diff=$WASM_POSIX_DEP_DIFFUTILS_DIR/diff.wasm" \
  "patch=$WASM_POSIX_DEP_PATCH_DIR/patch.wasm"; do
  program="${binding#*=}"
  [ -s "$program" ] || { echo "ERROR: MariaDB test program is missing or empty: $program" >&2; exit 1; }
  programs+=(--artifact "${binding%%=*}=$(realpath -- "$program")")
done

mkdir -p -- "$(dirname "$output")"
stage="$(mktemp -d "$(dirname "$output")/.mariadb-test-vfs.XXXXXX")"
stage="$(realpath -- "$stage")"
trap 'rm -rf -- "$stage"' EXIT
node --import tsx "$SCRIPT_DIR/mariadb-test-source-copy.ts" "$stage/mysql-test" "$suite" \
  "$stage/bootstrap-fixtures"
unzip -q "$WASM_POSIX_DEP_MARIADB_DIR/mariadb-errmsg.zip" -d "$stage/message-catalogs"

# Use shared upstream MTR defaults in both test hosts.
test_config=images/vfs/manifests/products/mariadb-test/files/etc/mariadb/test-server.cnf
cp -- "$test_config" "$stage/my.cnf"
printf '\n' >> "$stage/my.cnf"
awk -v vardir=/var/lib/kandelo-tests/mariadb/var '
  /^[[:space:]]*default-storage-engine[[:space:]]*=/ { engine++; print }
  /^[[:space:]]*use_stat_tables[[:space:]]*=/ { stats++; print }
  /^[[:space:]]*log-bin-trust-function-creators[[:space:]]*=/ { functions++; print }
  /^[[:space:]]*loose-innodb_buffer_pool_size[[:space:]]*=/ { pool++; print }
  /^[[:space:]]*loose-innodb_log_file_size[[:space:]]*=/ { redo++; print }
  /^[[:space:]]*loose-enable-performance-schema[[:space:]]*$/ {
    perf_schema++; print "performance-schema=ON"
  }
  /^[[:space:]]*loose-performance-schema-[^[:space:]=]+[[:space:]]*=/ { print }
  /^[[:space:]]*secure-file-priv[[:space:]]*=[[:space:]]*@ENV\.MYSQLTEST_VARDIR[[:space:]]*$/ {
    imports++; print "secure-file-priv=" vardir
  }
  END {
    if (engine != 1 || stats != 1 || functions != 1 || pool != 1 || redo != 1 || imports != 1 || perf_schema != 1)
      exit 1
  }
' "$stage/mysql-test/include/default_mysqld.cnf" >> "$stage/my.cnf" || {
  echo "ERROR: expected exactly one upstream MTR default for each selected setting" >&2
  exit 1
}

tables="$WASM_POSIX_DEP_MARIADB_DIR/share/mysql"
{
  printf 'use mysql;\n'
  cat "$tables/mysql_system_tables.sql"
  printf '\n'
  # MTR runs this before loading the system table data. It also reserves
  # the schema name when the server is built without Performance Schema.
  cat "$tables/mysql_performance_tables.sql"
  printf '\n'
  cat "$tables/mysql_system_tables_data.sql"
  printf '\n'
  cat "$stage/bootstrap-fixtures/mysql_test_data_timezone.sql"
  printf '\n'
  cat "$stage/bootstrap-fixtures/mysql_test_db.sql"
  # mysql-test-run retains the test database grants and removes anonymous accounts.
  printf "\nDELETE FROM mysql.global_priv WHERE user = '';\n"
} > "$stage/bootstrap.sql"

# Treat mysqltest comment lines as MTR's SQL bootstrap converter does. The
# SQL client takes the delimiter token without the command's trailing semicolon.
{
  for fixture in mtr_warnings.sql mtr_check.sql; do
    awk '/^[[:space:]]*--/ { next } $0 == "delimiter ||;" { print "delimiter ||"; next } { print }' \
      "$stage/mysql-test/include/$fixture"
    printf '\ndelimiter ;\n'
  done
} > "$stage/mtr-schema.sql"

products=images/vfs/manifests/products
manifest="$products/mariadb-test.kandelo-manifest"
disk="$stage/mariadb-test.kandelo-disk"
env -u SOURCE_DATE_EPOCH "${xtask[@]}" vfs-image build "$manifest#layout" images/rootfs \
  --manifest-fragment "$manifest#commands" \
  --manifest-fragment 'images/vfs/manifests/shell/coreutils-aliases.kandelo-manifest#aliases' \
  --manifest-fragment "$manifest#server" --manifest-fragment "$manifest#bootstrap" \
  --manifest-fragment "$manifest#bootstrap-scripts" --manifest-fragment "$manifest#$suite" \
  --manifest-fragment "$manifest#fixtures" --manifest-fragment "$manifest#sql" \
  --manifest-fragment "$manifest#test-interpreters" \
  --manifest-fragment "$manifest#maintenance" \
  --manifest-fragment "$products/dinit.kandelo-manifest#binaries" \
  --manifest-fragment "$products/dinit.kandelo-manifest#accounts" \
  --manifest-fragment "$products/dinit.kandelo-manifest#services" \
  --manifest-fragment "$products/dinit.kandelo-manifest#runtime" \
  --manifest-fragment "$manifest#services" \
  --standalone-product --resolver-artifacts --max-size "$((256 * 1024 * 1024))" --compress \
  "${programs[@]}" --artifact "bootstrap-sql=$stage/bootstrap.sql" --artifact "system-tables=$tables" \
  --artifact "test-server-config=$stage/my.cnf" \
  --artifact "message-catalogs=$stage/message-catalogs" --artifact "mtr-schema=$stage/mtr-schema.sql" \
  --artifact "services=$REPO_ROOT/images/rootfs/etc/services" --artifact "mysql-test=$stage/mysql-test" \
  -o "$disk"
node --import tsx scripts/check-image-layout.ts --build-reader "$disk"
mv -f -- "$disk" "$output"
