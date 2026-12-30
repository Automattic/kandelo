import { readFileSync } from "node:fs";
import { resolveBinary } from "../../../../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { MARIADB_TEST_ROOT } from "./environment";

export function mariaDbTestNamesInImage(image: Uint8Array): string[] {
  const fs = KandeloImageFs.create(readFileSync(resolveBinary("kandelo_image_module32.wasm")));
  fs.loadImage(image);
  const directory = fs.opendir(MARIADB_TEST_ROOT + "/main");
  const names: string[] = [];
  try {
    for (let entry = fs.readdir(directory); entry; entry = fs.readdir(directory)) {
      if (/^[A-Za-z0-9_-]+\.test$/.test(entry.name) && !entry.name.startsWith("__")) {
        names.push(entry.name.slice(0, -".test".length));
      }
    }
  } finally {
    fs.closedir(directory);
  }
  return names.sort();
}
