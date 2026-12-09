/**
 * Optional shell packages: bundles the canonical shell never carries but a
 * partial shell may, when a developer names one (`./run.sh partial shell
 * zig-browser-bundle`). They are large compilers that most visitors never
 * use, so they stay out of `packages/registry/shell/package.toml` and the
 * shell dependency contract, and the canonical image is unchanged by them.
 *
 * packages/registry/shell/optional-packages.json is the one declaration that
 * both `xtask partial-image` and this composer read. Each entry is a lazy
 * archive installed exactly as a `SHELL_LAZY_ARCHIVE_SPECS` entry would be,
 * plus the shell packages it needs at run time (`requires`), which the
 * partial selection must also name.
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { shellLazyArchiveAddress, type ShellLazyArchiveSpec } from "./shell-lazy-archives";

export interface OptionalShellPackage extends ShellLazyArchiveSpec {
  /** Shell packages the archive needs at run time. */
  requires: readonly string[];
}

const OPTIONAL_SHELL_PACKAGES = fileURLToPath(
  new URL("../../../packages/registry/shell/optional-packages.json", import.meta.url),
);

const NAME = /^[a-z0-9][a-z0-9._-]*$/;

export function readOptionalShellPackages(path = OPTIONAL_SHELL_PACKAGES): OptionalShellPackage[] {
  const value: unknown = JSON.parse(readFileSync(path, "utf8"));
  const packages = (value as { schema?: unknown; packages?: unknown } | null)?.packages;
  if ((value as { schema?: unknown } | null)?.schema !== 1 || !Array.isArray(packages)) {
    throw new Error(`invalid optional shell package list: ${path}`);
  }
  const seen = new Set<string>();
  return packages.map((entry: Record<string, unknown>) => {
    const keys = Object.keys(entry).sort().join(",");
    const { name, role, id, resolverPath, mountPrefix, requiredMember, requires } = entry;
    if (
      keys !== "id,mountPrefix,name,requiredMember,requires,resolverPath,role" ||
      typeof name !== "string" || !NAME.test(name) || seen.has(name) ||
      role !== "lazy-archive" ||
      typeof id !== "string" || !NAME.test(id) ||
      typeof resolverPath !== "string" || !/^programs\/wasm32\/[^/]+\.zip$/.test(resolverPath) ||
      typeof mountPrefix !== "string" || !/^\/([^/]+\/)*$/.test(mountPrefix) ||
      typeof requiredMember !== "string" || requiredMember.length === 0 || requiredMember.startsWith("/") ||
      !Array.isArray(requires) || requires.some((dep) => typeof dep !== "string" || !NAME.test(dep))
    ) {
      throw new Error(`invalid optional shell package entry ${JSON.stringify(entry)}: ${path}`);
    }
    seen.add(name);
    return {
      id,
      dependency: name,
      resolverPath,
      archiveUrl: shellLazyArchiveAddress(resolverPath),
      mountPrefix: mountPrefix as ShellLazyArchiveSpec["mountPrefix"],
      requiredMember,
      requires: requires as string[],
    };
  });
}

/** The optional archives, in the same shape as `SHELL_LAZY_ARCHIVE_SPECS`. */
export const SHELL_OPTIONAL_LAZY_ARCHIVE_SPECS: readonly OptionalShellPackage[] =
  readOptionalShellPackages();
