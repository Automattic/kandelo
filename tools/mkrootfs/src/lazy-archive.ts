import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { zstdDecompressSync } from "node:zlib";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import { hasVfsErrorCode } from "../../../host/src/vfs/image-helpers";
import { ENOENT } from "../../../host/src/vfs/vfs-errors";
import { extractZipEntry, parseZipCentralDirectory, type ZipEntry } from "../../../host/src/vfs/zip";
import { planLazyArchiveEntries } from "../../../host/src/vfs/lazy-archive-paths";
import type { ManifestArchive } from "./manifest.ts";
import { requireArchiveMembers, type ArchiveBundle } from "./validate.ts";

export type ArtifactResolver = (artifact: string, owner?: string) => string;

export interface LoadedLazyArchive extends ArchiveBundle {
  bytes: Uint8Array;
  integrity: { sha256: string; bytes: number };
  symlinkTargets: Map<string, string>;
}

export function archiveMemberPath(base: string, member: string): string {
  return `${base === "/" ? "" : base}/${member}`;
}

export function lazyArchiveArtifact(archive: ManifestArchive): string {
  return archive.src ?? archive.url.replace(/^kandelo-lazy:/, "");
}

/** Index and hash the exact bytes that the hosts will fetch. */
export function loadLazyArchive(archive: ManifestArchive, sourcePath: string): LoadedLazyArchive {
  const bytes = readFileSync(sourcePath);
  const integrity = { sha256: createHash("sha256").update(bytes).digest("hex"), bytes: bytes.length };
  const required = archive.requiredMembers ?? [];
  const context = `${archive.package ?? archive.url} output ${sourcePath}`;
  let zipEntries: ZipEntry[];
  if (archive.format === "zstd") {
    const decoded = zstdDecompressSync(bytes, { maxOutputLength: 1024 * 1024 * 1024 });
    const fileName = required[0];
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
  requireArchiveMembers(archive, zipEntries, context);
  planLazyArchiveEntries(archive.url, zipEntries, archive.base, symlinkTargets);
  return { archive, bytes, zipEntries, symlinkTargets, integrity };
}

export function registerManifestLazyArchive(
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
  for (const member of archive.requiredMembers ?? []) {
    const path = archiveMemberPath(archive.base, member);
    if (!fs.isPathDeferred(path)) throw new Error(`${archive.url}: ${path} must be deferred`);
  }
}
