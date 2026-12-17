import { readShellManifestFragment } from "./shell-manifest-files.ts";
import type { ManifestArchive, ResolvedManifestArchive } from "../manifest-entries.ts";

export interface ShellLazyArchiveSpec {
  id: string;
  dependency: string;
  resolverPath: string;
  archiveUrl: string;
  mountPrefix: `/${string}`;
  manifest?: ManifestArchive;
}

export function shellLazyArchiveAddress(resolverPath: string): string {
  return `kandelo-lazy:${resolverPath}`;
}

function loadArchives(fragment: "archives" | "dev-archives" | "data"): ShellLazyArchiveSpec[] {
  // Rust validated the section as it read it.
  return readShellManifestFragment(fragment).map(entry => {
    if (entry.kind !== "lazy-archive" || !entry.id || !entry.package || !(entry as ResolvedManifestArchive).artifact) {
      throw new Error(`${entry.source} line ${entry.lineNumber}: expected a package-owned lazy archive with id=`);
    }
    const base = entry.base as `/${string}`; // The parser validates the absolute prefix.
    return {
      id: entry.id,
      dependency: entry.package,
      resolverPath: (entry as ResolvedManifestArchive).artifact!,
      archiveUrl: entry.url,
      mountPrefix: base === "/" ? "/" : `${base}/`,
      manifest: entry,
    };
  });
}

export const DEV_TOOL_ARCHIVE_SPECS = loadArchives("dev-archives");
export const SHELL_LAZY_ARCHIVE_SPECS = [...loadArchives("archives"), ...DEV_TOOL_ARCHIVE_SPECS];
export const SHELL_LAZY_DATA_ARCHIVE_SPECS = loadArchives("data");

const caArchive = SHELL_LAZY_DATA_ARCHIVE_SPECS.find(spec => spec.dependency === "ca-certificates")!;
export const SHELL_CA_BUNDLE = {
  uri: caArchive.archiveUrl,
  guestPaths: caArchive.manifest!.replaces!,
};

export const SHELL_EAGER_ARCHIVES = [
  ...readShellManifestFragment("eager-archives"),
  ...readShellManifestFragment("late-eager-archives"),
].map(entry => {
  if (entry.kind !== "archive" || !entry.package || !entry.id) {
    throw new Error(`${entry.source} line ${entry.lineNumber}: expected a named package-owned eager archive`);
  }
  return { ...entry, package: entry.package, id: entry.id };
});
