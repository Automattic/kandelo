import { readProductManifest } from "./product-manifest";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import {
  lstatSync,
  readFileSync,
  readdirSync,
} from "node:fs";
import { join } from "node:path";
import {
  ensureDirRecursive,
  walkAndWrite,
  writeVfsBinary,
} from "./vfs-image-helpers";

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

const fixtureMounts = readProductManifest("mariadb-test#fixtures").map(entry => {
  if (entry.kind !== "node" || entry.type !== "d" || !entry.artifactSource) {
    throw new Error("MariaDB test manifest needs staged fixture directories");
  }
  return { path: entry.path, source: entry.artifactSource, id: entry.id };
});
const testMount = fixtureMounts.find(entry => entry.id === "tests");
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

/**
 * Install the declared MariaDB test closure without best-effort omissions.
 *
 * The upstream source is pinned, so a missing curated test or fixture tree is
 * a broken build input rather than an optional feature. Any host read, source
 * type, or VFS write failure must abort the artifact build.
 */
export function copyMariaDbTestSources(
  fs: VfsImageFilesystem,
  mysqlTestDir: string,
  options: MariaDbTestSourceCopyOptions,
): number {
  const mainDir = join(mysqlTestDir, testSource);
  const testFiles = options.includeAll
    ? readdirSync(mainDir).filter((name) => name.endsWith(".test")).sort()
    : options.curatedTests.map((name) => `${name}.test`);
  if (testFiles.length === 0) {
    throw new Error(`No MariaDB test sources were selected from ${mainDir}`);
  }
  if (new Set(testFiles).size !== testFiles.length) {
    throw new Error("MariaDB test source selection contains duplicate entries");
  }

  ensureDirRecursive(fs, testRoot);
  for (const fileName of testFiles) {
    const source = requireRegularTestSource(join(mainDir, fileName));
    writeVfsBinary(
      fs,
      `${testRoot}/${fileName}`,
      fileName === "bad_frm_crash_5029.test" ? adjustLegacyInnoDbFixture(source) : source,
      0o644,
    );
  }

  for (const mount of fixtureMounts) {
    if (mount === testMount) continue;
    const source = join(mysqlTestDir, mount.source);
    if (walkAndWrite(fs, source, mount.path) === 0) {
      throw new Error(`Required MariaDB test fixture tree is empty: ${source}`);
    }
  }
  return testFiles.length;
}
