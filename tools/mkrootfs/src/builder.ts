// Build a kandelo rootfs VFS image from a source tree + manifest.
//
// Four passes (in order) so parents exist before children, file content is
// written before per-file mode/owner is applied, and archive members land
// on top of the explicit-manifest skeleton:
//
//   1. Directories  (sorted by depth: parents first)
//   2. Regular files (implicit src=sourceTree/<path>, or explicit src=)
//   3. Symlinks
//   4. Archives (zip extraction; per-archive fmode/dmode/uid/gid normalize
//      regular-file and directory values for deterministic builds, with an
//      explicit policy for trusted Unix executable bits; Unix symlink entries
//      retain their targets)
//
// Validation (manifest path duplicates, missing source files, archive
// collisions, archive-vs-explicit overlaps) runs ahead of any FS work — see
// `./validate.ts`.

import { lazyFileReference } from "./lazy-file.ts";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import type { VfsImageMetadata } from "../../../host/src/vfs/vfs-image-filesystem";
import { KANDELO_REFERENCE_EPOCH_SECONDS } from "../../../host/src/generated/abi";
import {
  parseZipCentralDirectory,
  extractZipEntry,
} from "../../../host/src/vfs/zip";
import {
  type ManifestArchive,
  type ManifestEntry,
  type ManifestNode,
} from "./manifest.ts";
import {
  validateManifestEntries,
  validateAndPlanArchives,
  type ArchiveBundle,
  type ArchiveExtractionPlan,
  type PlannedArchiveMember,
} from "./validate.ts";

import { loadManifestFiles } from "./manifest-files.ts";
import {
  lazyArchiveArtifact,
  loadLazyArchive,
  registerManifestLazyArchive,
  type ArtifactResolver,
  type LoadedLazyArchive,
} from "./lazy-archive.ts";

const DEFAULT_SAB_SIZE = 16 * 1024 * 1024;
// Kandelo's reference instant, not 0: 0 is reproducible too, but software
// reads it as "no timestamp" (PHP's opcache will not cache such a file).
const DEFAULT_SOURCE_DATE_EPOCH_SECONDS = KANDELO_REFERENCE_EPOCH_SECONDS;
const MAX_SOURCE_DATE_EPOCH_SECONDS = Math.floor(
  Number.MAX_SAFE_INTEGER / 1000,
);
const S_IFMT = 0o170000;
const S_IFDIR = 0o040000;
const textEncoder = new TextEncoder();
const symlinkTargetDecoder = new TextDecoder("utf-8", {
  fatal: true,
  ignoreBOM: true,
});

export interface BuildOptions {
  /** Absolute or repo-relative path to the implicit source tree (typically `images/rootfs/`). */
  sourceTree: string;
  /** Absolute or repo-relative path to the manifest file. */
  manifest: string;
  /** Additional manifests applied after `manifest`, in order. */
  manifestFragments?: string[];
  /** Root used to resolve explicit `src=` paths and `archive` URLs. */
  repoRoot: string;
  resolveArtifact?: ArtifactResolver;
  /** Base size in bytes the default capacity is derived from; defaults to 16 MiB. */
  sabSize?: number;
  /** Declared maximum filesystem size in bytes; defaults to 4x `sabSize`. */
  maxSizeBytes?: number;
  /** Optional image-level declarations, such as the required kernel ABI. */
  metadata?: VfsImageMetadata;
  /**
   * Canonical inode timestamp in whole seconds since the Unix epoch. Defaults
   * to Kandelo's reference instant (`KANDELO_REFERENCE_EPOCH_SECONDS`) so
   * identical inputs produce byte-identical images.
   */
  sourceDateEpochSeconds?: number;
  /** Optional sink for non-fatal audit messages (archive overrides, etc.). */
  onWarn?: (msg: string) => void;
}

