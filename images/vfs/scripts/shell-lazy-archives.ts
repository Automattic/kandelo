import { installManifestNodes } from "./install-manifest-nodes";
import { readShellManifestFragment } from "../lib/init/shell-manifest-files";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import type { ZipEntry } from "../../../host/src/vfs/zip";

import {
  loadLazyArchive,
  registerManifestLazyArchive,
} from "../../../tools/mkrootfs/src/lazy-archive.ts";
import type { ManifestArchive } from "../../../tools/mkrootfs/src/manifest.ts";
import { SHELL_EAGER_ARCHIVES, type ShellLazyArchiveSpec } from "../lib/init/shell-archive-manifests";
export {
  SHELL_CA_BUNDLE,
  SHELL_LAZY_ARCHIVE_SPECS,
  SHELL_LAZY_DATA_ARCHIVE_SPECS,
  shellLazyArchiveAddress,
  type ShellLazyArchiveSpec,
} from "../lib/init/shell-archive-manifests";

const profiles = readShellManifestFragment("profiles");

/** Guest paths of the scripts the shell installs in /etc/profile.d. */
export const SHELL_PROFILE_SCRIPT_PATHS = profiles.flatMap(entry =>
  entry.kind === "node" && entry.type === "f" ? [entry.path] : []);

export function registerShellProfileScripts(
  fs: VfsImageFilesystem,
  includesPackage: (pkg: string) => boolean = () => true,
): void {
  installManifestNodes(fs, profiles, includesPackage);
}

export interface DeclaredShellLazyArchive {
  spec: ShellLazyArchiveSpec;
  sourcePath: string;
  /** The one exact byte sequence used for indexing and integrity metadata. */
  bytes: Uint8Array;
  entries: ZipEntry[];
  symlinkTargets: Map<string, string>;
  zstdFileSize?: number;
  integrity: {
    compressedBytes: number;
    sha256: string;
  };
}

export type ShellLazyArchiveResolver = (
  resolverPath: string,
  dependency: string,
) => string;

function loadShellArchive(spec: ShellLazyArchiveSpec, resolveArtifact: ShellLazyArchiveResolver) {
  const sourcePath = resolveArtifact(spec.resolverPath, spec.dependency);
  const declaration: ManifestArchive = spec.manifest ?? {
    kind: "lazy-archive",
    url: spec.archiveUrl,
    base: spec.mountPrefix.replace(/\/$/, "") || "/",
    format: spec.resolverPath.endsWith(".zst") ? "zstd" : "zip",
    fmodePolicy: "fixed",
    uid: 0,
    gid: 0,
    package: spec.dependency,
    lineNumber: 0,
  };
  const loaded = loadLazyArchive(declaration, sourcePath);
  const zstdFileSize = declaration.format === "zstd" ? loaded.zipEntries[0].uncompressedSize : undefined;
  const archive: DeclaredShellLazyArchive = {
    spec, sourcePath, bytes: loaded.bytes,
    entries: zstdFileSize === undefined ? loaded.zipEntries : [],
    symlinkTargets: loaded.symlinkTargets,
    zstdFileSize,
    integrity: { sha256: loaded.integrity.sha256, compressedBytes: loaded.integrity.bytes },
  };
  return { loaded, archive };
}

export function loadDeclaredShellLazyArchive(
  spec: ShellLazyArchiveSpec,
  resolveArtifact: ShellLazyArchiveResolver,
): DeclaredShellLazyArchive {
  return loadShellArchive(spec, resolveArtifact).archive;
}

export function registerDeclaredShellLazyArchive(
  fs: VfsImageFilesystem,
  spec: ShellLazyArchiveSpec,
  resolveArtifact: ShellLazyArchiveResolver,
): DeclaredShellLazyArchive {
  const { loaded, archive } = loadShellArchive(spec, resolveArtifact);
  registerManifestLazyArchive(fs, loaded);
  return archive;
}

// ── Shared runtime terminfo database ───────────────────────────────
//
// Unlike the archives above, the terminfo database is not fetched lazily on
// first use: every ncurses/termcap-linked guest program (less, vim, ...)
// resolves $TERM against /usr/share/terminfo on every run (ncurses is built
// --with-default-terminfo-dir=/usr/share/terminfo), so it must be present
// from boot. It is also small, so the shell manifest's eager-archives section
// unpacks it at build time rather than mounting it lazily. Tests use this
// record to resolve the same archive.

const terminfo = SHELL_EAGER_ARCHIVES.find(entry => entry.id === "terminfo")!;
export const NCURSES_TERMINFO_RUNTIME_FILE = {
  dependency: terminfo.package,
  resolverPath: terminfo.url,
};
