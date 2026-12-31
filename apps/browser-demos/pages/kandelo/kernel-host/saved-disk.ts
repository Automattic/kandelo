import { browserPersistenceDirectory } from "../../../../../host/src/kernel/browser/computer-storage";
import type { ComputerLazyAddresses } from "../../../../../web-libs/kandelo-session/src/computer-library";
import { OlderComputerError } from "../../../../../host/src/vfs/saved-computer";
import type { StagedSourceImage } from "./opfs-source-image";

/**
 * A saved computer keeps one disk: a KIFS v3 volume, which begins as
 * the downloaded image itself, with the kernel's journal and control files
 * beside it. The kernel reads from those files whether the disk is installed.
 * The page keeps no record of that.
 */

/** The name that the kernel gives a new disk's first volume. */
const volumeName = (name: string) => `${name}.g0.volume`;

/** The files that an install makes: the kernel's, and the record that the page used to keep beside them. */
const INSTALL_FILE = /^(?:activation[01]|g\d+\.volume(?:-seal|-redo)?|disk\.json)$/;

/** Refuse the boots that a saved computer does not take. */
export function assertSavedComputerBootAllowed(
  candidateEvidence: boolean,
  boot: { inputs?: readonly unknown[]; parameters?: { runScript?: unknown } },
): void {
  if (candidateEvidence) {
    throw new Error("experimental persistence is unavailable for protected candidate boots");
  }
  if (boot.inputs?.length || boot.parameters?.runScript !== undefined) {
    throw new Error("experimental persistence refuses boot-link inputs and scripts");
  }
}

async function diskFiles(name: string): Promise<{ directory: FileSystemDirectoryHandle; names: string[] }> {
  const directory = await browserPersistenceDirectory(name);
  const names: string[] = [];
  // Before KIFS v3, a computer's journal could be named `<name>_j-<id>`.
  for await (const file of directory.keys()) if (file.startsWith(`${name}.`) || file.startsWith(`${name}_j-`)) names.push(file);
  return { directory, names };
}

/**
 * Throw if the kernel found no finished disk, but there are files of a computer
 * from before KIFS v3. They hold somebody's work, so no install may replace them.
 */
export async function refuseOlderComputer(name: string): Promise<void> {
  const { names } = await diskFiles(name);
  if (names.some(file => !INSTALL_FILE.test(file.slice(name.length + 1)))) throw new OlderComputerError();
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
  await refuseOlderComputer(name);
  const { directory, names } = await diskFiles(name);
  for (const file of names) await directory.removeEntry(file);
}

/**
 * Make a downloaded image the first volume of a new computer's disk, without
 * copying it.
 */
export async function moveImageIntoDisk(name: string, source: Pick<StagedSourceImage, "file" | "moveTo">): Promise<void> {
  const magic = new Uint8Array(await (await source.file.getFile()).slice(0, 4).arrayBuffer());
  if (String.fromCharCode(...magic) !== "KIFS") {
    throw new Error("This disk image is not a KIFS v3 image. Build it again with this version of Kandelo.");
  }
  await source.moveTo(await browserPersistenceDirectory(name), volumeName(name));
}

/**
 * Where the image's deferred files are, for a computer that was made while the
 * page still kept a record beside the disk. The addresses are all that the
 * record is read for. One that is missing or damaged leaves this deployment's
 * own addresses, and never stops the disk from being opened.
 */
export async function recordedLazyAddresses(name: string): Promise<ComputerLazyAddresses> {
  try {
    const { directory, names } = await diskFiles(name);
    const recordName = ["disk.json", "base.json"].map(suffix => `${name}.${suffix}`).find(file => names.includes(file));
    if (recordName === undefined) return {};
    const file = await (await directory.getFileHandle(recordName)).getFile();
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
