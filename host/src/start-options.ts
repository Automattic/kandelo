/** How to start a computer. Both hosts take these; each adds what only it can
 * start from. */
import type { LazyFileAddresses } from "./start-computer";
import type { ClosedLazyAsset } from "./vfs/closed-lazy-assets";

export interface StartOptions<From, Saved extends SavedComputer = SavedComputer> {
  /** Where the computer's files come from. */
  from: From;
  /** The kernel's file, if not the one that comes with this package. */
  kernel?: ArrayBuffer;
  /** Where the files are that the image names but does not carry. */
  lazyFiles?: LazyFiles;
  /** Ignore the set-user-ID and set-group-ID bits of the image's files. */
  nosuid?: boolean;
  /**
   * Keep the computer's files on a disk of its own, so that it goes on where it
   * stopped the next time. If the disk is there already, the image only has the
   * files that the computer has not changed.
   */
  savedComputer?: Saved;
}

export interface LazyFiles extends Omit<LazyFileAddresses, "closedAssets"> {
  /** All of these files, by their addresses. Nothing else is fetched. */
  closedAssets?: readonly ClosedLazyAsset[];
}

export interface SavedComputer {
  /** Its files' names begin with this: an absolute path on Node.js, a name in a
   * browser's storage. */
  name: string;
  /** Fail if it is not there, instead of making it. */
  mustExist?: boolean;
}

/** The bytes of an image, or `"default"` for the one that comes with Kandelo. */
export type ImageSource = "default" | Uint8Array | ArrayBuffer;
