/** Run mysql-test through the packaged MariaDB guest on the supported Node host. */
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { NodeKernelHost } from "../../../../host/src/node-kernel-host";
import { readGuestJob } from "../../../../host/test/fixtures/guest-job";
import { resolveBinary } from "../../../../host/src/binary-resolver";
import { hostMountSpecFromProductMounts, type VfsMountIntentV1 } from "../../../../host/src/vfs/product-mount-contract";
import catalog from "../../../../images/vfs/products/generated/catalog.json";
import { MARIADB_GID, MARIADB_UID } from "../../../../images/vfs/scripts/mariadb-image-helpers";
import { ensureSourceExtract } from "../../../../images/vfs/scripts/source-extract-helper";
import { prepareRuntimeMetadataXtask } from "../../../../scripts/package-runtime-file";

import { MARIADB_TEST_ROOT as testRoot, MARIADB_TEST_SOCKET, mariaDbTestEnvironment } from "./environment";
import { mariaDbTestNamesInImage } from "./image-cases";

const testDirectory = `${testRoot}/main`;
const port = 3306;
const bootTimeoutMs = 120_000;
const repoRoot = fileURLToPath(new URL("../../../..", import.meta.url));
const legacySuite = join(repoRoot, "packages/registry/mariadb/mariadb-install/mysql-test");
// tools/xtask/src/mariadb_test.rs owns the curated selection and the
// expected results the image runners compare; the image build stages the
// same tests.
const xtask = prepareRuntimeMetadataXtask(repoRoot);
const curatedTests = new Set(
  execFileSync(xtask, ["mariadb-test", "curated-names"], { cwd: repoRoot, encoding: "utf8" })
    .split("\n")
    .filter(name => name !== ""),
);

interface ResultFiles {
  /** The upstream mysql-test tree; recorded results are written back here. */
  directory: string;
  /** The tree's main/*.result files as the runner compares them. */
  compared: string;
  record: boolean;
}

class MariaDbServiceExit extends Error {}

function reportTest(name: string, status: "pass" | "skip" | "fail", elapsed: number, stderr: string): void {
  console.log(JSON.stringify({ test: name, status, time_ms: elapsed, stderr, curated: curatedTests.has(name) }));
}

async function runGuest(
  image: Uint8Array,
  tests: string[],
  first: number,
  timeoutMs: number,
  resultFiles?: ResultFiles,
): Promise<number> {
  const product = catalog.products.find(({ manifest }) => manifest.id === "test-mariadb")?.manifest;
  if (product === undefined) throw new Error("Missing the canonical MariaDB test product");
  const { boot } = product;
  let stderr = "";
  const host = new NodeKernelHost({
    rootfsImage: image,
    rootfsMountSpec: hostMountSpecFromProductMounts(product.mounts as VfsMountIntentV1[]),
    maxWorkers: 12,
    offlineEgressLink: true,
    onStderr: (_pid, data) => {
      stderr = (stderr + Buffer.from(data)).slice(-4_096);
    },
  });

  const mysqltest = async (test: string, limit: number, resultPath?: string) => {
    const id = randomUUID();
    const startedAt = performance.now();
    const argv = [
      "mysqltest", "--no-defaults", "--host=127.0.0.1", `--port=${port}`, "--user=root", "--database=test",
      `--test-file=${testDirectory}/${test}.test`, `--basedir=${testRoot}`, "--tmpdir=/tmp", "--silent", "--protocol=tcp",
      `--socket=${MARIADB_TEST_SOCKET}`,
    ];
    const guestResult = `/tmp/${test}.result`;
    if (resultFiles && resultPath) {
      const compared = readFileSync(join(resultFiles.compared, "main", `${test}.result`));
      await host.writeFileToVfs(guestResult, compared, resultFiles.record ? 0o666 : 0o644);
      argv.push(`--result-file=${guestResult}`);
      if (resultFiles.record) argv.push("--record");
    }
    const { exit } = await host.spawnFromVfs("/usr/bin/mysqltest", argv, {
      env: mariaDbTestEnvironment(port),
      cwd: testRoot,
      uid: MARIADB_UID,
      gid: MARIADB_GID,
      ownedJob: { id, timeoutMs: limit },
    });
    const [result] = await Promise.all([readGuestJob(host, id, limit + 15_000, { allowTruncatedOutput: true }), exit]);
    const code = result.status === "completed" ? result.exitCode ?? -1 : -1;
    if (resultFiles?.record && resultPath && code === 0) {
      const recorded = await host.readFileFromVfs(guestResult);
      if (recorded === null) throw new Error(`mysqltest omitted its recorded result for ${test}`);
      writeFileSync(resultPath, recorded);
    }
    const diagnostic = result.status === "timed_out" ? `Timed out after ${limit} ms`
      : `${result.outputTruncated ? "Guest output truncated\n" : ""}${result.stderr.slice(-4_096)}`;
    return { code, stderr: diagnostic, elapsed: Math.round(performance.now() - startedAt) };
  };

  try {
    await host.init();
    const dinit = await host.spawnFromVfs(boot.argv[0], boot.argv, {
      env: Object.entries(boot.env).map(([name, value]) => `${name}=${value}`),
      cwd: boot.cwd,
      uid: boot.uid,
      gid: boot.gid,
    });
    const serviceExit = dinit.exit.then(code => new MariaDbServiceExit(
      `MariaDB service supervisor exited (${code})${stderr ? `: ${stderr}` : ""}`,
    ));
    const whileServing = async <T>(operation: Promise<T>): Promise<T> => {
      const result = await Promise.race([operation, serviceExit]);
      if (result instanceof MariaDbServiceExit) throw result;
      return result;
    };

    const deadline = performance.now() + bootTimeoutMs;
    let setup;
    do {
      setup = await whileServing(mysqltest("__setup", 5_000));
      if (setup.code === 0) break;
      await delay(500);
    } while (performance.now() < deadline);
    if (setup.code !== 0) throw new Error(`MariaDB setup failed (exit ${setup.code}): ${setup.stderr}`);

    for (let index = first; index < tests.length; index++) {
      const name = tests[index];
      let resetFailure: string | undefined;
      try {
        const reset = await whileServing(mysqltest("__reset", 15_000));
        if (reset.code !== 0) resetFailure = `exit ${reset.code}: ${reset.stderr}`;
      } catch (error) {
        if (!(error instanceof MariaDbServiceExit)) throw error;
        resetFailure = error.message;
      }
      if (resetFailure !== undefined) {
        if (index === first) throw new Error(`MariaDB reset failed on a fresh guest: ${resetFailure}`);
        console.error(`MariaDB reset blocked ${name}: ${resetFailure}. Starting a new guest.`);
        return index;
      }

      const resultPath = resultFiles && join(resultFiles.directory, "main", `${name}.result`);
      const startedAt = performance.now();
      try {
        const result = await whileServing(mysqltest(name, timeoutMs, resultPath && existsSync(resultPath) ? resultPath : undefined));
        const status = result.code === 0 ? "pass" : result.code === 62 ? "skip" : "fail";
        reportTest(name, status, result.elapsed, result.stderr);
        // A failed case can abort before restoring server globals, grants,
        // or on-disk objects. A SQL reset can only clean up known state.
        if (status === "fail") return index + 1;
      } catch (error) {
        // Upstream tests can shut the server down. Record the interrupted
        // case before starting a clean guest for the remaining cases.
        if (!(error instanceof MariaDbServiceExit)) throw error;
        reportTest(name, "fail", Math.round(performance.now() - startedAt), error.message);
        return index + 1;
      }
    }
    return tests.length;
  } finally {
    await host.destroy();
  }
}

