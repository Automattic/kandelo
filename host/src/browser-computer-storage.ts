import { formatErrorSummary } from "./host-diagnostic";

const UUID = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
const COMPUTER_ID = new RegExp(`^${UUID}$`);
const STORAGE_NAME = new RegExp(`^computer-(${UUID})(?:_j-${UUID})?$`);

export function assertBrowserComputerId(id: string): void {
  if (!COMPUTER_ID.test(id)) throw new Error("Invalid computer ID");
}

export function browserComputerStorageName(id: string): string {
  assertBrowserComputerId(id);
  return `computer-${id}`;
}

export function browserComputerIdForStorageName(name: string): string | null {
  return STORAGE_NAME.exec(name)?.[1] ?? null;
}

export async function browserComputersDirectory(create = true): Promise<FileSystemDirectoryHandle> {
  let root: FileSystemDirectoryHandle;
  try { root = await navigator.storage.getDirectory(); }
  catch (cause) {
    // Why: this runs before a guest exists. Preserve the native error while
    // identifying storage bootstrap, so a generic UnknownError isn't reported
    // as a compositor crash or interpreted as proof of memory exhaustion.
    throw new Error(`Opening browser computer storage (navigator.storage.getDirectory) failed: ${formatErrorSummary(cause)}`, { cause });
  }
  const kandelo = await root.getDirectoryHandle("kandelo", { create });
  return kandelo.getDirectoryHandle("computers", { create });
}

export async function browserComputerDirectory(id: string, create = true): Promise<FileSystemDirectoryHandle> {
  assertBrowserComputerId(id);
  return (await browserComputersDirectory(create)).getDirectoryHandle(id, { create });
}

export async function browserPersistenceDirectory(name: string): Promise<FileSystemDirectoryHandle> {
  const id = browserComputerIdForStorageName(name);
  if (id !== null) return (await browserComputerDirectory(id, false)).getDirectoryHandle("filesystem", { create: true });
  return (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay", { create: true });
}

export function browserJournalBelongsToComputer(name: string, journal: string): boolean {
  if (journal === name) return true;
  return browserComputerIdForStorageName(name) === null
    ? new RegExp(`^j-${UUID}$`).test(journal)
    : new RegExp(`^${name}_j-${UUID}$`).test(journal);
}

/**
 * Names the storage step a browser storage DOMException interrupted.
 *
 * WHY: WebKit reports most OPFS backend failures as an `UnknownError` with a
 * generic message and an empty stack, so a report cannot say which call
 * failed. Only DOMExceptions are wrapped: Kandelo's own errors already say
 * what failed. Use it only where no caller classifies the error by name or
 * type, because the wrapper is a plain Error that keeps the original as
 * `cause`.
 */
export function browserStorageStepFailure(step: string, cause: unknown): unknown {
  if (typeof DOMException === "undefined" || !(cause instanceof DOMException)) return cause;
  return new Error(`${step} failed: ${formatErrorSummary(cause)}`, { cause });
}
