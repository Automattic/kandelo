/** What a host and the page say about a saved computer. The kernel has the rest (`runtime-core::saved_computer`). */

/**
 * Upgrading an older journal to a disk is opt-in while it is being qualified.
 * A computer that has a disk opens it, whatever is asked for.
 */
export type SavedKifsProfile = "development" | "custom" | "legacy";
export type PersistenceBootReport = (message: string, source?: "Filesystem upgrade") => void;

/** A computer whose disk needs no image file beside it. */
export interface SavedDiskSource {
  /**
   * Make the disk: its first volume file holds the bytes of the image with
   * this SHA-256. Without it, the disk is there and is opened.
   */
  installImageSha256?: string;
}

export interface SavedComputerOptions {
  /** False keeps changes in the older journal that never changes which files exist. */
  resizable: boolean;
  requireExisting?: boolean;
  profile?: SavedKifsProfile;
  /** Give a new computer's disk a redo journal. */
  journalEnabled?: boolean;
  disk?: SavedDiskSource;
  report: PersistenceBootReport;
  /** The kernel has read the image. An error refuses the computer before anything is made for it. */
  imageLoaded?: () => void;
}

export function validateSavedKifsProfile(profile: unknown, resizable: boolean): void {
  if (profile === undefined) return;
  if (profile !== "development" && profile !== "custom" && profile !== "legacy") throw new Error("Unknown KIFS upgrade profile");
  if (!resizable) throw new Error("KIFS upgrade requires a resizable computer");
}

export class NoValidOverlayGenerationError extends Error {
  readonly recovery = "no-valid-overlay-generation" as const;

  constructor(options?: ErrorOptions) {
    super("persistent overlay has no valid journal generation; refusing to reset the computer", options);
    this.name = "NoValidOverlayGenerationError";
  }
}

export function isNoValidOverlayGenerationError(error: unknown): error is NoValidOverlayGenerationError {
  return error instanceof Error &&
    "recovery" in error && error.recovery === "no-valid-overlay-generation";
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

/** The disk may name its old generation or the new one. The next start finds out. */
export class UnconfirmedDiskError extends Error {
  constructor(cause: unknown) {
    super("Journal activated but durable activation publication failed; stop the writer", { cause });
    this.name = "UnconfirmedDiskError";
  }
}
