import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { parseManifest, parseManifestSection, type ManifestEntry } from "./manifest.ts";

export function loadManifestFile(path: string, section?: string): ManifestEntry[] {
  const source = resolve(path);
  const contents = readFileSync(source, "utf8");
  const entries = section === undefined
    ? parseManifest(contents, source)
    : parseManifestSection(contents, section, source);
  return entries.map(entry => ({ ...entry, source }));
}

/** Read a base manifest and its fragments in caller-supplied order. */
export function loadManifestFiles(paths: readonly string[]): ManifestEntry[] {
  return paths.flatMap(path => loadManifestFile(path));
}
