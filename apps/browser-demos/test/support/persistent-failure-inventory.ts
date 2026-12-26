import type { Page } from "../../playwright-test";

export function planPersistentFailureCapture(
  files: readonly { name: string; size: number }[],
  maximumBytes = 1024 * 1024 * 1024,
) {
  if (!Number.isSafeInteger(maximumBytes) || maximumBytes < 0) {
    throw new Error("failure capture requires a nonnegative safe byte limit");
  }
  let remainingBytes = maximumBytes;
  const selected: { name: string; size: number }[] = [];
  const omitted: { name: string; size: number; reason: string }[] = [];
  for (const file of files) {
    if (!Number.isSafeInteger(file.size) || file.size < 0) {
      throw new Error("failure capture requires nonnegative safe file sizes");
    }
    if (!/\.(?:volume(?:-seal|-redo)?|json|vfs|activation[01])$/.test(file.name)) {
      omitted.push({ ...file, reason: "unsupported capture filename" });
    } else if (file.size > remainingBytes) {
      omitted.push({ ...file, reason: "capture byte limit" });
    } else {
      selected.push(file);
      remainingBytes -= file.size;
    }
  }
  return { selected, omitted, maximumBytes, plannedBytes: maximumBytes - remainingBytes };
}

export async function persistentFailureInventory(page: Page, prefix: string) {
  if (!/^wordpress-workload-[a-zA-Z0-9_-]+$/.test(prefix)) {
    throw new Error("failure capture requires its owned workload computer");
  }
  return page.evaluate(async (prefix) => {
    const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay");
    const files: { name: string; size: number; modified: number }[] = [];
    for await (const [name, entry] of directory.entries()) {
      if (entry.kind !== "file") continue;
      if (!name.startsWith(`${prefix}.`)) continue;
      if (files.length >= 256) throw new Error("owned failure inventory exceeds 256 files");
      const file = await (entry as FileSystemFileHandle).getFile();
      files.push({ name, size: file.size, modified: file.lastModified });
    }
    return { files: files.sort((left, right) => left.size - right.size) };
  }, prefix);
}
