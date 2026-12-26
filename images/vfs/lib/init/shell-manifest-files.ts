import { fileURLToPath } from "node:url";
import { combinedManifestEntries, manifestEntries, manifestStages } from "../manifest-entries.ts";

const shellPath = fileURLToPath(new URL("../../manifests/shell/shell.kandelo-manifest", import.meta.url));
const layeredPath = fileURLToPath(new URL("../../manifests/shell/layered-shell.kandelo-manifest", import.meta.url));
const coreutilsAliasesPath = fileURLToPath(new URL("../../manifests/shell/coreutils-aliases.kandelo-manifest", import.meta.url));

function sectionSpec(section: string): string {
  return `${section.startsWith("layered-") ? layeredPath : shellPath}#${section}`;
}

const aliasesSpec = `${coreutilsAliasesPath}#aliases`;

export function readShellManifestFragment(section: string) {
  const path = section.startsWith("layered-") ? layeredPath : shellPath;
  const entries = manifestEntries(path, section);
  return section === "programs" ? [...entries, ...manifestEntries(coreutilsAliasesPath, "aliases")] : entries;
}

/**
 * Check that these shell sections declare no path twice between them, as the
 * shell build combines them. `programs` includes the coreutils aliases.
 */
export function validateShellFragments(sections: readonly string[]): void {
  combinedManifestEntries(sections.flatMap((section) =>
    section === "programs" ? [sectionSpec(section), aliasesSpec] : [sectionSpec(section)]));
}

/**
 * Every declaration in the shell manifest's own sections, plus the coreutils
 * aliases, validated as one set. Stages the manifest includes from other files
 * are theirs, not the shell's.
 */
export function readShellContents() {
  const own = manifestStages(shellPath).filter((stage) => !stage.name.includes("#"));
  return combinedManifestEntries([...own.map((stage) => `${shellPath}#${stage.name}`), aliasesSpec]);
}

/** Reuse the shell's multicall paths in images that ship eager coreutils. */
export const COREUTILS_ALIASES = manifestEntries(coreutilsAliasesPath, "aliases").flatMap(entry =>
  entry.kind === "node" && entry.type === "l" && entry.target === "/bin/coreutils" ? [entry.path] : []);
