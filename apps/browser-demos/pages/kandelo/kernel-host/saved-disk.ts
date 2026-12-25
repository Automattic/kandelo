import { browserPersistenceDirectory } from "../../../../../host/src/browser-computer-storage";
import type { StagedSourceImage } from "./opfs-source-image";
import type { ImageOwnedRuntimeLazyAssets } from "../../../lib/init/image-owned-runtime-urls";
import {
  encodeManifestValue, parseComposition, parseLazyAssets, readManifestText, withManifestScope,
  type StoredComposition,
} from "./fixed-persistence-image";

/**
 * A new computer keeps one disk, a KIFS v3 volume made from its image, and
 * this record beside it. The record says what the page must know before the
 * disk is mounted.
 *
 * It is written after everything else, so a disk without one is unfinished.
 */
const FORMAT = "kandelo-computer-disk-v1";
const SHA256 = /^[0-9a-f]{64}$/;

export interface SavedDisk {
  /** The SHA-256 of the image that the disk was made from. */
  imageSha256: string;
  lazyAssets?: ImageOwnedRuntimeLazyAssets;
  composition: StoredComposition;
}

const recordName = (name: string) => `${name}.disk.json`;
/** The name that the kernel gives a new disk's first volume. */
const volumeName = (name: string) => `${name}.g0.volume`;

async function digest(text: string): Promise<string> {
  const bytes = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
  return Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join("");
}

/** The digest covers a list, so the order of an object's keys cannot change it. */
const contents = (name: string, identity: string, disk: SavedDisk) => encodeManifestValue(name,
  [FORMAT, identity, disk.imageSha256, disk.lazyAssets ?? null, disk.composition]);

/** Read a computer's record. Null means that its disk was never finished. */
export function loadSavedDisk(name: string, identity: string): Promise<SavedDisk | null> {
  return withManifestScope(name, async () => {
    const directory = await browserPersistenceDirectory(name);
    let file: FileSystemFileHandle;
    try { file = await directory.getFileHandle(recordName(name)); }
    catch (error) {
      if (error instanceof DOMException && error.name === "NotFoundError") return null;
      throw error;
    }
    // Its file is made before its contents, so an empty one was never finished.
    // A computer that has started is marked in the Library, and the caller
    // does not make that computer's disk again.
    if ((await file.getFile()).size === 0) return null;
    // A damaged record is an error and never a reason to make the disk again:
    // the disk holds somebody's files.
    const damaged = () => new Error("This computer's disk record is damaged; refusing to replace its files");
    let record: { format?: unknown; identity?: unknown; imageSha256?: unknown; lazyAssets?: unknown;
      composition?: unknown; sha256?: unknown };
    try { record = JSON.parse(await readManifestText(file, name)); }
    catch (error) {
      if (error instanceof SyntaxError) throw damaged();
      throw error;
    }
    if (typeof record?.format === "string" && record.format !== FORMAT && record.format.startsWith("kandelo-computer-disk-")) {
      throw new Error("This computer was saved by a different version of Kandelo");
    }
    if (record?.format !== FORMAT || typeof record.imageSha256 !== "string" || !SHA256.test(record.imageSha256)
      || typeof record.identity !== "string") throw damaged();
    let disk: SavedDisk;
    try {
      disk = {
        imageSha256: record.imageSha256,
        lazyAssets: parseLazyAssets(record.lazyAssets),
        composition: parseComposition(record.composition, name),
      };
    } catch (error) {
      if ((error as { code?: string } | null)?.code === "ENOMEM") throw error;
      throw damaged();
    }
    const stored = encodeManifestValue(name,
      [FORMAT, record.identity, record.imageSha256, record.lazyAssets ?? null, record.composition]);
    if (await digest(stored) !== record.sha256) throw damaged();
    if (record.identity !== identity) throw new Error("This saved disk belongs to a different computer");
    return disk;
  });
}

/** Finish a new computer. Its disk must be complete and flushed. */
export function saveSavedDisk(name: string, identity: string, disk: SavedDisk): Promise<void> {
  return withManifestScope(name, async () => {
    const record = encodeManifestValue(name, {
      format: FORMAT, identity, imageSha256: disk.imageSha256, lazyAssets: disk.lazyAssets ?? null,
      composition: disk.composition, sha256: await digest(contents(name, identity, disk)),
    });
    const directory = await browserPersistenceDirectory(name);
    const file = await directory.getFileHandle(recordName(name), { create: true });
    // The file changes when the writer closes, all at once.
    const writer = await file.createWritable();
    try {
      await writer.write(record);
      await writer.close();
    } catch (error) {
      await writer.abort().catch(() => {});
      throw error;
    }
  });
}

/**
 * Remove what an interrupted first start left. The caller holds the computer's
 * lease and has found neither a record nor a computer in an older format.
 */
export async function removeUnfinishedDisk(name: string): Promise<void> {
  const directory = await browserPersistenceDirectory(name);
  const names: string[] = [];
  for await (const file of directory.keys()) if (file.startsWith(`${name}.`)) names.push(file);
  for (const file of names) await directory.removeEntry(file);
}

/**
 * Make a downloaded KIFS v3 image the first volume of a new computer's disk,
 * without copying it. False means that the kernel must make the disk from the
 * file: the image is in an older format, or this browser cannot move a file.
 */
export async function moveImageIntoDisk(name: string, source: Pick<StagedSourceImage, "file" | "moveTo">): Promise<boolean> {
  const magic = new Uint8Array(await (await source.file.getFile()).slice(0, 4).arrayBuffer());
  if (String.fromCharCode(...magic) !== "KIFS") return false;
  return source.moveTo(await browserPersistenceDirectory(name), volumeName(name));
}
