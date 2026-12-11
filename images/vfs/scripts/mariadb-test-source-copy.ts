import { readProductManifest } from "./product-manifest";
import {
  constants,
  copyFileSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { ensureSourceExtract } from "./source-extract-helper";

export interface MariaDbTestSourceCopyOptions {
  includeAll: boolean;
  curatedTests: readonly string[];
}

function requireRegularTestSource(path: string): Uint8Array {
  const stat = lstatSync(path);
  if (!stat.isFile()) {
    throw new Error(`MariaDB test source entry is not a regular file: ${path}`);
  }
  return new Uint8Array(readFileSync(path));
}

function adjustLegacyInnoDbFixture(source: Uint8Array): Uint8Array {
  const removeLegacyTable = "remove_file $datadir/test/t1.frm;";
  const expected = [
    "--error ER_UNKNOWN_STORAGE_ENGINE",
    "show create table t1;",
    removeLegacyTable,
  ].join("\n");
  const text = new TextDecoder().decode(source);
  const offset = text.indexOf(expected);
  if (offset === -1 || offset !== text.lastIndexOf(expected)) {
    throw new Error("MariaDB bad_frm_crash_5029 no longer has the expected InnoDB assertion");
  }
  // The upstream fixture expects InnoDB to be disabled. This guest also runs
  // tests that need it. The unattached .frm produces a different error when
  // the engine is available.
  const assertion = [
    "let $legacy_frm_error=`SELECT IF(COUNT(*) = 1, 'ER_NO_SUCH_TABLE_IN_ENGINE', 'ER_UNKNOWN_STORAGE_ENGINE') " +
      "FROM information_schema.ENGINES WHERE ENGINE='InnoDB' AND SUPPORT IN ('YES', 'DEFAULT')`;",
    "--error $legacy_frm_error",
    "show create table t1;",
    removeLegacyTable,
    // Evict the InnoDB table definition before loading the Aria .frm as t1.
    "flush tables t1;",
  ].join("\n");
  return new TextEncoder().encode(text.replace(expected, () => assertion));
}

const hostnameDependentExplainPlans = [
  {
    test: "explain_non_select",
    query: "EXPLAIN UPDATE v1, mysql.user SET v1.a = v1.a + 1;",
    tables: ["t1", "global_priv"],
  },
  {
    test: "selectivity_no_engine",
    query: "EXPLAIN\nSELECT * FROM t1 AS a NATURAL JOIN t1 AS b;",
    tables: ["a", "b"],
  },
] as const;

function adjustHostnameDependentExplainFixture(
  source: Uint8Array,
  plan: (typeof hostnameDependentExplainPlans)[number],
): Uint8Array {
  const text = new TextDecoder().decode(source);
  const query = `${plan.query}\n`;
  const offset = text.indexOf(query);
  if (offset === -1 || offset !== text.lastIndexOf(query)) {
    throw new Error(`MariaDB ${plan.test} no longer has the expected EXPLAIN`);
  }
  const portableQuery = [
    "# Bootstrap accounts vary with the server hostname. Check the plan shape",
    "# and statement lifecycle independently of the estimated row counts.",
    "--replace_column 9 #",
    query,
  ].join("\n");
  return new TextEncoder().encode(text.replace(query, () => portableQuery));
}

function adjustDumpNoBinlogFixture(source: Uint8Array): Uint8Array {
  const text = new TextDecoder().decode(source);
  const command = "--exec $MYSQL_DUMP --compact --master-data=2 test";
  const dumpPosition = "--replace_regex /MASTER_LOG_POS=[0-9]+/XX/";
  const executableName = "--replace_result mariadb-dump.exe mariadb-dump";
  const expectedExit = "--error 2";
  const merged = [dumpPosition, executableName, expectedExit, `${command} 2>&1`, ""].join("\n");
  const offset = text.indexOf(merged);
  if (offset === -1 || offset !== text.lastIndexOf(merged)) {
    throw new Error("MariaDB mysqldump-no-binlog no longer has the expected dump command");
  }

  const stdout = "$MYSQLTEST_VARDIR/mysqldump-no-binlog.stdout";
  const stderr = "$MYSQLTEST_VARDIR/mysqldump-no-binlog.stderr";
  const streams = [
    "# Compare diagnostics and dump output in a fixed order across libc implementations.",
    expectedExit,
    `${command} > "${stdout}" 2> "${stderr}"`,
    executableName,
    `--cat_file ${stderr}`,
    dumpPosition,
    `--cat_file ${stdout}`,
    `--remove_file ${stderr}`,
    `--remove_file ${stdout}`,
    "",
  ].join("\n");
  return new TextEncoder().encode(text.replace(merged, () => streams));
}

function adjustMysqlClientFixture(source: Uint8Array): Uint8Array {
  const commands = [
    ['--exec $MYSQL test 2>&1 < "./main/mysql_delimiter.sql"',
      '--exec $MYSQL test < "./main/mysql_delimiter.sql"'],
    ...[
      String.raw`select 1; \! echo foo; select 0`,
      String.raw`select 2; \T echo foo; select 0`,
      String.raw`select 3; \. echo.foo; select 0`,
    ].map(sql => {
      const command = `--exec $MYSQL --sandbox -Ne "${sql}"`;
      return [`${command} 2>&1`, command];
    }),
  ];
  const stdout = "$MYSQLTEST_VARDIR/mysql-client.stdout";
  const stderr = "$MYSQLTEST_VARDIR/mysql-client.stderr";
  // Keep the expected bytes of both streams and the preceding --error
  // assertion. Musl and glibc can flush a merged stdout/stderr pipe in
  // different orders.
  let text = Buffer.from(source).toString("latin1");
  for (const [merged, command] of commands) {
    const line = `${merged}\n`;
    const offset = text.indexOf(line);
    if (offset === -1 || offset !== text.lastIndexOf(line)) {
      throw new Error("MariaDB mysql no longer has an expected client command");
    }
    const streams = [
      `${command} > "${stdout}" 2> "${stderr}"`,
      `--cat_file ${stderr}`,
      `--cat_file ${stdout}`,
      `--remove_file ${stderr}`,
      `--remove_file ${stdout}`,
      "",
    ].join("\n");
    text = text.replace(line, () => streams);
  }
  return Buffer.from(text, "latin1");
}

export function useDeterministicMariaDbDumpDnsFixture(source: Uint8Array): Uint8Array {
  // The upstream fixture contains legacy bytes. Latin-1 keeps each byte
  // distinct while the ASCII host and expected diagnostic are rewritten.
  const text = Buffer.from(source).toString("latin1");
  const host = "-hunknownhost --dump-slave";
  const diagnostic = "/'unknownhost' \\(.*\\)/'unknownhost'/";
  for (const entry of [host, diagnostic]) {
    const offset = text.indexOf(entry);
    if (offset === -1 || offset !== text.lastIndexOf(entry)) {
      throw new Error("MariaDB mysqldump no longer has the expected unknown host check");
    }
  }
  // The .invalid suffix makes resolution fail on both the Node and browser
  // hosts before the client tries to open a MySQL connection.
  return Buffer.from(text
    .replace(host, "-hunknownhost.invalid --dump-slave")
    .replace(diagnostic, "/'unknownhost\\.invalid' \\(.*\\)/'unknownhost'/"), "latin1");
}

function readPortableMainTestSource(path: string): Uint8Array {
  const source = requireRegularTestSource(path);
  const name = basename(path);
  if (name === "mysql.test") return adjustMysqlClientFixture(source);
  if (name === "mysqldump-no-binlog.test") return adjustDumpNoBinlogFixture(source);
  if (name === "mysqldump.test") return useDeterministicMariaDbDumpDnsFixture(source);
  const plan = hostnameDependentExplainPlans.find(({ test }) => name === `${test}.test`);
  return plan ? adjustHostnameDependentExplainFixture(source, plan) : source;
}

export function readMariaDbTestResult(path: string): Uint8Array {
  const source = readFileSync(path);
  const plan = hostnameDependentExplainPlans.find(({ test }) => basename(path) === `${test}.result`);
  if (!plan) return source;

  const text = source.toString("utf8");
  const query = `${plan.query}\n`;
  const offset = text.indexOf(query);
  if (offset === -1 || offset !== text.lastIndexOf(query)) {
    throw new Error(`MariaDB ${plan.test} no longer has the expected EXPLAIN result`);
  }
  const start = offset + query.length;
  const lines = text.slice(start).split("\n");
  if (lines[0]?.split("\t")[8] !== "rows") {
    throw new Error(`MariaDB ${plan.test} has an unexpected EXPLAIN result header`);
  }
  for (const [index, table] of plan.tables.entries()) {
    const row = index + 1;
    const columns = lines[row]?.split("\t");
    if (!columns || columns.length !== 10 || columns[2] !== table || !/^(?:\d+|#)$/.test(columns[8])) {
      throw new Error(`MariaDB ${plan.test} has an unexpected plan row for ${table}`);
    }
    columns[8] = "#";
    lines[row] = columns.join("\t");
  }
  return Buffer.from(text.slice(0, start) + lines.join("\n"));
}

export function stageMariaDbStockSources(mysqlTestDir: string, destination: string): void {
  cpSync(mysqlTestDir, destination, {
    recursive: true,
    verbatimSymlinks: true,
    mode: constants.COPYFILE_FICLONE,
  });
  // MTR supplies its own service lifecycle, capabilities, and server options.
  // Overlay only the portable assertions that are shared with the image runner.
  for (const name of ["mysql", "mysqldump-no-binlog", ...hostnameDependentExplainPlans.map(({ test }) => test)]) {
    const test = join("main", `${name}.test`);
    const result = join("main", `${name}.result`);
    writeFileSync(join(destination, test), readPortableMainTestSource(join(mysqlTestDir, test)));
    writeFileSync(join(destination, result), readMariaDbTestResult(join(mysqlTestDir, result)));
  }
}

const fixtureMounts = [
  ...readProductManifest("mariadb-test#all"),
  ...readProductManifest("mariadb-test#fixtures"),
].map(entry => {
  if (entry.kind !== "node" || (entry.type !== "d" && entry.type !== "f") || !entry.artifactSource) {
    throw new Error("MariaDB test manifest needs staged fixture files or directories");
  }
  return { path: entry.path, source: entry.artifactSource, id: entry.id, type: entry.type };
});
const testMount = fixtureMounts.find(entry => entry.id === "tests" && entry.type === "d");
if (!testMount) throw new Error("MariaDB test manifest is missing the test mount");
const testRoot = testMount.path;
const testSource = testMount.source;

export function curatedMariaDbTestNames(): string[] {
  return readProductManifest("mariadb-test#curated").map(entry => {
    if (entry.kind !== "node" || entry.type !== "f" || !entry.artifactSource ||
        !entry.artifactSource.startsWith(`${testSource}/`)) {
      throw new Error("MariaDB curated test manifest needs staged test files");
    }
    const name = entry.artifactSource.slice(testSource.length + 1);
    if (!/^[A-Za-z0-9_-]+\.test$/.test(name) || entry.path !== `${testRoot}/${name}` ||
        entry.mode !== 0o644 || entry.uid !== 0 || entry.gid !== 0) {
      throw new Error(`Invalid MariaDB curated test declaration: ${entry.path}`);
    }
    return name.slice(0, -".test".length);
  });
}

function copyFixtureTree(source: string, destination: string): number {
  if (!lstatSync(source).isDirectory()) throw new Error(`Invalid MariaDB test fixture tree: ${source}`);
  mkdirSync(destination, { recursive: true });
  let files = 0;
  for (const entry of readdirSync(source, { withFileTypes: true })) {
    const from = join(source, entry.name);
    const to = join(destination, entry.name);
    if (entry.isDirectory()) {
      files += copyFixtureTree(from, to);
    } else if (entry.isFile()) {
      copyFileSync(from, to);
      files++;
    } else {
      throw new Error(`MariaDB test fixture entry is not a regular file: ${from}`);
    }
  }
  return files;
}

function appendMysqlTestInclude(path: string, commands: readonly string[]): void {
  const source = readFileSync(path, "utf8");
  const separator = source.endsWith("\n") ? "" : "\n";
  writeFileSync(path, source + separator + commands.join("\n") + "\n");
}

function stageStatTableSettings(mysqlTestDir: string, destination: string): void {
  const includeSource = join(mysqlTestDir, "include");
  const includeDestination = join(destination, "include");
  const options = readFileSync(join(includeSource, "have_stat_tables.opt"), "utf8").trim();
  const testMode = /^--use-stat-tables=(['"]?)([a-z_]+)\1$/i.exec(options)?.[2];
  if (!testMode) {
    throw new Error("MariaDB have_stat_tables.opt needs a single use-stat-tables option");
  }
  const serverConfig = readFileSync(join(includeSource, "default_mysqld.cnf"), "utf8");
  const defaultModes = [...serverConfig.matchAll(/^[ \t]*use_stat_tables[ \t]*=[ \t]*([a-z_]+)[ \t]*\r?$/gim)];
  if (defaultModes.length !== 1) {
    throw new Error("MariaDB default_mysqld.cnf needs a single use_stat_tables setting");
  }

  // MTR applies an include's companion .opt before launching the server.
  // The image runners reuse a server, so set the dynamic option on both the
  // server and current mysqltest connection after the upstream capability check.
  const include = join(includeDestination, "have_stat_tables.inc");
  const testSettings = [
    "--let $kandelo_stat_tables_query_log = $ENABLED_QUERY_LOG",
    "--disable_query_log",
    `SET GLOBAL use_stat_tables = '${testMode}';`,
    `SET SESSION use_stat_tables = '${testMode}';`,
    "if ($kandelo_stat_tables_query_log)",
    "{",
    "  --enable_query_log",
    "}",
  ];
  appendMysqlTestInclude(include, testSettings);
  writeFileSync(
    join(includeDestination, "kandelo-reset-stat-tables.inc"),
    `SET GLOBAL use_stat_tables = '${defaultModes[0][1]}';\n`,
  );
}

/**
 * Stage the declared MariaDB test closure without best-effort omissions.
 *
 * The upstream source is pinned, so a missing curated test or fixture tree is
 * a broken build input rather than an optional feature. Any host read, source
 * type, or write failure must abort the artifact build.
 */
export function stageMariaDbTestSources(
  mysqlTestDir: string,
  destination: string,
  options: MariaDbTestSourceCopyOptions,
): number {
  const mainDir = join(mysqlTestDir, testSource);
  const mainFiles = options.includeAll ? readdirSync(mainDir).sort() : [];
  const testFiles = options.includeAll
    ? mainFiles.filter((name) => name.endsWith(".test"))
    : options.curatedTests.map((name) => `${name}.test`);
  // Some main tests source sibling files using paths relative to their script.
  const siblingFixtures = mainFiles.filter((name) => /\.(inc|sql)$/.test(name));
  if (testFiles.length === 0) {
    throw new Error(`No MariaDB test sources were selected from ${mainDir}`);
  }
  if (new Set(testFiles).size !== testFiles.length) {
    throw new Error("MariaDB test source selection contains duplicate entries");
  }

  const stagedTests = join(destination, testSource);
  mkdirSync(stagedTests, { recursive: true });
  for (const fileName of [...testFiles, ...siblingFixtures]) {
    let source = readPortableMainTestSource(join(mainDir, fileName));
    if (fileName === "bad_frm_crash_5029.test") source = adjustLegacyInnoDbFixture(source);
    writeFileSync(join(stagedTests, fileName), source);
  }

  for (const mount of fixtureMounts) {
    if (mount === testMount) continue;
    const source = join(mysqlTestDir, mount.source);
    const target = join(destination, mount.source);
    if (mount.type === "f") {
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, requireRegularTestSource(source));
    } else if (copyFixtureTree(source, target) === 0) {
      throw new Error(`Required MariaDB test fixture tree is empty: ${source}`);
    }
  }
  stageStatTableSettings(mysqlTestDir, destination);
  // Direct runners boot one supervised server. Delegate cases that use the
  // upstream restart protocol to the stock suite instead of killing that server.
  for (const name of ["kill_mysqld.inc", "shutdown_mysqld.inc", "start_mysqld.inc"]) {
    const include = join(destination, "include", name);
    writeFileSync(include, "--skip Requires mysql-test-run server supervision\n" + readFileSync(include, "utf8"));
  }
  // Stock MTR recognizes have_debug.inc in suite.pm before running the case.
  // A direct mysqltest invocation needs the same guard inside the fixture.
  appendMysqlTestInclude(join(destination, "include", "have_debug.inc"), [
    "if (`SELECT COUNT(*) = 0 FROM information_schema.GLOBAL_VARIABLES WHERE VARIABLE_NAME = 'DEBUG_DBUG'`)",
    "{",
    "  --skip Requires debug build",
    "}",
  ]);
  return testFiles.length;
}

const invokedPath = process.argv[1] ? pathToFileURL(resolve(process.argv[1])).href : "";
if (import.meta.url === invokedPath) {
  const [destination, mode, bootstrapFixtures] = process.argv.slice(2);
  if (!destination || !bootstrapFixtures || (mode !== "curated" && mode !== "all")) {
    throw new Error("Usage: mariadb-test-source-copy.ts DESTINATION curated|all BOOTSTRAP_FIXTURES");
  }
  const repo = fileURLToPath(new URL("../../..", import.meta.url));
  const installed = join(repo, "packages/registry/mariadb/mariadb-install/mysql-test");
  const pinnedSource = ensureSourceExtract("mariadb", repo);
  const suite = existsSync(installed) ? installed : join(pinnedSource, "mysql-test");
  const includeAll = mode === "all";
  const count = stageMariaDbTestSources(suite, destination, {
    includeAll,
    curatedTests: includeAll ? [] : curatedMariaDbTestNames(),
  });
  mkdirSync(bootstrapFixtures, { recursive: true });
  for (const name of ["mysql_test_data_timezone.sql", "mysql_test_db.sql"]) {
    const source = requireRegularTestSource(join(pinnedSource, "scripts", name));
    writeFileSync(join(bootstrapFixtures, name), source);
  }
  console.log(`Staged ${count} MariaDB .test fixtures`);
}
