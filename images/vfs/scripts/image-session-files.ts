/** A VFS-image package embeds its own activity declaration in its image. */
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { parsePackageSessions } from "../../../web-libs/kandelo-session/src/package-sessions";
import type { KandeloImageFs } from "../lib/kandelo-image-fs";
import { installManifestNodes } from "./install-manifest-nodes";
import { readProductManifest } from "./product-manifest";

const repoRoot = fileURLToPath(new URL("../../..", import.meta.url));

export function installImageSessions(fs: KandeloImageFs, name: string): void {
  const entries = readProductManifest(`${name.replace(/-vfs$/, "")}#sessions`);
  for (const entry of entries) {
    if (entry.kind === "node" && entry.type === "d") continue;
    if (entry.kind !== "node" || entry.type !== "f" || !entry.src || entry.package !== name) {
      throw new Error(`Unexpected activity declaration for ${name}`);
    }
    const source = readFileSync(join(repoRoot, entry.src), "utf8");
    if (parsePackageSessions(source).package !== name) throw new Error(`Wrong activity owner: ${name}`);
  }
  installManifestNodes(fs, entries);
}
