/**
 * Check a composed shell's demo document and activity files with the
 * browser's own validators (see checkShellDemoConfig for why this is
 * TypeScript). `xtask vfs-image build-shell` composed both and already
 * audited the image's layout and package selection.
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { KandeloImageFs } from "../images/vfs/lib/kandelo-image-fs";
import {
  checkShellDemoConfig,
  readShellSelectionFile,
  requireOwnedDemoCommands,
} from "../images/vfs/scripts/shell-demo-contract";
import { requireShellSessionFiles } from "../images/vfs/scripts/package-session-files";
import { CANONICAL_SHELL_SELECTION, selectionIncludes } from "../images/vfs/scripts/shell-selection";
import { KANDELO_DEMO_CONFIG_PATH } from "../web-libs/kandelo-session/src/demo-config";

const [image, flag, file, ...extra] = process.argv.slice(2);
if (!image || (flag !== undefined && (flag !== "--selection" || !file)) || extra.length) {
  throw new Error("Usage: check-shell-image.ts IMAGE.kandelo-disk [--selection FILE]");
}
const selection = file ? readShellSelectionFile(file) : CANONICAL_SHELL_SELECTION;
const fs = KandeloImageFs.create();
fs.loadImage(new Uint8Array(readFileSync(image)));
const stat = fs.lstat(KANDELO_DEMO_CONFIG_PATH);
if ((stat.mode & 0o170000) !== 0o100000 || stat.deferred) {
  throw new Error(`${KANDELO_DEMO_CONFIG_PATH} must be a resident regular file`);
}
const demo = fs.readFile(KANDELO_DEMO_CONFIG_PATH);
const included = checkShellDemoConfig(
  demo,
  selection,
  fileURLToPath(new URL("../packages/registry/shell/source-rootfs-shell-demo-profiles.json", import.meta.url)),
);
requireOwnedDemoCommands(fs, demo, new Set(included));
requireShellSessionFiles(fs, owner => selectionIncludes(selection, owner));
console.log(`Shell demo and activity audit passed: ${image}`);
