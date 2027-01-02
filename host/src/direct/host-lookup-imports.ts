// Host directories of an in-thread kernel: the kernel's host_* imports that
// find and change names in them and use files there, served in the process
// Worker.
//
// WHY here and not on the channel: a stat or a read of a host file is a few
// microseconds of work, and the round trip to the kernel Worker costs many
// times that. Programs do both all the time: a compiler tries every include
// directory, and each Homebrew command loads 500 files.
//
// WHY JavaScript: only the host can reach the native file system, and Node
// offers it to every Worker of its process (Implementation Language
// Contract). The kernel still owns the path: it asks for one plain name in a
// directory it holds, or a run of names with no symlink between them.
//
// A handle made here for a directory on the way to a name stays here: the
// kernel closes it before its syscall ends (`HostIO::host_open_step`). A
// file's handle comes from the table that all Workers share
// (vfs/host-file-table.ts), since the file outlives the call.

import * as fs from "node:fs";
import { hostFilePositionForNodeRead, hostFilePositionToSafeNumber } from "../program/file-offset";
import { directoryImports, nameReader, statWriter, type LentKernelMemory } from "../program/directory-imports";
import { ERRNO, OPEN_FLAGS } from "../generated/abi";
import { negErrno } from "../program/host-file-records";
import { setNativeTimes } from "../platform/native-metadata";
import type { StatResult } from "../shared/types";
import { HostFileTable, type OpenHostFile } from "../vfs/host-file-table";
import { HostChanges } from "../vfs/host-changes";
import { hostError, type HostMountRoot } from "../vfs/host-lookups";
import type { HostLookupImports } from "./direct-kernel-instance";

/** ENOSYS: the kernel Worker must do it; nothing was done here. */
const { EFAULT, EINVAL, ENOSYS, EOVERFLOW } = ERRNO;
/** The first handle made here: far above any the kernel Worker gives out. */
const FIRST_HANDLE = 2 ** 40;

class ProgramDirectories extends HostChanges {
  constructor(private readonly roots: readonly HostMountRoot[]) {
    super(FIRST_HANDLE, roots);
  }

  /** Open an entry as a file, or create it. Returns its handle. */
  openShared(files: HostFileTable, directory: number, name: string, flags: number, mode: number): number {
    // Before the open, which may create the file.
    if (files.room === undefined) return -ENOSYS;
    const { mount } = this.directory(directory);
    const { fd } = this.openFile(directory, name, flags, mode);
    const handle = files.add(fd, this.roots.findIndex((root) => root.mount === mount), true);
    if (handle !== undefined) return handle;
    fs.closeSync(fd);
    throw hostError("EMFILE", "the descriptor's number is too high");
  }

  fchmod({ fd, mount }: OpenHostFile, mode: number): boolean {
    return this.changeFileMode(this.roots[mount]!.mount, fd, mode);
  }

  fstat({ fd, mount }: OpenHostFile): StatResult {
    return this.report(this.roots[mount]!.mount, fs.fstatSync(fd, { bigint: true }));
  }
}

function position(low: number, high: number): bigint {
  return (BigInt(high | 0) << 32n) | BigInt(low >>> 0);
}

export function hostLookupImports(
  kernel: LentKernelMemory<number>,
  roots: readonly HostMountRoot[],
  openFiles?: SharedArrayBuffer,
): HostLookupImports {
  const directories = new ProgramDirectories(roots);
  const files = openFiles && new HostFileTable(openFiles);
  /** Reads go through it: it is not shared memory, which some file systems' reads refuse. */
  let staging = new Uint8Array(0);
  const withName = nameReader(kernel), writeStat = statWriter(kernel);
  /**
   * What `use` returns for an open file, or the errno it failed with. The
   * kernel Worker serves the files that the table lacks.
   */
  const withFile = (handle: bigint, use: (file: OpenHostFile) => number): number => {
    const file = files?.get(Number(handle));
    if (file === undefined) return -ENOSYS;
    try {
      return use(file);
    } catch (error) {
      return negErrno(error);
    }
  };
  return {
    ...directoryImports(kernel, directories),
    host_openat: (dir, name, nameLength, flags, mode) => BigInt(withName(name, nameLength, (entry) => {
      if ((flags & OPEN_FLAGS.O_DIRECTORY) !== 0) return directories.openDirectory(Number(dir), entry);
      if (files === undefined) return -ENOSYS;
      return directories.openShared(files, Number(dir), entry, flags, mode);
    })),
    host_close: (handle) => {
      try {
        if (files?.get(Number(handle)) === undefined) return directories.close(Number(handle));
        const fd = files.close(Number(handle));
        if (fd !== undefined) fs.closeSync(fd);
        return 0;
      } catch (error) {
        return negErrno(error);
      }
    },
    host_pread: (handle, buffer, length, offsetLow, offsetHigh) => withFile(handle, ({ fd }) => {
      if (staging.length < length) staging = new Uint8Array(Math.max(length, 64 * 1024));
      const count = fs.readSync(fd, staging, 0, length, hostFilePositionForNodeRead(position(offsetLow, offsetHigh), length));
      return kernel.write(buffer, staging.subarray(0, count)) ? count : -EFAULT;
    }),
    host_pwrite: (handle, buffer, length, offsetLow, offsetHigh) => withFile(handle, ({ fd }) => {
      const bytes = kernel.read(buffer, length);
      return bytes === undefined ? -EFAULT
        : fs.writeSync(fd, bytes, 0, length, hostFilePositionToSafeNumber(position(offsetLow, offsetHigh)));
    }),
    host_fstat: (handle, stat) => withFile(handle, (file) => writeStat(stat, directories.fstat(file))),
    host_fchmod: (handle, mode) => withFile(handle, (file) => directories.fchmod(file, mode) ? 0 : 1),
    host_futimens: (handle, atimeSec, atimeNsec, mtimeSec, mtimeNsec) => withFile(handle, ({ fd }) =>
      (setNativeTimes(fd, Number(atimeSec), Number(atimeNsec), Number(mtimeSec), Number(mtimeNsec)), 0)),
    host_ftruncate: (handle, length) => withFile(handle, ({ fd }) => {
      if (length < 0n) return -EINVAL;
      if (length > BigInt(Number.MAX_SAFE_INTEGER)) return -EOVERFLOW;
      return fs.ftruncateSync(fd, Number(length)), 0;
    }),
  };
}
