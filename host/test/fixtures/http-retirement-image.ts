import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { writeImageFile } from "./write-image";

export function httpRetirementImage(directory: string): string {
  const filesystem = KandeloImageFs.create();
  filesystem.setImageCapacity(16 * 1024 * 1024);
  filesystem.mkdir("/bin", 0o755);
  filesystem.writeFile("/bin/http-retirement", readFileSync(resolve(import.meta.dirname,
    "../../../local-binaries/test-fixtures/wasm32/http-retirement-server.wasm")), 0o755);
  const path = resolve(directory, "base.img");
  writeImageFile(filesystem, path);
  return path;
}
