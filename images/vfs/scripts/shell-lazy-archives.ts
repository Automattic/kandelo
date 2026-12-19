// WHY TypeScript: TypeScript tests (host, browser and package tests) compose
// the shell's lazy archives and profile scripts into in-process images, with
// the same indexing, integrity and collision checks the Rust image builder
// applies when it builds the shell. No image build runs this file. Removal
// condition: those tests build their fixtures with `cargo xtask vfs-image`.

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { zstdDecompressSync } from "node:zlib";
import { installManifestNodes } from "./install-manifest-nodes";
import { readShellManifestFragment } from "../lib/init/shell-manifest-files";
import type { ManifestArchive } from "../lib/manifest-entries";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import { hasVfsErrorCode } from "../../../host/src/vfs/image-helpers";
import { ENOENT } from "../../../host/src/vfs/vfs-errors";
import { extractZipEntry, parseZipCentralDirectory, type ZipEntry } from "../../../host/src/vfs/zip";
import { planLazyArchiveEntries } from "../../../host/src/vfs/lazy-archive-paths";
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

// ── Lazy archive indexing and registration ─────────────────────────

interface LoadedLazyArchive {
  archive: ManifestArchive;
  zipEntries: ZipEntry[];
  bytes: Uint8Array;
  integrity: { sha256: string; bytes: number };
  symlinkTargets: Map<string, string>;
}

function archiveMemberPath(base: string, member: string): string {
  return `${base === "/" ? "" : base}/${member}`;
}

/** Index and hash the exact bytes that the hosts will fetch. */
function loadLazyArchive(archive: ManifestArchive, sourcePath: string): LoadedLazyArchive {
  const bytes = readFileSync(sourcePath);
  const integrity = { sha256: createHash("sha256").update(bytes).digest("hex"), bytes: bytes.length };
  const context = `${archive.package ?? archive.url} output ${sourcePath}`;
  let zipEntries: ZipEntry[];
  if (archive.format === "zstd") {
    const decoded = zstdDecompressSync(bytes, { maxOutputLength: 1024 * 1024 * 1024 });
    const fileName = archive.member!;
    zipEntries = [{
      fileName,
      fileNameBytes: Buffer.from(fileName),
      compressedSize: bytes.length,
      uncompressedSize: decoded.length,
      compressionMethod: 0,
      localHeaderOffset: 0,
      mode: 0o755,
      isDirectory: false,
      isSymlink: false,
      externalAttrs: 0,
      creatorOS: 3,
    }];
  } else {
    try {
      zipEntries = parseZipCentralDirectory(bytes);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      throw new Error(`${context} is not a valid lazy ZIP: ${message}`, { cause: error });
    }
  }
  const symlinkTargets = new Map<string, string>();
  const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
  for (const entry of zipEntries) {
    if (!entry.isSymlink) continue;
    const target = extractZipEntry(bytes, entry);
    if (target.length === 0 || target.includes(0)) {
      throw new Error(`${context} symlink ${entry.fileName} has an empty target or a NUL byte`);
    }
    try {
      symlinkTargets.set(entry.fileName, decoder.decode(target));
    } catch (error) {
      throw new Error(`${context} symlink ${entry.fileName} target is not valid UTF-8`, { cause: error });
    }
  }
  // An archive that installs only directories is a packaging mistake.
  if (!zipEntries.some(entry => !entry.isDirectory)) {
    throw new Error(`${context} contains no files or symlinks`);
  }
  planLazyArchiveEntries(archive.url, zipEntries, archive.base, symlinkTargets);
  return { archive, bytes, zipEntries, symlinkTargets, integrity };
}

function registerManifestLazyArchive(
  fs: VfsImageFilesystem,
  loaded: LoadedLazyArchive,
): void {
  const { archive, zipEntries, symlinkTargets, integrity } = loaded;
  // Check the imported tree before registration creates any directory or stub.
  const replacedPaths = new Set(archive.replaces);
  for (const path of replacedPaths) {
    if (!zipEntries.some(entry => !entry.isDirectory &&
        archiveMemberPath(archive.base, entry.fileName) === path)) {
      throw new Error(`${archive.url}: replaces= names a path the archive does not install: ${path}`);
    }
  }
  const checkedDirectories = new Set<string>();
  const toUnlink: string[] = [];
  const requireAvailable = (path: string, directory: boolean): void => {
    let mode: number;
    try {
      mode = fs.lstat(path).mode;
    } catch (error) {
      if (hasVfsErrorCode(error, ENOENT)) return;
      throw error;
    }
    const existingDirectory = (mode & 0o170000) === 0o040000;
    if (directory && existingDirectory) return;
    if (!directory && !existingDirectory && replacedPaths.has(path)) {
      toUnlink.push(path);
      return;
    }
    throw new Error(`Lazy archive ${archive.url} collides with existing ${path}`);
  };
  for (const entry of zipEntries) {
    const member = entry.isDirectory ? entry.fileName.slice(0, -1) : entry.fileName;
    const path = archiveMemberPath(archive.base, member);
    requireAvailable(path, entry.isDirectory);
    for (let at = path.lastIndexOf("/"); at > 0; at = path.lastIndexOf("/", at - 1)) {
      const parent = path.slice(0, at);
      if (checkedDirectories.has(parent)) break;
      requireAvailable(parent, true);
      checkedDirectories.add(parent);
    }
  }

  for (const path of toUnlink) fs.unlink(path);

  const opts = {
    url: archive.url,
    uid: archive.uid,
    gid: archive.gid,
    directoryMode: archive.dmode,
    integrity,
  };
  if (archive.format === "zstd") {
    if (!fs.registerLazyZstdFile) throw new Error(`${archive.url}: filesystem cannot register a standalone Zstandard asset`);
    const member = zipEntries[0];
    fs.registerLazyZstdFile({
      ...opts,
      path: archiveMemberPath(archive.base, member.fileName),
      size: member.uncompressedSize,
      mode: archive.fmode ?? member.mode,
    });
  } else {
    if (!fs.registerLazyArchive) throw new Error(`${archive.url}: filesystem cannot register a lazy archive`);
    fs.registerLazyArchive({
      ...opts,
      mountPrefix: archive.base,
      symlinkTargets,
      entries: zipEntries.map(entry => {
        if (archive.fmodePolicy === "preserve" || archive.fmode === undefined || entry.isDirectory || entry.isSymlink) return entry;
        const executable = archive.fmodePolicy === "preserve-executable" && entry.creatorOS === 3;
        return { ...entry, mode: archive.fmode | (executable ? entry.mode & 0o111 : 0) };
      }),
    });
  }
  for (const entry of zipEntries) {
    if (entry.isDirectory || entry.isSymlink) continue;
    const path = archiveMemberPath(archive.base, entry.fileName);
    if (!fs.isPathDeferred(path)) throw new Error(`${archive.url}: ${path} must be deferred`);
  }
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