export async function buildImage(opts: BuildOptions): Promise<Uint8Array> {
  const sourceDateEpochSeconds =
    opts.sourceDateEpochSeconds ?? DEFAULT_SOURCE_DATE_EPOCH_SECONDS;
  if (
    !Number.isSafeInteger(sourceDateEpochSeconds) ||
    sourceDateEpochSeconds < 0 ||
    sourceDateEpochSeconds > MAX_SOURCE_DATE_EPOCH_SECONDS
  ) {
    throw new Error(
      `sourceDateEpochSeconds must be an integer from 0 through ${MAX_SOURCE_DATE_EPOCH_SECONDS}`,
    );
  }

  const entries = loadManifestFiles([opts.manifest, ...(opts.manifestFragments ?? [])]);

  // Phase 1: text-only validation (no FS). Catches duplicate manifest paths.
  validateManifestEntries(entries);
  for (const entry of entries) {
    if (entry.kind === "node" && entry.materialize) {
      throw new Error("materialize=in-place requires an overlay builder with an imported base image");
    }
    if (entry.kind === "node" && (entry.archiveMember !== undefined || entry.group !== undefined)) {
      throw new Error("archive_member= and group= require an overlay builder with an imported base image");
    }
    if (entry.kind === "node" && entry.inherit !== undefined) {
      throw new Error(`inherit= requires an imported base image: ${entry.path}`);
    }
    if (entry.kind === "node" && entry.type === "d" && entry.artifact) {
      throw new Error(`${entry.source} line ${entry.lineNumber}: directory artifacts require a product overlay builder`);
    }
    if (entry.kind === "archive" && entry.replacesArchive !== undefined) {
      throw new Error("replaces_archive= requires an overlay builder with an imported base image");
    }
  }
  if (entries.some(entry => entry.replaces !== undefined)) {
    throw new Error("replaces= requires an overlay builder with an imported base image");
  }

  // Phase 2: load every archive's central directory, then validate overlaps.
  // Done up-front so an archive collision aborts before any FS write.
  const archiveBundles = loadArchives(entries, opts);
  const plan = validateAndPlanArchives(entries, archiveBundles.map(bundle => "lazy" in bundle ? bundle.lazy : bundle));
  for (const w of plan.warnings) opts.onWarn?.(w);

  const sabSize = opts.sabSize ?? DEFAULT_SAB_SIZE;
  if (opts.maxSizeBytes !== undefined && opts.maxSizeBytes < sabSize) {
    throw new Error("maxSizeBytes must be greater than or equal to sabSize");
  }

  // `maxSizeBytes` is a DECLARED capacity on the artifact, not an allocation:
  // the Rust writer builds a plan and streams it, so there is no live
  // filesystem to reserve memory for. `sabSize` is only the floor this default
  // is computed from.
  const maxSizeBytes = opts.maxSizeBytes ?? sabSize * 4;
  const mfs = KandeloImageFs.create();
  mfs.setImageCapacity(maxSizeBytes);

  buildDirectories(mfs, entries);
  buildFiles(mfs, entries, opts);
  buildSymlinks(mfs, entries);
  buildArchives(mfs, archiveBundles, plan);

  // The declared capacity is a PROMISE about the artifact, so it is checked
  // before the artifact exists rather than discovered while writing it.
  //
  // The Rust writer plans and streams, so nothing runs out of space while
  // writing; without this check an oversized manifest would produce, say, a
  // 2.4 MB image declaring a 1 MB capacity, silently.
  //
  // The check is against the EMITTED artifact, because that is what the
  // promise is about: an image whose declared growth ceiling is below its own
  // size declares a ceiling under its floor, and every consumer that sizes a
  // buffer from that declaration is then wrong. The message carries both
  // numbers, because a caller told only "too big" cannot tell whether to raise
  // the cap or shrink the tree.
  // `--sab-size` states the capacity a machine may grow into, not the size of
  // the image it boots from. The kernel's export (`build_export_image` in
  // crates/runtime-core/src/rootfs.rs) already sizes the body to the tree and
  // records the ceiling as a number, so no free tail becomes download bytes.
  const image = await mfs.saveImage({
    metadata: opts.metadata,
    normalizeTimestampsMs: sourceDateEpochSeconds * 1000,
  });
  if (image.byteLength > maxSizeBytes) {
    throw new Error(
      `image does not fit its declared capacity: ${image.byteLength} bytes emitted, `
        + `${maxSizeBytes} declared (maxSizeBytes)`,
    );
  }
  return image;
}

