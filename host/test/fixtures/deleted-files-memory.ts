import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

const program = resolve(import.meta.dirname, "../../../local-binaries/test-fixtures/wasm32/deleted-files-memory.wasm");

export const deletedFilesMemoryPath = "/bin/deleted-files-memory";
export const deletedFilesMemorySuccess = "contents stayed the same";

/** An image whose program deletes many files while others are open and mapped. */
export async function deletedFilesMemoryFixture(): Promise<{ image: Uint8Array; program: Uint8Array }> {
  const bytes = new Uint8Array(readFileSync(program));
  const filesystem = KandeloImageFs.create();
  for (const directory of ["/bin", "/work"]) filesystem.mkdir(directory, 0o755);
  filesystem.writeFile(deletedFilesMemoryPath, bytes, 0o755);
  return { image: await filesystem.saveImage(), program: bytes };
}
