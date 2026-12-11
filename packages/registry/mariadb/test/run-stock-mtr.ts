/** Run the pinned upstream MariaDB harness inside a private Kandelo guest. */
import { execFileSync } from "node:child_process";
import { createWriteStream, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { fileURLToPath } from "node:url";
import { createZstdCompress } from "node:zlib";
import { resolveBinary } from "../../../../host/src/binary-resolver";
import { NodeKernelHost } from "../../../../host/src/node-kernel-host";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { stageMariaDbStockSources } from "../../../../images/vfs/scripts/mariadb-test-source-copy";
import { ensureSourceExtract } from "../../../../images/vfs/scripts/source-extract-helper";

const repoRoot = fileURLToPath(new URL("../../../..", import.meta.url));
const stockStorageBytes = 1024 * 1024 * 1024;
const suitePath = "/usr/share/mysql-test";
const varDir = "/tmp/mtr-guest";
const stockFixturePatches = [
  "0001-main-mysqldump-separate-output-streams.patch",
  "0002-main-mysql-upgrade-compare-bootstrap-accounts.patch",
  "0003-main-stat-tables-check-bootstrap-estimate.patch",
].map(name => fileURLToPath(new URL("./patches/" + name, import.meta.url)));

async function stockTestImage(path: string, scratch: string): Promise<Uint8Array> {
  const original = readFileSync(path);
  const image = KandeloImageFs.create(readFileSync(resolveBinary("kandelo_image_module32.wasm")));
  image.loadImage(original);
  // MTR keeps logs and temporary tables over the whole suite. Its writable
  // test volume needs more room than the normal direct-runner image.
  if (image.loadedImageCapacityBytes() >= stockStorageBytes) return original;
  image.setImageCapacity(stockStorageBytes);
  const output = join(scratch, "stock-mariadb.kandelo-disk");
  await pipeline(Readable.from(image.exportImageChunks(), { objectMode: false }),
    createZstdCompress(), createWriteStream(output));
  return readFileSync(output);
}

async function main(): Promise<number> {
  const [scratch, ...names] = process.argv.slice(2);
  const imagePath = process.env.MARIADB_TEST_IMAGE;
  if (!scratch || !imagePath) throw new Error("Expected a private directory and MARIADB_TEST_IMAGE");
  for (const name of names) {
    if (!/^(?:main\.)?[A-Za-z0-9_][A-Za-z0-9_-]*$/.test(name)) {
      throw new Error("Invalid main-suite MariaDB case name: " + name);
    }
  }
  const source = ensureSourceExtract("mariadb", repoRoot);
  const fixtures = join(scratch, "mysql-test");
  stageMariaDbStockSources(join(source, "mysql-test"), fixtures);
  // Apply the host-independent assertions to this run's copy of the stock suite.
  execFileSync("git", ["apply", "--whitespace=nowarn", ...stockFixturePatches], {
    cwd: fixtures,
    env: { ...process.env, GIT_CEILING_DIRECTORIES: dirname(fixtures) },
  });
  const host = new NodeKernelHost({
    rootfsImage: await stockTestImage(imagePath, scratch),
    offlineEgressLink: true,
    extraMounts: [
      { mountPoint: suitePath, hostPath: fixtures, readonly: true },
      { mountPoint: "/usr/share/mariadb/charsets", hostPath: join(source, "sql/share/charsets"), readonly: true },
    ],
    onStdout: (_pid, bytes) => process.stdout.write(bytes),
    onStderr: (_pid, bytes) => process.stderr.write(bytes),
  });

  try {
    await host.init();
    const runner = await host.spawnFromVfs("/usr/bin/perl", [
      "perl", suitePath + "/mysql-test-run.pl", "--parallel=1", "--suite=main",
      "--vardir=" + varDir, "--client-bindir=/usr/bin", "--mysqld=--lc-messages-dir=/usr/share/mariadb",
      "--force", "--max-test-fail=0", ...names,
    ], {
      cwd: suitePath,
      uid: 1000,
      gid: 1000,
      env: ["PATH=/usr/bin:/bin:/usr/sbin", "HOME=/tmp", "TMPDIR=/tmp", "MTR_BINDIR=/usr"],
    });
    const result = await runner.exit;
    if (result !== 0) {
      const log = await host.readFileFromVfs(varDir + "/log/mysqld.1.err");
      if (log) console.error(new TextDecoder().decode(log).trimEnd().split("\n").slice(-80).join("\n"));
    }
    return result;
  } finally {
    await host.destroy();
  }
}

main().then(code => { process.exitCode = code; }, error => {
  console.error(error);
  process.exitCode = 1;
});
