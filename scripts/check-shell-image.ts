/** Compare a composed shell's image-owned contracts with the tracked profiles and selection. */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { KandeloImageFs } from "../images/vfs/lib/kandelo-image-fs";
import {
  composeSourceRootfsDemoConfig,
  readShellSelectionFile,
  requireOwnedDemoCommands,
  selectDemoConfig,
} from "../images/vfs/scripts/build-source-rootfs-shell-image";
import { assertKandeloFilesystemLayout } from "../images/vfs/scripts/filesystem-layout";
import { requireShellSessionFiles } from "../images/vfs/scripts/package-session-files";
import { CANONICAL_SHELL_SELECTION, selectionIncludes } from "../images/vfs/scripts/shell-selection";
import { KANDELO_DEMO_CONFIG_PATH } from "../web-libs/kandelo-session/src/demo-config";

const [image, flag, file, ...extra] = process.argv.slice(2);
if (!image || (flag !== undefined && (flag !== "--selection" || !file)) || extra.length) {
  throw new Error("Usage: check-shell-image.ts IMAGE.kandelo-disk [--selection FILE]");
}
const selection = file ? readShellSelectionFile(file) : CANONICAL_SHELL_SELECTION;
const composed = composeSourceRootfsDemoConfig(
  fileURLToPath(new URL("../packages/registry/shell/source-rootfs-shell-demo.json", import.meta.url)),
  fileURLToPath(new URL("../packages/registry/shell/source-rootfs-shell-demo-profiles.json", import.meta.url)),
);
const expected = selectDemoConfig(composed, selection);
const fs = KandeloImageFs.create();
fs.loadImage(new Uint8Array(readFileSync(image)));
assertKandeloFilesystemLayout(fs);
const stat = fs.lstat(KANDELO_DEMO_CONFIG_PATH);
if ((stat.mode & 0o170000) !== 0o100000 || stat.deferred || stat.size !== expected.bytes.length) {
  throw new Error(`${KANDELO_DEMO_CONFIG_PATH} must be a resident copy of the selected profiles`);
}
const actual = fs.readFile(KANDELO_DEMO_CONFIG_PATH);
if (!Buffer.from(actual).equals(expected.bytes)) {
  throw new Error(`${KANDELO_DEMO_CONFIG_PATH} differs from the selected profiles`);
}
requireOwnedDemoCommands(fs, actual, new Set(expected.included));
requireShellSessionFiles(fs, owner => selectionIncludes(selection, owner));
console.log(`Shell layout, demo and activity audit passed: ${image}`);
