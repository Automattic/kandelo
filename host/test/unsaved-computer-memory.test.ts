import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it } from "vitest";
import { resolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer } from "../src/owner/node/computer";
import { deletedFilesMemoryFixture, deletedFilesMemoryPath, deletedFilesMemorySuccess } from "./fixtures/deleted-files-memory";

it("keeps open and mapped files while the memory of deleted ones is gathered", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-deleted-files-"));
  let output = "";
  const add = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
  const { image, program } = await deletedFilesMemoryFixture();
  writeFileSync(join(directory, "image"), image);
  const host = new NodeComputer({ onStdout: add, onStderr: add });
  try {
    await host.start({
      from: { file: join(directory, "image") },
      kernel: Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer,
    });
    const code = await (await host.spawn(Uint8Array.from(program).buffer, [deletedFilesMemoryPath])).exit;
    expect(output).toContain(deletedFilesMemorySuccess);
    expect(code).toBe(0);
  } finally {
    await host.destroy();
    rmSync(directory, { recursive: true, force: true });
  }
}, 120_000);
