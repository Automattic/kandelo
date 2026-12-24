import { FILE_MODES, OPEN_FLAGS } from "../../../../../host/src/generated/abi";
import type { KandeloImageFs } from "../../../../../images/vfs/lib/kandelo-image-fs";
import type { BrowserKernel } from "../../../../../host/src/browser-kernel-host";

/** How one file or directory must be after the page's changes to an image. */
export interface DiskEdit {
  path: string;
  mode: number;
  uid: number;
  gid: number;
  /** A file's contents. A directory has none. */
  bytes?: Uint8Array;
}

/**
 * Watch the changes that the page makes to an image, so that the same changes
 * can be made to a new computer's disk, which is that image.
 *
 * WHY: the changes are written once, against an image in memory, and look at
 * what the image contains. The kernel owns the disk itself.
 */
export function recordDiskEdits(image: KandeloImageFs): { image: KandeloImageFs; edits(): DiskEdit[] } {
  const paths = new Set<string>();
  const unlessSame = (path: string, change: () => void) => {
    const before = image.stat(path);
    change();
    const after = image.stat(path);
    if (before.mode !== after.mode || before.uid !== after.uid || before.gid !== after.gid) paths.add(path);
  };
  const recorded: Partial<KandeloImageFs> = {
    open(path, flags = 0, mode) {
      const handle = image.open(path, flags, mode);
      if ((flags & (OPEN_FLAGS.O_WRONLY | OPEN_FLAGS.O_RDWR)) !== 0) paths.add(path);
      return handle;
    },
    mkdir(path, ...rest) { image.mkdir(path, ...rest); paths.add(path); },
    chmod(path, mode) { unlessSame(path, () => image.chmod(path, mode)); },
    chown(path, ...rest) {
      if ((image.stat(path).mode & FILE_MODES.S_IFMT) !== FILE_MODES.S_IFDIR) {
        throw new Error(`A new disk's changes cannot give ${path} an owner`);
      }
      unlessSame(path, () => image.chown(path, ...rest));
    },
  };
  // Any other way to change the image would go unseen.
  const refused = new Set<PropertyKey>(["symlink", "symlinkWithOwner", "link", "unlink", "writeFile", "writeFileChunk",
    "createFileWithOwner", "mkdirWithOwner", "ensureDirRecursive", "registerLazyFile", "registerLazyArchive",
    "registerLazyZstdFile", "registerArchiveMember", "setImageMetadata", "loadImage", "reset",
  ] satisfies (keyof KandeloImageFs)[]);
  return {
    image: new Proxy(image, {
      get(target, name) {
        if (Object.hasOwn(recorded, name)) return recorded[name as keyof typeof recorded];
        if (refused.has(name)) {
          return () => { throw new Error(`A new disk's changes cannot be recorded through ${String(name)}`); };
        }
        const value: unknown = Reflect.get(target, name, target);
        return typeof value === "function" ? value.bind(target) : value;
      },
    }),
    // In path order, so a directory comes before what is in it.
    edits: () => [...paths].sort().map(path => {
      const { mode, uid, gid } = image.stat(path);
      const type = mode & FILE_MODES.S_IFMT;
      if (type === FILE_MODES.S_IFDIR) return { path, mode: mode & 0o7777, uid, gid };
      if (type !== FILE_MODES.S_IFREG) throw new Error(`A new disk's changes cannot include ${path}`);
      return { path, mode: mode & 0o7777, uid, gid, bytes: image.readFile(path).slice() };
    }),
  };
}

/** Make a computer's disk match. Doing it twice gives the same files. */
export async function applyDiskEdits(
  kernel: Pick<BrowserKernel, "prepareVfsDirectory" | "writeFileToVfs">, edits: readonly DiskEdit[],
): Promise<void> {
  for (const edit of edits) {
    if (edit.bytes === undefined) await kernel.prepareVfsDirectory(edit.path, edit.mode, edit.uid, edit.gid);
    // The kernel keeps the owner of a file that is there and gives a new one to root.
    else await kernel.writeFileToVfs(edit.path, edit.bytes, edit.mode);
  }
}
