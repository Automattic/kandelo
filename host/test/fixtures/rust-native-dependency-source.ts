import { extractZipEntryBounded, parseZipCentralDirectory } from "../../../images/vfs/lib/zip";

/** Seed only the resolver-prepared source fixture, never host Cargo caches. */
export function rustNativeDependencyFiles(archive: Uint8Array): Record<string, Uint8Array> {
  return rustSourceFixtureFiles(archive, "native",
    ["Cargo.lock", "build.rs", "vendor/cc-1.2.61/Cargo.toml", ".cargo/config.toml"], 512);
}

/**
 * Read a resolver-prepared Rust source fixture ZIP into `ecosystem/` files.
 * Bytes, not text: vendored crates may carry prebuilt objects (psm ships
 * src/arch/wasm32.o).
 */
export function rustSourceFixtureFiles(
  archive: Uint8Array, name: string, required: string[], maxEntries: number,
): Record<string, Uint8Array> {
  if (archive.byteLength > 8 * 1024 ** 2) throw new Error(`${name} source fixture exceeds ZIP budget`);
  const entries = parseZipCentralDirectory(archive);
  if (entries.length > maxEntries) throw new Error(`${name} source fixture exceeds entry budget`);
  const files: Record<string, Uint8Array> = {};
  let total = 0;
  for (const entry of entries) {
    if (entry.isDirectory) continue;
    const path = entry.fileName;
    if (entry.isSymlink || path.includes("\\") || path.includes("\0") ||
        path.split("/").some(part => !part || part === "." || part === "..")) {
      throw new Error(`invalid ${name} source fixture path: ${path}`);
    }
    total += entry.uncompressedSize;
    if (total > 16 * 1024 ** 2) throw new Error(`${name} source fixture exceeds content budget`);
    const key = `ecosystem/${path}`;
    if (Object.hasOwn(files, key)) throw new Error(`duplicate ${name} source fixture path: ${path}`);
    files[key] = extractZipEntryBounded(archive, entry, entry.uncompressedSize);
  }
  for (const path of required) {
    if (!Object.hasOwn(files, `ecosystem/${path}`)) throw new Error(`missing ${name} source fixture: ${path}`);
  }
  return files;
}
