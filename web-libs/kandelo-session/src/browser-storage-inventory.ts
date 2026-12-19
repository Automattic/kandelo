/**
 * What Kandelo stores for this browser origin, with sizes, and the deletions
 * a visitor may confirm to free space.
 *
 * WHY TypeScript: the inventory reads OPFS, Cache Storage and the computer
 * library, which only browser JavaScript can reach.
 *
 * Only this origin's data is visible. Firefox counts other ports of the same
 * host against the same limit, but their data belongs to their origins: it
 * can be removed from those addresses or through the browser's site data
 * settings, never from here.
 */
import { BrowserComputerStore } from "./browser-computer-store";
import type { ComputerRetention } from "./computer-library";

/** Cache Storage names the service worker uses for re-downloadable VFS
 * assets: `kandelo-sw:<scope>:lazy-assets-v1[:<version>]`. */
const LAZY_ASSET_CACHE = /^kandelo-sw:[^:]+:lazy-assets-v1(?::|$)/;
const IMAGE_EXPORTS_DIRECTORY = "kandelo-image-exports";
const EXPERIMENTAL_PERSISTENCE_DIRECTORY = "kandelo-persistent-overlay";

export type StorageItem =
  | { kind: "computer"; key: string; id: string; title: string; retention: ComputerRetention; lastOpenedAt: number; bytes: number }
  | { kind: "unreadable-computer"; key: string; id: string; problem: string; bytes: number }
  | { kind: "cached-downloads"; key: string; cacheName: string; entries: number; bytes: number }
  | { kind: "image-exports"; key: string; bytes: number }
  /** Shown for its size only: Kandelo cannot tell whether another tab is
   * using an experimental persistent computer. */
  | { kind: "experimental-persistence"; key: string; bytes: number };

export interface StorageInventory {
  items: StorageItem[];
  /** Sum of the listed items. */
  listedBytes: number;
  /** Parts that could not be read, in plain words. */
  problems: string[];
}

async function directorySize(directory: FileSystemDirectoryHandle): Promise<number> {
  let total = 0;
  for await (const entry of (directory as unknown as { values(): AsyncIterable<FileSystemHandle> }).values()) {
    if (entry.kind === "file") total += (await (entry as FileSystemFileHandle).getFile()).size;
    else total += await directorySize(entry as FileSystemDirectoryHandle);
  }
  return total;
}

async function optionalDirectory(parent: FileSystemDirectoryHandle, name: string): Promise<FileSystemDirectoryHandle | null> {
  try { return await parent.getDirectoryHandle(name); }
  catch (error) {
    if (error instanceof DOMException && (error.name === "NotFoundError" || error.name === "TypeMismatchError")) return null;
    throw error;
  }
}

async function cacheSize(cache: Cache): Promise<{ entries: number; bytes: number }> {
  const requests = await cache.keys();
  let bytes = 0;
  for (const request of requests) {
    const response = await cache.match(request);
    if (!response) continue;
    const length = Number(response.headers.get("content-length"));
    if (Number.isSafeInteger(length) && length >= 0) {
      await response.body?.cancel().catch(() => {});
      bytes += length;
    } else {
      bytes += (await response.blob()).size;
    }
  }
  return { entries: requests.length, bytes };
}

function describe(error: unknown): string {
  return error instanceof Error ? `${error.name}: ${error.message}` : String(error);
}

export async function readStorageInventory(): Promise<StorageInventory> {
  const items: StorageItem[] = [];
  const problems: string[] = [];

  let root: FileSystemDirectoryHandle | null = null;
  try { root = await navigator.storage.getDirectory(); }
  catch (error) { problems.push(`Origin private file system could not be opened: ${describe(error)}`); }

  if (root !== null) {
    try {
      const store = new BrowserComputerStore();
      const computers = await store.list();
      const kandeloDirectory = await optionalDirectory(root, "kandelo");
      const computersDirectory = kandeloDirectory && await optionalDirectory(kandeloDirectory, "computers");
      const sizeOf = async (id: string) => {
        const directory = computersDirectory && await optionalDirectory(computersDirectory, id);
        return directory ? directorySize(directory) : 0;
      };
      for (const computer of computers) {
        items.push({ kind: "computer", key: `computer:${computer.id}`, id: computer.id, title: computer.title,
          retention: computer.retention, lastOpenedAt: computer.lastOpenedAt, bytes: await sizeOf(computer.id) });
      }
      for (const issue of store.issues) {
        items.push({ kind: "unreadable-computer", key: `computer:${issue.id}`, id: issue.id, problem: issue.message, bytes: await sizeOf(issue.id) });
      }
    } catch (error) { problems.push(`Saved computers could not be listed: ${describe(error)}`); }

    for (const [name, kind] of [[IMAGE_EXPORTS_DIRECTORY, "image-exports"], [EXPERIMENTAL_PERSISTENCE_DIRECTORY, "experimental-persistence"]] as const) {
      try {
        const directory = await optionalDirectory(root, name);
        if (directory === null) continue;
        const bytes = await directorySize(directory);
        if (bytes > 0) items.push({ kind, key: kind, bytes });
      } catch (error) { problems.push(`${name} could not be measured: ${describe(error)}`); }
    }
  }

  if (typeof caches !== "undefined") {
    try {
      for (const cacheName of await caches.keys()) {
        if (!LAZY_ASSET_CACHE.test(cacheName)) continue;
        const { entries, bytes } = await cacheSize(await caches.open(cacheName));
        if (entries > 0) items.push({ kind: "cached-downloads", key: `cache:${cacheName}`, cacheName, entries, bytes });
      }
    } catch (error) { problems.push(`Cached downloads could not be measured: ${describe(error)}`); }
  }

  return { items, listedBytes: items.reduce((sum, item) => sum + item.bytes, 0), problems };
}

/** What deleting `item` loses, for the confirmation the visitor must give. */
export function storageItemLoss(item: StorageItem): string {
  switch (item.kind) {
    case "computer":
      return `Deleting “${item.title}” permanently removes this computer and every file saved in it from this browser. Export anything you need first. This cannot be undone.`;
    case "unreadable-computer":
      return `Deleting this unreadable computer (${item.id}) permanently removes its saved files from this browser. This cannot be undone.`;
    case "cached-downloads":
      return "Clearing cached downloads removes copies of Kandelo files that were downloaded before. No computer or saved file is deleted; Kandelo downloads the files again when a computer needs them.";
    case "image-exports":
      return "Deleting unfinished image exports removes staged disk images that were never saved. An export running in another tab will fail.";
    case "experimental-persistence":
      return "Experimental persistent computers cannot be deleted here.";
  }
}

export async function deleteStorageItem(item: StorageItem): Promise<void> {
  switch (item.kind) {
    case "computer":
    case "unreadable-computer":
      // The store takes the computer's persistence lease, so a computer open
      // in another tab is refused rather than removed underneath it.
      await new BrowserComputerStore().remove(item.id);
      return;
    case "cached-downloads":
      await caches.delete(item.cacheName);
      return;
    case "image-exports":
      await (await navigator.storage.getDirectory()).removeEntry(IMAGE_EXPORTS_DIRECTORY, { recursive: true });
      return;
    case "experimental-persistence":
      throw new Error("Experimental persistent computers cannot be deleted here");
  }
}
