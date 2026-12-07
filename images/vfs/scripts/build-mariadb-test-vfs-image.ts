import { installProductManifest } from "./product-manifest";
import { COREUTILS_ALIASES } from "../lib/init/shell-manifest-files";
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
import { copyMariaDbTestSources, curatedMariaDbTestNames } from "./mariadb-test-source-copy";
import { ensureSourceExtract } from "./source-extract-helper";

const REPO_ROOT = findRepoRoot();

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

  installProductManifest(fs, "mariadb-test#layout");
  prepareMariadbWritableDirectories(fs);

  installProductManifest(fs, "mariadb-test#tmp");

  // bash as /bin/sh, plus coreutils, for the bootstrap wrapper script (sh,
  // sleep, kill). Every Kandelo image binds /bin/sh to bash; dash stays an
  // ordinary command at its own name.
  installBashAsPosixShell(fs, inputs.bash);
  installProductManifest(fs, "mariadb-test#commands", { dash: inputs.dash, coreutils: inputs.coreutils });
  for (const path of COREUTILS_ALIASES) {
    symlink(fs, "/bin/coreutils", path);
  }

  installProductManifest(fs, "mariadb-test#server", { mariadbd: inputs.mariadbd, mysqltest: inputs.mysqltest });

  const systemTables = readFileSync(systemTablesPath, "utf-8");
  const systemData = readFileSync(systemDataPath, "utf-8");
  const bootstrapSql = `use mysql;\n${systemTables}\n${systemData}\nCREATE DATABASE IF NOT EXISTS test;\n`;
  installProductManifest(fs, "mariadb-test#bootstrap", { "bootstrap-sql": new TextEncoder().encode(bootstrapSql) });

  installProductManifest(fs, "mariadb-test#bootstrap-scripts");

  console.log(
    inputs.includeAll
      ? "  Writing ALL .test files and required fixtures..."
      : "  Writing curated .test files and required fixtures...",
  );
  const testCount = copyMariaDbTestSources(fs, inputs.testSuiteDirectory, {
    includeAll: inputs.includeAll,
    curatedTests: inputs.includeAll ? [] : curatedMariaDbTestNames(),
  });
  console.log(`    ${testCount} test files`);

  // Setup and reset SQL test files (run by the page after server-ready)
  installProductManifest(fs, "mariadb-test#sql");

  // dinit service tree. The canonical product boot contract selects the
  // mariadb leaf so container mode keeps the database tree running.
  addDinitManifest(fs, "mariadb-test#services", {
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
