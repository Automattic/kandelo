import { ensureDir, writeVfsBinary } from "../../../images/vfs/lib/image-helpers";
import type { VfsImageFilesystem } from "../../../images/vfs/lib/vfs-image-filesystem";
import { extractZipEntry, parseZipCentralDirectory } from "../../../images/vfs/lib/zip";

function exists(fs: VfsImageFilesystem, path: string): boolean {
  try {
    fs.lstat(path);
    return true;
  } catch {
    return false;
  }
}

/**
 * Expand a ZIP rooted at /usr into `fs`, resident. Directories may be shared
 * between archives; a file may not replace one already in the image.
 */
export function expandArchiveUnderUsr(fs: VfsImageFilesystem, zip: Uint8Array, label: string): void {
  const prefix = "/usr/";
  const entries = parseZipCentralDirectory(zip);

  // Directories first, so every member's parent exists before it is written.
  const ordered = [...entries].sort((a, b) =>
    Number(b.isDirectory) - Number(a.isDirectory) || a.fileName.localeCompare(b.fileName)
  );
  for (const entry of ordered) {
    const relative = entry.fileName.replace(/\/$/, "");
    if (relative === "" || relative.split("/").some((part) => part === ".." || part === ".")) {
      throw new Error(`${label} entry escapes ${prefix}: ${entry.fileName}`);
    }
    const path = `${prefix}${relative}`;
    const parent = path.slice(0, path.lastIndexOf("/"));
    for (let at = parent.indexOf("/", 1); at !== -1; at = parent.indexOf("/", at + 1)) {
      ensureDir(fs, parent.slice(0, at));
    }
    ensureDir(fs, parent);

    if (entry.isDirectory) {
      ensureDir(fs, path, entry.mode & 0o7777);
      fs.chmod(path, entry.mode & 0o7777);
      continue;
    }
    // A base file and a toolchain file at one path would leave the image
    // ambiguous about which bytes a tool runs; refuse rather than overwrite.
    if (exists(fs, path)) {
      throw new Error(`${label} would replace ${path}, which the image already provides`);
    }
    const bytes = extractZipEntry(zip, entry);
    if (entry.isSymlink) {
      fs.symlink(new TextDecoder("utf-8", { fatal: true }).decode(bytes), path);
      continue;
    }
    writeVfsBinary(fs, path, bytes, entry.mode & 0o7777);
    fs.chmod(path, entry.mode & 0o7777);
  }
}
