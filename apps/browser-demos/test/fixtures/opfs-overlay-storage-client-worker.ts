import { opfsDiskDirectory, OpfsOverlayStorageFile } from "../../../../host/src/vfs/overlay-storage";

function ignoreFailure(action: () => void): void {
  try {
    action();
  } catch {
    return;
  }
}

self.onmessage = async (event: MessageEvent<{ name: string; mode: "write" | "verify" }>) => {
  const { name, mode } = event.data;
  const remove = () => opfsDiskDirectory(name).remove("g0.volume");
  let storage: OpfsOverlayStorageFile | null = null;
  try {
    storage = (await OpfsOverlayStorageFile.openEntry(name, "g0.volume", true))!;
    if (mode === "write") {
      storage.writeAllAt(0, Uint8Array.of(1, 2, 3, 4));
      storage.writeAllAt(8192, Uint8Array.of(5, 6, 7));
      storage.flush();
      storage.close();
      self.postMessage({ type: "written" });
      return;
    }
    const size = storage.len();
    const files = opfsDiskDirectory(name);
    const room = [await files.hasRoom(storage, 1 << 20), await files.hasRoom(storage, 2 ** 50)];
    const sizeAfterwards = storage.len();
    const header = new Uint8Array(4);
    const tail = new Uint8Array(3);
    storage.readExactAt(0, header);
    storage.readExactAt(8192, tail);
    storage.truncate(4);
    storage.flush();
    storage.close();
    storage = (await OpfsOverlayStorageFile.openEntry(name, "g0.volume", true))!;
    const truncatedSize = storage.len();
    storage.close();
    storage = null;
    await remove();
    self.postMessage({ type: "result", size, room, sizeAfterwards, truncatedSize, header: [...header], tail: [...tail] });
  } catch (error) {
    const opened = storage;
    if (opened !== null) ignoreFailure(() => opened.close());
    await remove().catch(() => {});
    self.postMessage({
      type: "error",
      error: error instanceof Error ? error.message : String(error),
    });
  } finally {
    self.close();
  }
};
