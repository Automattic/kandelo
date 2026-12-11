/** Image composition selects capabilities; packages own their procedures. */
import { readFileSync } from "node:fs";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { MAX_SESSION_MANIFEST_BYTES, parsePackageSessions } from "../../../web-libs/kandelo-session/src/package-sessions";
import { readShellManifestFragment } from "../lib/init/shell-manifest-files";
import { ensureDirRecursive, writeVfsBinary } from "./vfs-image-helpers";
import type { KandeloImageFs } from "../lib/kandelo-image-fs";
import type { ShellLazyArchiveResolver } from "./shell-lazy-archives";

const clients = readShellManifestFragment("session-clients").map(entry => {
  if (entry.kind !== "node" || entry.type !== "f" || !entry.src || !entry.id) {
    throw new Error(`${entry.source} line ${entry.lineNumber}: expected a client session file with src= and id=`);
  }
  return { path: entry.path, mode: entry.mode, src: entry.src, owner: entry.id };
});

const sessions = readShellManifestFragment("sessions").map(entry => {
  if (entry.kind !== "node" || entry.type !== "f" || !entry.artifact || !entry.package) {
    throw new Error(`${entry.source} line ${entry.lineNumber}: expected a package-owned session artifact`);
  }
  return { path: entry.path, mode: entry.mode, artifact: entry.artifact, owner: entry.package };
});

export const SHELL_SESSION_PACKAGES = sessions.map(entry => entry.owner);

export function installPackageSessionFiles(
  fs: KandeloImageFs,
  resolveArtifact: ShellLazyArchiveResolver,
  includesPackage: (pkg: string) => boolean = () => true,
): void {
  for (const entry of clients) {
    installSessionFile(fs, entry, fileURLToPath(new URL(`../../../${entry.src}`, import.meta.url)));
  }
  for (const entry of sessions) {
    if (!includesPackage(entry.owner)) continue;
    installSessionFile(fs, entry, resolveArtifact(entry.artifact, entry.owner));
  }
}

function installSessionFile(
  fs: KandeloImageFs,
  entry: { path: string; mode: number; owner: string },
  source: string,
): void {
  const bytes = readFileSync(source);
  validateSessionFile(bytes, entry, source);
  ensureDirRecursive(fs, dirname(entry.path));
  writeVfsBinary(fs, entry.path, bytes, entry.mode);
}

function validateSessionFile(
  bytes: Uint8Array,
  entry: { path: string; owner: string },
  source: string,
): void {
  const manifest = parsePackageSessions(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
  if (manifest.package !== entry.owner) {
    throw new Error(`${source} has the wrong activity owner for ${entry.path}`);
  }
}

/** Check the shell's mounted activity files with the same parser as the installer. */
export function requireShellSessionFiles(
  fs: KandeloImageFs,
  includesPackage: (pkg: string) => boolean,
): void {
  for (const entry of [...clients, ...sessions.filter(({ owner }) => includesPackage(owner))]) {
    const { mode, size, deferred } = fs.lstat(entry.path);
    if (mode !== (0o100000 | entry.mode) || deferred || size > MAX_SESSION_MANIFEST_BYTES) {
      throw new Error(`${entry.path} must be a resident regular activity file with mode ${entry.mode.toString(8)}`);
    }
    validateSessionFile(fs.readFile(entry.path), entry, entry.path);
  }
}
