import { fileURLToPath } from "node:url";
import { loadManifestFile } from "../../../../tools/mkrootfs/src/manifest-files.ts";

const path = fileURLToPath(new URL("../../MANIFEST", import.meta.url));

export function readShellManifestFragment(section: string) {
  const image = section.startsWith("layered-") ? "layered-shell" : "shell";
  return loadManifestFile(path, `${image}/${section}`);
}

export function readShellContents() {
  return loadManifestFile(path, "shell");
}

/** Reuse the shell's multicall paths in images that ship eager coreutils. */
export const COREUTILS_ALIASES = readShellManifestFragment("programs").flatMap(entry =>
  entry.kind === "node" && entry.type === "l" && entry.target === "/bin/coreutils" ? [entry.path] : []);
