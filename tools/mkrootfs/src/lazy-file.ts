import { createHash } from "node:crypto";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";

export function registerManifestLazyFile(
  fs: VfsImageFilesystem,
  file: { path: string; mode: number; uid?: number; gid?: number },
  reference: { url: string; size: number; sha256?: string },
): void {
  fs.registerLazyFile(file.path, reference.url, reference.size, file.mode, reference.sha256);
  if (file.uid || file.gid) {
    fs.chown(file.path, file.uid ?? 0, file.gid ?? 0);
    fs.chmod(file.path, file.mode);
  }
}

export function lazyFileReference(url: string, bytes: Uint8Array) {
  return { url, size: bytes.byteLength, sha256: createHash("sha256").update(bytes).digest("hex") };
}
