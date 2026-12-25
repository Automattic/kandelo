import type { BrowserKernel, BrowserKernelSavedDiskInitOptions } from "../../../../../host/src/browser-kernel-host";
import type { StagedSourceImage } from "./opfs-source-image";
import { moveImageIntoDisk } from "./saved-disk";

export interface DiskStart extends Pick<BrowserKernelSavedDiskInitOptions,
  "kernelWasm" | "lazyUrlBase" | "lazyAssetDirectory" | "persistenceComputerLease"> {
  /** The computer's name in browser storage. */
  name: string;
  /** The downloaded image to make the disk from. Without it, the disk is opened. */
  image?: StagedSourceImage;
}

/**
 * Start a Library computer's kernel from the computer's one disk.
 *
 * A new disk is the downloaded image itself. The kernel gives it an identity,
 * its capacity and a journal, and that is all of its setup: the page changes no
 * file on it.
 */
export async function startFromDisk(kernel: BrowserKernel, { name, image, ...common }: DiskStart): Promise<void> {
  const options = { ...common, persistentComputerName: name };
  if (image === undefined) {
    await kernel.initFromSavedDisk({ ...options, diskName: name });
    return;
  }
  const installImageSha256 = image.integrity.imageSha256;
  if (installImageSha256 === undefined) throw new Error("The downloaded image has no SHA-256");
  if (await moveImageIntoDisk(name, image)) {
    await kernel.initFromSavedDisk({ ...options, diskName: name, installImageSha256 });
  } else {
    await kernel.initFromOpfsImage({
      ...options, vfsImageFile: image.file, integrity: image.integrity, experimentalResizablePersistenceName: name,
      kifsUpgradeProfile: "development", journalEnabled: true,
    });
    await image.remove();
  }
  if (kernel.getRootfsFormatVersion() !== 3 || !kernel.getRootfsJournalEnabled()) {
    throw new Error("Could not make a KIFS v3 disk for the new computer");
  }
}
