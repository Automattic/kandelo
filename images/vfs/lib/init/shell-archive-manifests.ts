import { readShellManifestFragment } from "./shell-manifest-files.ts";
import type { ManifestArchive } from "../../../../tools/mkrootfs/src/manifest.ts";
import { lazyArchiveArtifact } from "../../../../tools/mkrootfs/src/lazy-archive.ts";
import { validateManifestEntries } from "../../../../tools/mkrootfs/src/validate.ts";

export interface ShellLazyArchiveSpec {
  id: string;
  dependency: string;
  resolverPath: string;
  archiveUrl: string;
  mountPrefix: `/${string}`;
  requiredMember: string;
  manifest?: ManifestArchive;
}

export function shellLazyArchiveAddress(resolverPath: string): string {
  return `kandelo-lazy:${resolverPath}`;
}

function loadArchives(fragment: "archives" | "dev-archives" | "data"): ShellLazyArchiveSpec[] {
  const entries = readShellManifestFragment(fragment);
  validateManifestEntries(entries);
  return entries.map(entry => {
    if (entry.kind !== "lazy-archive" || !entry.id || !entry.package || !entry.requiredMembers?.length) {
      throw new Error(`${entry.source} line ${entry.lineNumber}: expected a package-owned lazy archive with id=`);
    }
    const base = entry.base as `/${string}`; // The parser validates the absolute prefix.
    return {
      id: entry.id,
      dependency: entry.package,
      resolverPath: lazyArchiveArtifact(entry),
      archiveUrl: entry.url,
      mountPrefix: base === "/" ? "/" : `${base}/`,
      requiredMember: entry.requiredMembers[0],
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
validateManifestEntries(SHELL_EAGER_ARCHIVES);
