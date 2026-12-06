import { fileURLToPath } from "node:url";
import { loadManifestFiles } from "../../../../tools/mkrootfs/src/manifest-files.ts";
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

function loadArchives(...fragments: string[]): ShellLazyArchiveSpec[] {
  const entries = loadManifestFiles(fragments.map(name =>
    fileURLToPath(new URL(`../../manifests/shell/${name}.MANIFEST`, import.meta.url))));
  validateManifestEntries(entries);
  return entries.map(entry => {
    if (entry.kind !== "lazy-archive" || !entry.id || !entry.package || !entry.requiredMembers?.length) {
      throw new Error(`${entry.source} line ${entry.lineNumber}: expected a package-owned lazy archive with id=`);
    }
    return {
      id: entry.id,
      dependency: entry.package,
      resolverPath: lazyArchiveArtifact(entry),
      archiveUrl: entry.url,
      mountPrefix: entry.base === "/" ? "/" : `${entry.base}/`,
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
