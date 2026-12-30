/**
 * Audit a Kandelo-provided product's layout and its demo and activity
 * metadata, without reading or fetching lazy files.
 *
 * The layout rule is Rust (`xtask vfs-image check-layout` runs it alone).
 * WHY TypeScript: the demo and activity checks are the browser's own
 * validators (`web-libs/kandelo-session`), so the build and the browser judge
 * the image with one implementation. Removal condition: those contracts move
 * to Rust.
 */
import { readFileSync } from "node:fs";
import { resolveBinary } from "../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../images/vfs/lib/kandelo-image-fs";
import { assertKandeloFilesystemLayout } from "../images/vfs/scripts/filesystem-layout";
import type { FilesystemLayoutScope } from "../images/vfs/lib/vfs-image-filesystem";
import { readKandeloDemoConfigFromVfs } from "../web-libs/kandelo-session/src/demo-config-vfs";
import { MAX_SESSION_MANIFEST_BYTES, parsePackageSessions } from "../web-libs/kandelo-session/src/package-sessions";

const paths: string[] = [];
const sessions: string[] = [];
let requireDemo = false;
let useBuildReader = false;
let scope: FilesystemLayoutScope = "product";
for (let i = 2; i < process.argv.length; i++) {
  const arg = process.argv[i]!;
  if (arg === "--build-reader") {
    useBuildReader = true;
  } else if (arg === "--require-demo-config") {
    requireDemo = true;
  } else if (arg === "--general-purpose") {
    scope = "general-purpose";
  } else if (arg === "--require-session") {
    const owner = process.argv[++i];
    if (!owner || !/^[a-z0-9][a-z0-9._-]*$/.test(owner)) {
      throw new Error("--require-session requires a package name");
    }
    sessions.push(owner);
  } else {
    paths.push(arg);
  }
}
if (!paths.length) {
  throw new Error("Usage: check-image-layout.ts [--build-reader] [--general-purpose] [--require-demo-config] [--require-session PACKAGE] IMAGE.kandelo-disk [...]");
}
// Product recipes audit before the resolver can publish their projection.
const reader = useBuildReader
  ? new URL("../local-binaries/kandelo_image_module32.wasm", import.meta.url)
  : resolveBinary("kandelo_image_module32.wasm");
const moduleBytes = readFileSync(reader);
for (const path of paths) {
  const fs = KandeloImageFs.create(moduleBytes);
  fs.loadImage(new Uint8Array(readFileSync(path)));
  assertKandeloFilesystemLayout(fs, scope);
  if (requireDemo && readKandeloDemoConfigFromVfs(fs) === null) {
    throw new Error(`Image is missing /etc/kandelo/demo.json: ${path}`);
  }
  for (const owner of sessions) {
    const session = "/usr/share/kandelo/sessions/" + owner + ".json";
    const { mode, size, deferred } = fs.lstat(session);
    if ((mode & 0o170000) !== 0o100000 || deferred || size > MAX_SESSION_MANIFEST_BYTES) {
      throw new Error(`Invalid resident activity file ${session} in ${path}`);
    }
    const config = parsePackageSessions(new TextDecoder("utf-8", { fatal: true }).decode(fs.readFile(session)));
    if (config.package !== owner) throw new Error(`Wrong activity owner in ${session}: ${config.package}`);
  }
  console.log(`FHS layout audit passed: ${path}`);
}
