import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * The worktree's partial shell image, when it can stand in for the
 * browser-main-shell product in a test that compiles inside the guest.
 *
 * WHY: those tests need only the shell base, the SDK and a few utilities.
 * The full product needs the whole shell package graph built first;
 * `./run.sh partial shell kandelo-sdk-browser-bundle ...` composes the same
 * product with only the SDK added (docs/package-management.md, "Partial
 * images"). A partial image is a development build, so a report that rests
 * on it names it.
 */
export function partialGuestCompilerShell(
  repoRoot: string,
  packages: readonly string[] = [],
): Uint8Array | null {
  const dir = join(repoRoot, "local-binaries/partial");
  const manifestPath = join(dir, "partial.json");
  if (!existsSync(manifestPath)) return null;
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8")) as {
    productId?: string;
    file: string;
    selection: string[];
  };
  if (manifest.productId !== "browser-main-shell") return null;
  if (!["kandelo-sdk-browser-bundle", ...packages].every((name) => manifest.selection.includes(name))) {
    return null;
  }
  return new Uint8Array(readFileSync(join(dir, manifest.file)));
}
