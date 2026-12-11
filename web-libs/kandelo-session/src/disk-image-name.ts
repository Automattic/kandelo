export const KANDELO_DISK_EXTENSION = ".kandelo-disk";
export const DISK_IMAGE_EXTENSIONS = [KANDELO_DISK_EXTENSION, ".vfs.zst", ".vfs"] as const;

function diskImageExtension(name: string): string | undefined {
  const lower = name.toLowerCase();
  return DISK_IMAGE_EXTENSIONS.find(extension => lower.endsWith(extension));
}

export function isDiskImageFilename(name: string): boolean {
  return diskImageExtension(name) !== undefined;
}

export function stripDiskImageExtension(name: string): string {
  const extension = diskImageExtension(name);
  return extension === undefined ? name : name.slice(0, -extension.length);
}
