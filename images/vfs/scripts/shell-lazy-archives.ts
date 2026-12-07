import { installManifestNodes } from "./install-manifest-nodes";
import { readShellManifestFragment } from "../lib/init/shell-manifest-files";
import { readFileSync } from "node:fs";
import { dirname } from "node:path";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import {
  ensureDirRecursive,
  writeVfsBinary,
} from "../../../host/src/vfs/image-helpers";
import {
  extractZipEntry,
  parseZipCentralDirectory,
  type ZipEntry,
} from "../../../host/src/vfs/zip";

import {
  loadLazyArchive,
  registerManifestLazyArchive,
} from "../../../tools/mkrootfs/src/lazy-archive.ts";
import type { ManifestArchive } from "../../../tools/mkrootfs/src/manifest.ts";
import type { KandeloImageFs } from "../lib/kandelo-image-fs";
import { SHELL_EAGER_ARCHIVES, type ShellLazyArchiveSpec } from "../lib/init/shell-archive-manifests";
import { validateAndPlanArchives, validateManifestEntries } from "../../../tools/mkrootfs/src/validate.ts";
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
    requiredMembers: [spec.requiredMember],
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

// ── NetHack's shared game state ────────────────────────────────────
//
// NetHack keeps saves, scores, bones and its lock file in one directory shared
// by every player (its compiled-in VAR_PLAYGROUND). Distributions make that
// work for any user without letting users touch each other's games: the
// directory and its files belong to group `games`, players cannot write them,
// and the game binary is set-group-ID `games`. This is the layout Debian's
// nethack-common/nethack-console tmpfiles.d entries and Fedora's spec install,
// and it is upstream's own `make install`, which creates `save/` — the step
// whose absence made every save fail with "Cannot open save file.".
//
// Applied after the archive is registered because `/usr/bin/nethack` is one of
// its members. Its set-group-ID bit is honoured because the archive declares a
// digest the kernel checks before serving any member.

/** Must match NETHACK_VAR_PLAYGROUND in packages/registry/nethack/build-nethack.sh. */
export const NETHACK_PLAYGROUND = "/var/games/nethack";

/** Install NetHack's playground and binary ownership into the shell image. */
export function installNethackGames(fs: KandeloImageFs): void {
  const entries = readShellManifestFragment("nethack-state");
  validateManifestEntries(entries);
  const groups = new Map<string, number>();
  const state = entries.map(entry => {
    if (entry.kind !== "node") throw new Error("NetHack state requires a node");
    if (entry.group === undefined) return entry;
    let gid = groups.get(entry.group);
    if (gid === undefined) {
      gid = groupId(fs, entry.group);
      groups.set(entry.group, gid);
    }
    return { ...entry, gid, group: undefined };
  });
  const members = state.filter(entry => entry.archiveMember !== undefined);
  for (const { path, archiveMember } of members) {
    const stat = fs.lstat(path);
    const info = fs.stat(path);
    const archive = fs.lazyEntries().archives.find(entry => entry.archiveId === info.archiveId);
    if ((stat.mode & 0o170000) !== 0o100000 || !info.deferred ||
        !archive || archive.uri !== archiveMember || !archive.digest.some(byte => byte !== 0)) {
      throw new Error(`${path} must be a deferred regular member of ${archiveMember}`);
    }
  }
  installManifestNodes(fs, state.filter(entry => entry.archiveMember === undefined));
  for (const { path, uid, gid, mode } of members) {
    // A chown may clear set-ID bits.
    fs.chown(path, uid, gid);
    fs.chmod(path, mode);
  }
}

function groupId(fs: VfsImageFilesystem, name: string): number {
  let content: string;
  try {
    content = readVfsText(fs, "/etc/group");
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    throw new Error(`cannot read /etc/group for group ${name}: ${message}`);
  }
  for (const line of content.split("\n")) {
    const [group, , gid] = line.split(":");
    if (group === name && /^[0-9]+$/.test(gid ?? "") && Number(gid) <= 0xffffffff) return Number(gid);
  }
  throw new Error(`/etc/group has no ${name} group`);
}

function readVfsText(fs: VfsImageFilesystem, path: string): string {
  const stat = fs.lstat(path);
  if ((stat.mode & 0o170000) !== 0o100000 || fs.isPathDeferred(path) || stat.size > 64 * 1024) {
    throw new Error("named groups require a resident regular /etc/group of at most 64 KiB");
  }
  const size = stat.size;
  const fd = fs.open(path, 0, 0);
  try {
    const bytes = new Uint8Array(size);
    let offset = 0;
    while (offset < bytes.length) {
      const count = fs.read(fd, bytes.subarray(offset), null, bytes.length - offset);
      if (count <= 0) break;
      offset += count;
    }
    if (offset !== size) throw new Error(`short read of ${path}`);
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } finally {
    fs.close(fd);
  }
}

// ── Shared runtime terminfo database ───────────────────────────────
//
// Unlike the archives above, the terminfo database is not fetched lazily on
// first use: every ncurses/termcap-linked guest program (less, vim, ...)
// resolves $TERM against /usr/share/terminfo on every run (ncurses is built
// --with-default-terminfo-dir=/usr/share/terminfo), so it must be present
// from boot. It is also small, so materializing it eagerly at build time —
// rather than through the lazy-archive/deferred-tree machinery above — is
// the simplest honest fit.

const terminfo = SHELL_EAGER_ARCHIVES.find(entry => entry.id === "terminfo")!;
export const NCURSES_TERMINFO_RUNTIME_FILE = {
  dependency: terminfo.package,
  resolverPath: terminfo.url,
  requiredEntry: terminfo.requiredMembers![0],
};

export function populateTerminfoDatabase(
  fs: VfsImageFilesystem,
  resolveArtifact: ShellLazyArchiveResolver,
): void {
  installEagerDataArchive(fs, terminfo, resolveArtifact(terminfo.url, terminfo.package));
}

/** Install runtime data in ZIP order, creating directories as their files arrive. */
export function installEagerDataArchive(
  fs: VfsImageFilesystem,
  archive: ManifestArchive,
  sourcePath: string,
): void {
  const bytes = readFileSync(sourcePath);
  const zipEntries = parseZipCentralDirectory(bytes);
  const plan = validateAndPlanArchives([], [{ archive, zipEntries }]);
  const members = plan.membersByArchive.get(archive)!;
  for (const member of members) {
    if (member.kind === "symlink") {
      throw new Error(`${archive.package} data archive ${sourcePath} has an unexpected symlink ${member.archivePath}`);
    }
  }
  ensureDirRecursive(fs, archive.base);
  for (const member of members) {
    if (member.kind !== "file") continue;
    ensureDirRecursive(fs, dirname(member.vfsPath));
    writeVfsBinary(fs, member.vfsPath, extractZipEntry(bytes, member.entry), (member.fileMode & 0o777) || 0o644);
  }
}
