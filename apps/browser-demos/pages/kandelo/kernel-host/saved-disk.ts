import { browserPersistenceDirectory } from "../../../../../host/src/browser-computer-storage";
import type { ComputerLazyAddresses } from "../../../../../web-libs/kandelo-session/src/computer-library";
import type { StagedSourceImage } from "./opfs-source-image";

/**
 * A computer in the Library keeps one disk: a KIFS v3 volume, which begins as
 * the downloaded image itself, with the kernel's journal and control files
 * beside it. The kernel reads from those files whether the disk is installed.
 * The page keeps no record of that.
 */

/** The name that the kernel gives a new disk's first volume. */
const volumeName = (name: string) => `${name}.g0.volume`;

async function diskFiles(name: string): Promise<{ directory: FileSystemDirectoryHandle; names: string[] }> {
  const directory = await browserPersistenceDirectory(name);
  const names: string[] = [];
  for await (const file of directory.keys()) if (file.startsWith(`${name}.`)) names.push(file);
  return { directory, names };
}

/** Whether this browser has any file of the computer's disk. */
export async function hasDiskFiles(name: string): Promise<boolean> {
  return (await diskFiles(name)).names.length !== 0;
}

/**
 * Remove what an interrupted install left. The caller holds the computer's
 * lease, and the kernel has said that no install finished.
 */
export async function removeUnfinishedDisk(name: string): Promise<void> {
  const { directory, names } = await diskFiles(name);
  for (const file of names) await directory.removeEntry(file);
}

/**
 * Make a downloaded KIFS v3 image the first volume of a new computer's disk,
 * without copying it. False means that the image is in an older format, and
 * the kernel must make the disk from the file.
 */
export async function moveImageIntoDisk(name: string, source: Pick<StagedSourceImage, "file" | "moveTo">): Promise<boolean> {
  const magic = new Uint8Array(await (await source.file.getFile()).slice(0, 4).arrayBuffer());
  if (String.fromCharCode(...magic) !== "KIFS") return false;
  await source.moveTo(await browserPersistenceDirectory(name), volumeName(name));
  return true;
}

/**
 * Where the image's deferred files are, for a computer that was made while the
 * page still kept a record beside the disk. The addresses are all that the
 * record is read for. One that is missing or damaged leaves this deployment's
 * own addresses, and never stops the disk from being opened.
 */
export async function recordedLazyAddresses(name: string): Promise<ComputerLazyAddresses> {
  try {
    const directory = await browserPersistenceDirectory(name);
    const file = await (await directory.getFileHandle(`${name}.disk.json`)).getFile();
    if (file.size > 1024 * 1024) return {};
    const record = JSON.parse(await file.text()) as { lazyAssets?: unknown; composition?: { lazyUrlBase?: unknown } };
    const text = (value: unknown): value is string => typeof value === "string" && value.length <= 4096;
    const assets = record.lazyAssets as ComputerLazyAddresses["assets"] | null | undefined;
    const urlBase = record.composition?.lazyUrlBase;
    return {
      ...(text(urlBase) ? { urlBase } : {}),
      ...(assets && text(assets.deploymentBase) && text(assets.directoryUrl) && text(assets.manifestUrl)
        ? { assets: { deploymentBase: assets.deploymentBase, directoryUrl: assets.directoryUrl, manifestUrl: assets.manifestUrl } } : {}),
    };
  } catch { return {}; }
}
