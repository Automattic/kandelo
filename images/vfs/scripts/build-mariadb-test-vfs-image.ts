import { installProductManifest } from "./product-manifest";
import { COREUTILS_ALIASES } from "../lib/init/shell-binaries";
/**
 * Build a fully-bootable VFS image for the MariaDB mysql-test browser
 * runner. dinit, the first user process, brings up the test-server tree:
 *
 *   mariadb-bootstrap (scripted, oneshot) → mariadb (process)
 *
 * Once port 3306 is listening, protected evidence and the browser page run
 * setup SQL followed by selected mysql-test cases. mysqltest is an explicit
 * product input installed in the VFS and remains a transient process rather
 * than a service.
 *
 * Produces: $MARIADB_TEST_VFS_OUT (default:
 * apps/browser-demos/public/mariadb-test.kandelo-disk).
 *
 * Usage:
 *   npx tsx images/vfs/scripts/build-mariadb-test-vfs-image.ts          # curated tests
 *   npx tsx images/vfs/scripts/build-mariadb-test-vfs-image.ts --all    # ALL tests
 */
import { readFileSync, existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { KandeloImageFs } from "../lib/kandelo-image-fs";
import {
  symlink,
} from "../../../host/src/vfs/image-helpers";
import {
  resolveBinary,
  findRepoRoot,
  tryResolveBinary,
} from "../../../host/src/binary-resolver";
import {
  exactVfsImageMetadata,
  installBashAsPosixShell,
  saveImage,
  type ExactVfsImageAbi,
} from "./vfs-image-helpers";
import {
  addDinitManifest,
  type DinitBinaryInputs,
} from "./dinit-image-helpers";
import {
  prepareMariadbWritableDirectories,
} from "./mariadb-image-helpers";
import { copyMariaDbTestSources } from "./mariadb-test-source-copy";
import { ensureSourceExtract } from "./source-extract-helper";

const REPO_ROOT = findRepoRoot();

// 184 tests verified to pass in headless Chromium with MariaDB on kandelo.
const CURATED_TESTS = [
  "1st", "adddate_454", "almost_full", "alter_table_combinations",
  "alter_table_lock", "alter_table_mdev539_maria",
  "alter_table_mdev539_myisam", "analyze", "ansi", "assign_key_cache",
  "auto_increment", "bad_frm_crash_5029", "bench_count_distinct",
  "binary", "bool", "bulk_replace", "change_user", "check_constraint",
  "check_constraint_show", "column_compression_utf16",
  "comment_column", "comment_column2", "comment_database",
  "comment_index", "comment_table", "comments", "constraints",
  "contributors", "create-uca", "create_drop_db", "create_drop_event",
  "create_drop_index", "create_drop_procedure", "create_drop_server",
  "create_drop_trigger", "create_not_windows", "create_replace_tmp",
  "create_w_max_indexes_64", "ctype_cp1250_ch",
  "ctype_cp850", "ctype_cp866", "ctype_dec8", "ctype_filesystem",
  "ctype_hebrew", "ctype_mb", "ctype_partitions", "ctype_uca_partitions",
  "ctype_ucs2_query_cache", "ctype_utf16_def", "ctype_utf32_def",
  "ctype_utf32_innodb", "ctype_utf8_def_upgrade",
  "ctype_utf8mb4_unicode_ci_def", "datetime_456", "delayed_blob",
  "deprecated_features", "fulltext2", "fulltext3", "fulltext_update",
  "fulltext_var", "func_bit", "func_digest", "func_encrypt",
  "func_encrypt_nossl", "func_encrypt_ucs2", "func_equal", "func_int",
  "func_op", "func_sapdb", "func_test", "func_timestamp", "gcc296",
  "gis-alter_table_online", "gis-json", "gis-rt-precise",
  "greedy_optimizer", "handler_read_last", "help",
  "implicit_char_to_num_conversion", "in_datetime_241",
  "index_intersect", "information_schema2",
  "information_schema_chmod", "information_schema_parameters",
  "information_schema_part", "information_schema_prepare",
  "information_schema_routines", "information_schema_stats",
  "innodb_ignore_builtin", "insert_returning_datatypes",
  "insert_update_autoinc-7150", "join_crash", "key_primary",
  "last_value", "log_slow_filter", "log_state_bug33693", "long_tmpdir",
  "long_unique_bugs_no_sp_protocol", "long_unique_delayed",
  "lowercase_table5", "lowercase_table_grant", "lowercase_utf8",
  "mdev_14586", "mdev19198", "mdev316", "mix2_myisam_ucs2",
  "multi_statement", "myisam-system", "myisam_enable_keys-10506",
  "myisam_mrr", "mysql5613mysql", "mysql57_virtual", "mysqltest_256",
  "negation_elimination", "no-threads", "no_binlog", "null_key", "odbc",
  "opt_trace_default", "opt_trace_index_merge", "opt_trace_ucs2",
  "order_by_sortkey", "order_by_zerolength-4285",
  "order_fill_sortbuf", "partition_bug18198",
  "partition_cache_myisam", "partition_charset", "partition_default",
  "partition_error", "partition_list", "ps_10nestset", "ps_1general",
  "selectivity_notembedded", "set_statement",
  "set_statement_notembedded", "show_create_user",
  "show_function_with_pad_char_to_full_length",
  "show_row_order-9226", "signal_demo1", "signal_demo2", "signal_demo3",
  "signal_sqlmode", "single_delete_update",
  "skip_log_bin", "sp-bugs2", "sp-condition-handler", "sp-destruct",
  "sp-memory-leak", "sp-no-code", "sp-no-valgrind", "sp-ucs2", "sp-vars",
  "sp_gis", "sp_missing_4665", "sql_mode_pad_char_to_full_length",
  "stat_tables_missing", "statement-expr", "str_to_datetime_457",
  "strict_autoinc_1myisam", "strict_autoinc_3heap", "subselect_gis",
  "subselect_sj_aria", "sysdate_is_now", "table_elim_debug",
  "table_options", "tablelock", "tablespace", "temp_table_frm",
  "temporal_literal", "timezone4", "trigger_no_defaults-11698",
  "type_char", "type_date_round", "type_datetime_round",
  "type_hex_hybrid", "type_interval", "type_nchar", "type_num",
  "type_row", "type_set", "type_temporal_mariadb53",
  "type_temporal_mysql56", "type_time_round", "varbinary",
];



export interface MariadbTestVfsInputs {
  mariadbd: Uint8Array;
  mysqltest: Uint8Array;
  bash: Uint8Array;
  dash: Uint8Array;
  coreutils: Uint8Array;
  dinit: DinitBinaryInputs;
  services: Uint8Array;
  systemTablesDirectory: string;
  testSuiteDirectory: string;
  includeAll: boolean;
  outputPath: string;
  targetAbi?: ExactVfsImageAbi;
}

export async function buildMariadbTestVfsImage(
  inputs: MariadbTestVfsInputs,
): Promise<void> {
  const systemTablesPath = join(
    inputs.systemTablesDirectory,
    "mysql_system_tables.sql",
  );
  const systemDataPath = join(
    inputs.systemTablesDirectory,
    "mysql_system_tables_data.sql",
  );
  if (!existsSync(join(inputs.testSuiteDirectory, "main"))) {
    throw new Error("MariaDB staged test-suite input omits main/");
  }
  if (!existsSync(systemTablesPath) || !existsSync(systemDataPath)) {
    throw new Error("MariaDB staged system-tables input is incomplete");
  }
  for (const [label, bytes] of [
    ["mariadbd", inputs.mariadbd],
    ["mysqltest", inputs.mysqltest],
    ["bash", inputs.bash],
    ["dash", inputs.dash],
    ["coreutils", inputs.coreutils],
    ["services", inputs.services],
  ] as const) {
    if (bytes.byteLength === 0) throw new Error(`MariaDB staged ${label} is empty`);
  }

  console.log("==> Building MariaDB test-runner VFS image");

  const fs = KandeloImageFs.create();
  // The declared capacity the product's publication gate checks the artifact
  // against. The SharedArrayBuffer it used to come from was never anything but
  // the old constructor's first argument.
  fs.setImageCapacity(256 * 1024 * 1024);

  installProductManifest(fs, "mariadb-test-layout");
  prepareMariadbWritableDirectories(fs);

  installProductManifest(fs, "mariadb-test-tmp");

  // bash as /bin/sh, plus coreutils, for the bootstrap wrapper script (sh,
  // sleep, kill). Every Kandelo image binds /bin/sh to bash; dash stays an
  // ordinary command at its own name.
  installBashAsPosixShell(fs, inputs.bash);
  installProductManifest(fs, "mariadb-test-commands", { dash: inputs.dash, coreutils: inputs.coreutils });
  for (const path of COREUTILS_ALIASES) {
    symlink(fs, "/bin/coreutils", path);
  }

  installProductManifest(fs, "mariadb-test-server", { mariadbd: inputs.mariadbd, mysqltest: inputs.mysqltest });

  const systemTables = readFileSync(systemTablesPath, "utf-8");
  const systemData = readFileSync(systemDataPath, "utf-8");
  const bootstrapSql = `use mysql;\n${systemTables}\n${systemData}\nCREATE DATABASE IF NOT EXISTS test;\n`;
  installProductManifest(fs, "mariadb-test-bootstrap", { "bootstrap-sql": new TextEncoder().encode(bootstrapSql) });

  installProductManifest(fs, "mariadb-test-bootstrap-scripts");

  console.log(
    inputs.includeAll
      ? "  Writing ALL .test files and required fixtures..."
      : "  Writing curated .test files and required fixtures...",
  );
  const testCount = copyMariaDbTestSources(fs, inputs.testSuiteDirectory, {
    includeAll: inputs.includeAll,
    curatedTests: CURATED_TESTS,
  });
  console.log(`    ${testCount} test files`);

  // Setup and reset SQL test files (run by the page after server-ready)
  installProductManifest(fs, "mariadb-test-sql");

  // dinit service tree. The canonical product boot contract selects the
  // mariadb leaf so container mode keeps the database tree running.
  addDinitManifest(fs, "mariadb-test-services", {
    binaries: inputs.dinit,
    services: inputs.services,
  });

  await saveImage(fs, inputs.outputPath, inputs.targetAbi === undefined
    ? {}
    : {
        kernelAbi: inputs.targetAbi.version,
        metadata: exactVfsImageMetadata(
          inputs.targetAbi,
          "images/vfs/scripts/build-mariadb-test-vfs-image.ts",
        ),
      });
  console.log(`==> Wrote ${inputs.outputPath} (${testCount} test files)`);
}

async function main(): Promise<void> {
  const legacyInstall = join(REPO_ROOT, "packages/registry/mariadb/mariadb-install");
  const source = ensureSourceExtract("mariadb", REPO_ROOT);
  const systemTablesDirectory = existsSync(
    join(legacyInstall, "share/mysql/mysql_system_tables.sql"),
  ) ? join(legacyInstall, "share/mysql") : join(source, "scripts");
  const testSuiteDirectory = existsSync(join(legacyInstall, "mysql-test"))
    ? join(legacyInstall, "mysql-test")
    : join(source, "mysql-test");
  const mariadbRoot = process.env.WASM_POSIX_DEP_MARIADB_DIR;
  const bashRoot = process.env.WASM_POSIX_DEP_BASH_DIR;
  const dashRoot = process.env.WASM_POSIX_DEP_DASH_DIR;
  const coreutilsRoot = process.env.WASM_POSIX_DEP_COREUTILS_DIR;
  const dinitRoot = process.env.WASM_POSIX_DEP_DINIT_DIR;
  const dinitPath = dinitRoot
    ? join(dinitRoot, "dinit.wasm")
    : tryResolveBinary("programs/dinit/dinit.wasm") ??
      join(REPO_ROOT, "packages/registry/dinit/bin/dinit.wasm");
  const dinitctlPath = dinitRoot
    ? join(dinitRoot, "dinitctl.wasm")
    : tryResolveBinary("programs/dinit/dinitctl.wasm") ??
      join(REPO_ROOT, "packages/registry/dinit/bin/dinitctl.wasm");
  await buildMariadbTestVfsImage({
    mariadbd: new Uint8Array(readFileSync(mariadbRoot
      ? join(mariadbRoot, "mariadbd.wasm")
      : resolveBinary("programs/mariadb/mariadbd.wasm"))),
    mysqltest: new Uint8Array(readFileSync(mariadbRoot
      ? join(mariadbRoot, "mysqltest.wasm")
      : resolveBinary("programs/mariadb/mysqltest.wasm"))),
    bash: new Uint8Array(readFileSync(bashRoot
      ? join(bashRoot, "bash.wasm")
      : resolveBinary("programs/bash/bash.wasm"))),
    dash: new Uint8Array(readFileSync(dashRoot
      ? join(dashRoot, "dash.wasm")
      : resolveBinary("programs/dash.wasm"))),
    coreutils: new Uint8Array(readFileSync(coreutilsRoot
      ? join(coreutilsRoot, "coreutils.wasm")
      : resolveBinary("programs/coreutils/coreutils.wasm"))),
    dinit: {
      dinit: new Uint8Array(readFileSync(dinitPath)),
      dinitctl: new Uint8Array(readFileSync(dinitctlPath)),
    },
    services: new Uint8Array(readFileSync(join(REPO_ROOT, "images/rootfs/etc/services"))),
    systemTablesDirectory,
    testSuiteDirectory,
    includeAll: process.argv.includes("--all"),
    outputPath: process.env.MARIADB_TEST_VFS_OUT ??
      join(REPO_ROOT, "apps/browser-demos/public/mariadb-test.kandelo-disk"),
  });
}

const invokedPath = process.argv[1] ? pathToFileURL(resolve(process.argv[1])).href : "";
if (import.meta.url === invokedPath) {
  main().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
