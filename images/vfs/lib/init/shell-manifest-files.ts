import { fileURLToPath } from "node:url";
import { loadManifestFile } from "../../../../tools/mkrootfs/src/manifest-files.ts";

const shellPath = fileURLToPath(new URL("../../manifests/shell/shell.kandelo-manifest", import.meta.url));
const layeredPath = fileURLToPath(new URL("../../manifests/shell/layered-shell.kandelo-manifest", import.meta.url));
const coreutilsAliasesPath = fileURLToPath(new URL("../../manifests/shell/coreutils-aliases.kandelo-manifest", import.meta.url));

export function readShellManifestFragment(section: string) {
  const path = section.startsWith("layered-") ? layeredPath : shellPath;
  const entries = loadManifestFile(path, section);
  return section === "programs" ? [...entries, ...loadManifestFile(coreutilsAliasesPath, "aliases")] : entries;
}

export function readShellContents() {
  return [...loadManifestFile(shellPath), ...loadManifestFile(coreutilsAliasesPath, "aliases")];
}

/** Reuse the shell's multicall paths in images that ship eager coreutils. */
export const COREUTILS_ALIASES = loadManifestFile(coreutilsAliasesPath, "aliases").flatMap(entry =>
  entry.kind === "node" && entry.type === "l" && entry.target === "/bin/coreutils" ? [entry.path] : []);
