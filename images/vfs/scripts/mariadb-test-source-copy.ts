import { readProductManifest } from "./product-manifest";
import {
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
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
    const source = requireRegularTestSource(join(mainDir, fileName));
    writeFileSync(
      join(stagedTests, fileName),
      fileName === "bad_frm_crash_5029.test" ? adjustLegacyInnoDbFixture(source) : source,
    );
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
