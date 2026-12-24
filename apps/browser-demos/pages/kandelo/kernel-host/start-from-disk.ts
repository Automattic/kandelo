import type { BrowserKernel, BrowserKernelSavedDiskInitOptions } from "../../../../../host/src/browser-kernel-host";
import type { ImageOwnedRuntimeLazyAssets } from "../../../lib/init/image-owned-runtime-urls";
import { resolveDemoAssets } from "../../../../../web-libs/kandelo-session/src/demo-config";
import { demoAssetFetchUrl } from "./configured-assets";
import { applyDiskEdits } from "./disk-edits";
import type { ComposeImageResult } from "./image-composer";
import type { StagedSourceImage } from "./opfs-source-image";
import { assertPersistentImageBootMetadata } from "./persistent-image-boot-metadata";
import { ensurePersistentProfileAssets } from "./persistent-profile-assets";
import { moveImageIntoDisk, saveSavedDisk, type SavedDisk } from "./saved-disk";

export interface DiskStart extends Pick<BrowserKernelSavedDiskInitOptions,
  "kernelWasm" | "lazyUrlBase" | "lazyAssetDirectory" | "persistenceComputerLease"> {
  /** The computer's name in browser storage, and what its disk was made for. */
  name: string;
  identity: string;
  /** The finished disk to open, or the downloaded image to make one from. */
  disk: SavedDisk | StagedSourceImage;
  lazyAssets?: ImageOwnedRuntimeLazyAssets;
  composed: ComposeImageResult;
  profileId: string;
  tick(message: string): void;
  assertCurrent(): void;
}

/**
 * Start a Library computer's kernel from the computer's one disk.
 *
 * A new disk is the downloaded image itself, with this page's changes made to
 * its files through the kernel before anything runs. The record that finishes
 * the disk comes last, so an interrupted start begins again.
 */
export async function startFromDisk(kernel: BrowserKernel, start: DiskStart): Promise<void> {
  const { name, disk, composed, lazyUrlBase, assertCurrent } = start;
  const common = {
    kernelWasm: start.kernelWasm, lazyUrlBase, lazyAssetDirectory: start.lazyAssetDirectory,
    persistentComputerName: name, persistenceComputerLease: start.persistenceComputerLease,
  };
  const install = (profileId: string, existing: "keep" | "replace") => ensurePersistentProfileAssets(kernel,
    resolveDemoAssets(composed.imageConfig, profileId), start.tick, assertCurrent, demoAssetFetchUrl, existing);
  if (!("moveTo" in disk)) {
    await kernel.initFromSavedDisk({ ...common, diskName: name, imageSha256: disk.imageSha256, install: false });
    await assertPersistentImageBootMetadata(kernel, disk.composition);
    if (start.profileId !== disk.composition.profileId) {
      await install(start.profileId, "keep");
    }
    return;
  }

  const imageSha256 = disk.integrity.imageSha256;
  if (imageSha256 === undefined) throw new Error("The downloaded image has no SHA-256");
  start.tick("making the computer's disk...");
  if (await moveImageIntoDisk(name, disk)) {
    assertCurrent();
    await kernel.initFromSavedDisk({ ...common, diskName: name, imageSha256, install: true });
  } else {
    await kernel.initFromOpfsImage({
      ...common, vfsImageFile: disk.file, integrity: disk.integrity, experimentalResizablePersistenceName: name,
      kifsUpgradeProfile: "development", journalEnabled: true,
    });
    await disk.remove();
  }
  if (kernel.getRootfsFormatVersion() !== 3 || !kernel.getRootfsJournalEnabled()) {
    throw new Error("Could not make a KIFS v3 disk for the new computer");
  }
  await applyDiskEdits(kernel, composed.diskEdits ?? []);
  assertCurrent();
  await install(composed.profileId, "replace");
  assertCurrent();
  const { imageConfig, profileId, terminalSession, requiredServices } = composed;
  await saveSavedDisk(name, start.identity, {
    imageSha256, lazyAssets: start.lazyAssets,
    composition: {
      imageConfig, profileId, terminalSession, requiredServices,
      ...(lazyUrlBase === undefined ? {} : { lazyUrlBase }),
    },
  });
}
