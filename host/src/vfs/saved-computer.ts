/** What a host and the page say about a saved computer. The kernel has the rest (`runtime-core::saved_computer`). */

import type { DiskDirectory, DiskStorage } from "./disk-files";

export type PersistenceBootReport = (message: string) => void;

/** A computer whose disk needs no image file beside it. */
export interface SavedDiskSource {
  /**
   * Make the disk: its first volume file holds the bytes of the image with
   * this SHA-256. Without it, the disk is there and is opened.
   */
  installImageSha256?: string;
}

export interface SavedComputerOptions {
  /** Its files. Without any, the computer is made. */
  directory: DiskDirectory;
  mustExist?: boolean;
  disk?: SavedDiskSource;
  report: PersistenceBootReport;
  /** Called when {@link DiskStorage} changes. It starts as `enough`. */
  onStorage?(left: DiskStorage): void;
}

export class NoValidOverlayGenerationError extends Error {
  readonly recovery = "no-valid-overlay-generation" as const;

  constructor(options?: ErrorOptions) {
    super("persistent overlay has no valid journal generation; refusing to reset the computer", options);
    this.name = "NoValidOverlayGenerationError";
  }
}

/**
 * A disk that no install ever finished. Its own files say so, and nobody's
 * work can be on it, so the caller may remove it and install again.
 */
export class UnfinishedDiskError extends Error {
  readonly recovery = "unfinished-disk" as const;

  constructor() {
    super("This computer's disk was never finished");
    this.name = "UnfinishedDiskError";
  }
}

export function isUnfinishedDiskError(error: unknown): error is UnfinishedDiskError {
  return error instanceof Error && "recovery" in error && error.recovery === "unfinished-disk";
}

/**
 * A computer from before KIFS v3. Kandelo no longer reads its files, and has
 * left them as they were.
 */
export class OlderComputerError extends Error {
  readonly recovery = "older-computer" as const;

  constructor() {
    super("This computer was saved by an earlier version of Kandelo, in a format that this version no longer opens."
      + " Its files are unchanged. Delete the computer to free their space.");
    this.name = "OlderComputerError";
  }
}

/** The disk may name its old generation or the new one. The next start finds out. */
export class UnconfirmedDiskError extends Error {
  constructor(cause: unknown) {
    super("Journal activated but durable activation publication failed; stop the writer", { cause });
    this.name = "UnconfirmedDiskError";
  }
}
