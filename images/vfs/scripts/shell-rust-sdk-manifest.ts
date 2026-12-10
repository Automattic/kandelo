import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { zstdDecompressSync } from "node:zlib";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import type { KandeloImageFs } from "../lib/kandelo-image-fs";
import { SHELL_LAZY_BINARY_SPECS, shellLazySpecDependency } from "../lib/init/shell-program-manifests";
import { readShellManifestFragment } from "../lib/init/shell-manifest-files";
import { installManifestNodes } from "./install-manifest-nodes";
import { SHELL_LAZY_ARCHIVE_SPECS, type ShellLazyArchiveResolver } from "./shell-lazy-archives";

/** Match the standalone SDK's real component identity in every shell family. */
export function registerShellRustSdkManifest(
  fs: KandeloImageFs,
  resolveArtifact: ShellLazyArchiveResolver,
  includes: (dependency: string) => boolean = () => true,
): void {
  const schema: { required: string[]; optional: string[] } = JSON.parse(readFileSync(
    new URL("../../../crates/kandelo-rustc/src/sdk-components.json", import.meta.url), "utf8",
  ));
  const allowed = new Set([...schema.required, ...schema.optional]);
  const components = new Map<string, { option: "--component" | "--digest"; value: string }>();
  for (const spec of SHELL_LAZY_BINARY_SPECS) {
    const dependency = shellLazySpecDependency(spec);
    if (allowed.has(spec.id) && includes(dependency)) {
      components.set(spec.id, { option: "--component", value: resolveArtifact(spec.resolverPath, dependency) });
    }
  }
  for (const spec of SHELL_LAZY_ARCHIVE_SPECS) {
    if (allowed.has(spec.id) && includes(spec.dependency)) {
      const path = resolveArtifact(spec.resolverPath, spec.dependency);
      if (spec.manifest?.format === "zstd") {
        const bytes = zstdDecompressSync(readFileSync(path), { maxOutputLength: 1024 * 1024 * 1024 });
        components.set(spec.id, { option: "--digest", value: createHash("sha256").update(bytes).digest("hex") });
      } else {
        components.set(spec.id, { option: "--component", value: path });
      }
    }
  }
  // A developer may select a single component in a partial image. Publish an
  // SDK identity only when its complete minimum toolchain is actually present.
  if (!schema.required.every(name => components.has(name))) return;
  const args = [...components].flatMap(([name, { option, value }]) => [option, name, value]);
  const manifest = execFileSync("python3", [
    fileURLToPath(new URL("./rust-sdk-manifest.py", import.meta.url)), ...args,
  ]);
  installManifestNodes(fs, readShellManifestFragment("rust-sdk"), undefined, artifact => {
    if (artifact !== "rust-sdk-identity") throw new Error(`Unknown shell SDK artifact ${artifact}`);
    return manifest;
  });
}
