/** Audit a Kandelo-provided product, without reading or fetching lazy files. */
import { readFileSync } from "node:fs";
import { KandeloImageFs } from "../images/vfs/lib/kandelo-image-fs";
import { assertKandeloFilesystemLayout } from "../images/vfs/scripts/filesystem-layout";
import { readKandeloDemoConfigFromVfs } from "../web-libs/kandelo-session/src/demo-config-vfs";

const args = process.argv.slice(2);
const requireDemo = args[0] === "--require-demo-config";
const paths = requireDemo ? args.slice(1) : args;
if (paths.length === 0) {
  throw new Error("Usage: check-image-layout.ts [--require-demo-config] IMAGE.kandelo-disk [...]");
}
for (const path of paths) {
  const fs = KandeloImageFs.create();
  fs.loadImage(new Uint8Array(readFileSync(path)));
  assertKandeloFilesystemLayout(fs);
  if (requireDemo && readKandeloDemoConfigFromVfs(fs) === null) {
    throw new Error(`Image is missing /etc/kandelo/demo.json: ${path}`);
  }
  console.log(`FHS layout audit passed: ${path}`);
}