async function main(): Promise<void> {
  const imagePath = process.env.MARIADB_TEST_IMAGE ?? resolveBinary("programs/wasm32/mariadb-test.kandelo-disk");
  const image = readFileSync(imagePath);
  const available = new Set(mariaDbTestNamesInImage(image));
  const args = process.argv.slice(2);
  if (args[0] === "--list" && args.length === 1) {
    console.log(`${available.size} tests available:\n${[...available].map(name => `  ${name}`).join("\n")}`);
    return;
  }

  let tests = args;
  if (args.length === 0) tests = [...curatedTests];
  else if (args[0] === "--all" && args.length === 1) tests = [...available];
  if (tests.length === 0) throw new Error(`No MariaDB tests in ${imagePath}`);
  for (const name of tests) {
    if (!available.has(name)) throw new Error(`MariaDB test ${name} is missing from ${imagePath}`);
  }
  const timeoutMs = Number(process.env.TEST_TIMEOUT ?? 300_000);
  if (!Number.isSafeInteger(timeoutMs) || timeoutMs <= 0 || timeoutMs > 0x7fff_ffff - 15_000) throw new Error("TEST_TIMEOUT must be positive milliseconds");

  let resultFiles: ResultFiles | undefined;
  if (process.env.SKIP_RESULT !== "1") {
    const record = process.env.RECORD === "1";
    const hasLegacyResults = existsSync(join(legacySuite, "main"));
    if (record && !hasLegacyResults) throw new Error(`Recording results requires a writable test source at ${legacySuite}`);
    const directory = hasLegacyResults ? legacySuite : join(ensureSourceExtract("mariadb", repoRoot), "mysql-test");
    resultFiles = { directory, compared: mkdtempSync(join(tmpdir(), "kandelo-mariadb-results-")), record };
  }
  try {
    if (resultFiles) {
      // Keep stdout for the JSON test reports.
      execFileSync(xtask, ["mariadb-test", "stage-results", resultFiles.directory, resultFiles.compared], {
        cwd: repoRoot, stdio: ["ignore", 2, 2],
      });
    }
    for (let next = 0; next < tests.length;) {
      next = await runGuest(image, tests, next, timeoutMs, resultFiles);
    }
  } finally {
    if (resultFiles) rmSync(resultFiles.compared, { recursive: true, force: true });
  }
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
