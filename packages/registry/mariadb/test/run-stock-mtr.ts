/** Run the pinned upstream MariaDB harness inside a private Kandelo guest. */
import { createWriteStream, readFileSync } from "node:fs";
import { join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { createZstdCompress } from "node:zlib";
import { resolveBinary } from "../../../../host/src/binary-resolver";
import { NodeKernelHost } from "../../../../host/src/node-kernel-host";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { MARIADB_STOCK_SUITE, MARIADB_STOCK_VARDIR, mariaDbStockCommand } from "./stock-command";
import { prepareMariaDbStockSources } from "./stock-inputs";

const stockStorageBytes = 1024 * 1024 * 1024;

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
  const command = mariaDbStockCommand(names);
  const { fixtures, charsets } = prepareMariaDbStockSources(scratch);
  const host = new NodeKernelHost({
    rootfsImage: await stockTestImage(imagePath, scratch),
    offlineEgressLink: true,
    extraMounts: [
      { mountPoint: MARIADB_STOCK_SUITE, hostPath: fixtures, readonly: true },
      { mountPoint: "/usr/share/mariadb/charsets", hostPath: charsets, readonly: true },
    ],
    onStdout: (_pid, bytes) => process.stdout.write(bytes),
    onStderr: (_pid, bytes) => process.stderr.write(bytes),
  });

  try {
    await host.init();
    const runner = await host.spawnFromVfs(command.executable, command.argv, command.options);
    const result = await runner.exit;
    if (result !== 0) {
      const log = await host.readFileFromVfs(MARIADB_STOCK_VARDIR + "/log/mysqld.1.err");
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
