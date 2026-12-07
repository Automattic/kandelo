import { fileURLToPath } from "node:url";
import { loadManifestFile } from "../../../../tools/mkrootfs/src/manifest-files.ts";

const shellPath = fileURLToPath(new URL("../../manifests/shell/shell.kandelo-manifest", import.meta.url));
const layeredPath = fileURLToPath(new URL("../../manifests/shell/layered-shell.kandelo-manifest", import.meta.url));

export function readShellManifestFragment(section: string) {
  const path = section.startsWith("layered-") ? layeredPath : shellPath;
  return loadManifestFile(path, section);
}

export function readShellContents() {
  return loadManifestFile(shellPath);
}

/** Reuse the shell's multicall paths in images that ship eager coreutils. */
export const COREUTILS_ALIASES = readShellManifestFragment("programs").flatMap(entry =>
  entry.kind === "node" && entry.type === "l" && entry.target === "/bin/coreutils" ? [entry.path] : []);