function artifactPath(opts: BuildOptions, path: string, owner?: string): string {
  return opts.resolveArtifact?.(path, owner) ?? resolve(opts.repoRoot, path);
}

function buildDirectories(mfs: KandeloImageFs, entries: ManifestEntry[]): void {
  const dirs = entries.filter(
    (e): e is ManifestNode => e.kind === "node" && e.type === "d",
  );
  dirs.sort((a, b) => depth(a.path) - depth(b.path));
  for (const d of dirs) {
    if (d.path === "/") continue; // root is implicit
    mfs.mkdirWithOwner(d.path, d.mode, d.uid, d.gid);
  }
}

function buildFiles(
  mfs: KandeloImageFs,
  entries: ManifestEntry[],
  opts: BuildOptions,
): void {
  const files = entries.filter(
    (e): e is ManifestNode => e.kind === "node" && e.type === "f",
  );
  for (const f of files) {
    if (f.lazyUrl !== undefined) {
      const bytes = f.artifact === undefined ? undefined : readFileSync(artifactPath(opts, f.artifact, f.package));
      const reference = bytes === undefined
        ? { url: f.lazyUrl, size: f.lazySize!, sha256: f.lazyDigest }
        : lazyFileReference(f.lazyUrl, bytes);
      // Original mkrootfs call order preserves mode after assigning ownership.
      mfs.registerLazyFile(f.path, reference.url, reference.size, f.mode, reference.sha256);
      mfs.chown(f.path, f.uid, f.gid);
      mfs.chmod(f.path, f.mode);
      continue;
    }
    const sourcePath = f.artifact !== undefined
      ? artifactPath(opts, f.artifact, f.package)
      : f.src
      ? resolve(opts.repoRoot, f.src)
      : resolve(opts.sourceTree, f.path.replace(/^\//, ""));
    let content: Uint8Array;
    try {
      content = new Uint8Array(readFileSync(sourcePath));
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code === "ENOENT") {
        throw new Error(
          `manifest line ${f.lineNumber}: source file not found: ${sourcePath}`,
        );
      }
      throw e;
    }
    mfs.createFileWithOwner(f.path, f.mode, f.uid, f.gid, content);
  }
}

function buildSymlinks(mfs: KandeloImageFs, entries: ManifestEntry[]): void {
  const symlinks = entries.filter(
    (e): e is ManifestNode => e.kind === "node" && e.type === "l",
  );
  for (const l of symlinks) {
    // The parser guarantees target is set for type=l; assert for typing.
    if (!l.target) throw new Error(`internal: symlink ${l.path} missing target`);
    mfs.symlink(l.target, l.path, l.uid, l.gid);
  }
}

interface LoadedArchive extends ArchiveBundle {
  zipBytes: Uint8Array;
}

function loadArchives(
  entries: ManifestEntry[],
  opts: BuildOptions,
): (LoadedArchive | { lazy: LoadedLazyArchive })[] {
  const archives = entries.filter(
    (e): e is ManifestArchive => e.kind !== "node",
  );
  const out: (LoadedArchive | { lazy: LoadedLazyArchive })[] = [];
  for (const a of archives) {
    if (a.kind === "lazy-archive") {
      out.push({ lazy: loadLazyArchive(a, artifactPath(opts, lazyArchiveArtifact(a), a.package)) });
      continue;
    }
    const archivePath = a.package === undefined ? resolve(opts.repoRoot, a.url) : artifactPath(opts, a.url, a.package);
    let zipBytes: Uint8Array;
    try {
      zipBytes = new Uint8Array(readFileSync(archivePath));
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code === "ENOENT") {
        throw new Error(
          `manifest line ${a.lineNumber}: archive not found: ${archivePath}`,
        );
      }
      throw e;
    }
    const zipEntries = parseZipCentralDirectory(zipBytes);
    out.push({ archive: a, zipBytes, zipEntries });
  }
  return out;
}

