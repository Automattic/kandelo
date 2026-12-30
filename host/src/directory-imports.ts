/**
 * The kernel's imports that find and change names in directories of the host.
 *
 * The kernel resolves mounts, `..` and symbolic links itself. It asks for one
 * plain name in a directory whose handle it has from the host; "." is the
 * directory. Only what a symbolic link says is stored as it is.
 *
 * A host without such directories is never asked. The kernel Worker uses these
 * for calls that it serves, and a program's Worker for those that it runs
 * itself (direct/host-lookup-imports.ts).
 */
import { ERRNO, STRUCT_SIZE_WASM_STAT } from "./generated/abi";
import { encodeComponentWalk, encodeWasmStat, negErrno } from "./host-file-records";
import type { HostFiles, StatResult } from "./types";

const { EFAULT } = ERRNO;

/** Kernel memory that an import was lent, one checked range at a time. */
export interface LentKernelMemory<Pointer> {
  /** A copy of the range, or undefined if the memory does not have it. */
  read(pointer: Pointer, length: number): Uint8Array | undefined;
  /** Copy `bytes` to `pointer`, or return false and write nothing. */
  write(pointer: Pointer, bytes: Uint8Array): boolean;
}

type Directories = Pick<HostFiles,
  "fstatat" | "lstatComponents" | "readlinkat" | "mkdirat" | "unlinkat" | "renameat" | "linkat" | "symlinkat"
  | "fchmodat" | "utimensatAt">;

/**
 * Answers `use` with the name at `pointer`, or the errno it failed with.
 * Nothing may be thrown into the kernel: it holds its lock.
 */
export function nameReader<Pointer>(kernel: LentKernelMemory<Pointer>) {
  // Otherwise it leaves out a U+FEFF at the start of a name.
  const decoder = new TextDecoder("utf-8", { ignoreBOM: true });
  return (pointer: Pointer, length: number, use: (name: string) => number): number => {
    try {
      const name = kernel.read(pointer, length);
      return name === undefined ? -EFAULT : use(decoder.decode(name));
    } catch (error) {
      return negErrno(error);
    }
  };
}

/** Gives the kernel the status of a file. Returns 0 or an errno. */
export function statWriter<Pointer>(kernel: LentKernelMemory<Pointer>) {
  const bytes = new Uint8Array(STRUCT_SIZE_WASM_STAT);
  const view = new DataView(bytes.buffer);
  return (to: Pointer, stat: StatResult): number => {
    encodeWasmStat(view, stat);
    return kernel.write(to, bytes) ? 0 : -EFAULT;
  };
}

export function directoryImports<Pointer>(kernel: LentKernelMemory<Pointer>, directories: Directories) {
  const withName = nameReader(kernel), writeStat = statWriter(kernel);
  const encoder = new TextEncoder();
  const withTwo = (
    first: Pointer, firstLength: number, second: Pointer, secondLength: number,
    change: (first: string, second: string) => void,
  ): number => withName(first, firstLength, (one) => withName(second, secondLength, (two) => (change(one, two), 0)));
  return {
    host_fstatat: (dir: bigint, name: Pointer, nameLength: number, flags: number, stat: Pointer): number =>
      withName(name, nameLength, (entry) => writeStat(stat, directories.fstatat(Number(dir), entry, flags))),
    /** The one import that takes several names: plain ones, joined by `/`. */
    host_lstat_components: (
      dir: bigint, names: Pointer, namesLength: number, stats: Pointer, statsLength: number, outcome: Pointer,
    ): number => withName(names, namesLength, (joined) => {
      const capacity = Math.floor(statsLength / STRUCT_SIZE_WASM_STAT);
      const walk = directories.lstatComponents(Number(dir), joined.split("/").slice(0, capacity));
      const found = encodeComponentWalk(walk, capacity);
      return kernel.write(stats, found.stats) && kernel.write(outcome, found.outcome) ? found.count : -EFAULT;
    }),
    host_readlinkat: (dir: bigint, name: Pointer, nameLength: number, target: Pointer, targetLength: number): number =>
      withName(name, nameLength, (entry) => {
        const bytes = encoder.encode(directories.readlinkat(Number(dir), entry)).subarray(0, targetLength);
        return kernel.write(target, bytes) ? bytes.length : -EFAULT;
      }),
    host_mkdirat: (dir: bigint, name: Pointer, nameLength: number, mode: number): number =>
      withName(name, nameLength, (entry) => (directories.mkdirat(Number(dir), entry, mode), 0)),
    host_unlinkat: (dir: bigint, name: Pointer, nameLength: number, flags: number): number =>
      withName(name, nameLength, (entry) => (directories.unlinkat(Number(dir), entry, flags), 0)),
    host_renameat: (
      oldDir: bigint, oldName: Pointer, oldLength: number, newDir: bigint, newName: Pointer, newLength: number,
    ): number => withTwo(oldName, oldLength, newName, newLength, (from, to) =>
      directories.renameat(Number(oldDir), from, Number(newDir), to)),
    host_linkat: (
      oldDir: bigint, oldName: Pointer, oldLength: number, newDir: bigint, newName: Pointer, newLength: number,
      _flags: number,
    ): number => withTwo(oldName, oldLength, newName, newLength, (from, to) =>
      directories.linkat(Number(oldDir), from, Number(newDir), to)),
    host_symlinkat: (target: Pointer, targetLength: number, dir: bigint, name: Pointer, nameLength: number): number =>
      withTwo(target, targetLength, name, nameLength, (text, entry) =>
        directories.symlinkat(text, Number(dir), entry)),
    /** 0 if the native file system recorded the time of the change, else 1. */
    host_fchmodat: (dir: bigint, name: Pointer, nameLength: number, mode: number): number =>
      withName(name, nameLength, (entry) => directories.fchmodat(Number(dir), entry, mode) ? 0 : 1),
    host_utimensat: (
      dir: bigint, name: Pointer, nameLength: number,
      atimeSec: bigint, atimeNsec: bigint, mtimeSec: bigint, mtimeNsec: bigint, flags: number,
    ): number => withName(name, nameLength, (entry) => (directories.utimensatAt(
      Number(dir), entry, Number(atimeSec), Number(atimeNsec), Number(mtimeSec), Number(mtimeNsec), flags), 0)),
  };
}
