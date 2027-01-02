import type { BrowserComputer, InternalBrowserStartOptions } from "../../../../../host/src/owner/browser/computer";
import { internals } from "../../../../../host/src/owner/internals";
import type { StagedSourceImage } from "./opfs-source-image";
import { moveImageIntoDisk } from "./saved-disk";

export interface DiskStart extends Pick<InternalBrowserStartOptions, "kernel" | "lazyFiles" | "limits"> {
  /** The computer's name in browser storage. */
  name: string;
  /** What keeps other pages from the computer, if this page has it already. */
  lease?: Exclude<NonNullable<InternalBrowserStartOptions["savedComputer"]>["lock"], string>;
  /** The downloaded image to make the disk from. Without it, the disk is opened. */
  image?: StagedSourceImage;
}

/**
 * Start a saved computer's kernel from the computer's one disk.
 *
 * A new disk is the downloaded image itself. The kernel gives it an identity,
 * its capacity and a journal, and that is all of its setup: the page changes no
 * file on it.
 */
export async function startFromDisk(kernel: BrowserComputer, { name, lease, image, ...start }: DiskStart): Promise<void> {
  const savedComputer = { name, lock: lease };
  if (image === undefined) {
    await internals(kernel).start({ from: "disk", savedComputer, ...start });
    return;
  }
  const downloadedDisk = image.integrity.imageSha256;
  if (downloadedDisk === undefined) throw new Error("The downloaded image has no SHA-256");
  await moveImageIntoDisk(name, image);
  await internals(kernel).start({ from: { downloadedDisk }, savedComputer, ...start });
  if (internals(kernel).getRootfsFormatVersion() !== 3 || !internals(kernel).getRootfsJournalEnabled()) {
    throw new Error("Could not make a KIFS v3 disk for the new computer");
  }
}
