import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { parseManifest, type ManifestEntry } from "./manifest.ts";

/** Read a base manifest and its fragments in caller-supplied order. */
export function loadManifestFiles(paths: readonly string[]): ManifestEntry[] {
  return paths.flatMap(path => {
    const source = resolve(path);
    return parseManifest(readFileSync(source, "utf8"), source).map(entry => ({
      ...entry, source,
    }));
  });
}