function buildArchives(
  mfs: KandeloImageFs,
  archives: (LoadedArchive | { lazy: LoadedLazyArchive })[],
  plan: ArchiveExtractionPlan,
): void {
  for (const loaded of archives) {
    if ("lazy" in loaded) {
      registerManifestLazyArchive(mfs, loaded.lazy);
      continue;
    }
    const members = plan.membersByArchive.get(loaded.archive);
    const skip = plan.skipByArchive.get(loaded.archive);
    if (!members || !skip) {
      throw new Error(
        `internal: archive "${loaded.archive.url}" has no validated extraction plan`,
      );
    }
    extractArchive(mfs, loaded.zipBytes, members, loaded.archive, skip);
  }
}

function extractArchive(
  mfs: KandeloImageFs,
  zipBytes: Uint8Array,
  members: PlannedArchiveMember[],
  a: ManifestArchive,
  skipPaths: Set<string>,
): void {
  // Directories must land first so parents exist before regular files and
  // symlinks. The planner has already rejected every non-canonical or unsafe
  // path graph, so extraction never normalizes archive-supplied names.
  const directories = members
    .filter((member) => member.kind === "directory")
    .sort((x, y) => depth(x.vfsPath) - depth(y.vfsPath));
  const files = members.filter((member) => member.kind === "file");
  const symlinks = members.filter((member) => member.kind === "symlink");

  for (const member of directories) {
    if (existsAt(mfs, member.vfsPath)) {
      requireDirectory(mfs, member.vfsPath, a);
      continue;
    }
    mfs.mkdirWithOwner(member.vfsPath, a.dmode ?? 0o755, a.uid, a.gid);
  }

  for (const member of files) {
    if (skipPaths.has(member.vfsPath)) continue;
    ensureParentDirs(mfs, member.vfsPath, a);
    const content = extractZipEntry(zipBytes, member.entry);
    mfs.createFileWithOwner(member.vfsPath, member.fileMode, a.uid, a.gid, content);
  }

  for (const member of symlinks) {
    if (skipPaths.has(member.vfsPath)) continue;
    ensureParentDirs(mfs, member.vfsPath, a);
    const targetBytes = extractZipEntry(zipBytes, member.entry);
    const target = decodeSymlinkTarget(targetBytes, member);
    mfs.symlink(target, member.vfsPath, a.uid, a.gid);
  }
}

function decodeSymlinkTarget(
  bytes: Uint8Array,
  member: PlannedArchiveMember,
): string {
  const context = `archive symlink "${member.vfsPath}" (member ${JSON.stringify(member.entry.fileName)})`;
  if (bytes.byteLength === 0) {
    throw new Error(`${context} has an empty target`);
  }
  if (bytes.includes(0)) {
    throw new Error(`${context} target contains a NUL byte`);
  }

  let target: string;
  try {
    target = symlinkTargetDecoder.decode(bytes);
  } catch {
    throw new Error(`${context} target is not valid UTF-8`);
  }

  const roundTrip = textEncoder.encode(target);
  if (!bytesEqual(bytes, roundTrip)) {
    throw new Error(`${context} target cannot be preserved byte-for-byte`);
  }
  return target;
}

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function ensureParentDirs(
  mfs: KandeloImageFs,
  filePath: string,
  a: ManifestArchive,
): void {
  const parts = filePath.split("/").filter(Boolean);
  parts.pop(); // drop the file component
  let cur = "";
  for (const part of parts) {
    cur += "/" + part;
    if (existsAt(mfs, cur)) {
      requireDirectory(mfs, cur, a);
      continue;
    }
    mfs.mkdirWithOwner(cur, a.dmode ?? 0o755, a.uid, a.gid);
  }
}

function requireDirectory(
  mfs: KandeloImageFs,
  path: string,
  a: ManifestArchive,
): void {
  const st = mfs.lstat(path);
  if ((st.mode & S_IFMT) !== S_IFDIR) {
    throw new Error(
      `archive "${a.url}" cannot create a member below "${path}": existing path is not a directory`,
    );
  }
}

function existsAt(mfs: KandeloImageFs, path: string): boolean {
  try {
    mfs.lstat(path);
    return true;
  } catch {
    return false;
  }
}

function depth(p: string): number {
  return p.split("/").filter(Boolean).length;
}
