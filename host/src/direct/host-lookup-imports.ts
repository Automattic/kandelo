// Host lookups of an in-thread kernel: the kernel's host_* imports that find
// names in host directories, served in the process Worker.
//
// WHY here and not on the channel: a stat of a host file is a few
// microseconds of work, and the round trip to the kernel Worker costs many
// times that. Programs look names up all the time: a compiler tries every
// include directory, and Homebrew resolves each path it touches.
//
// WHY JavaScript: only the host can reach the native file system, and Node
// offers it to every Worker of its process (Implementation Language
// Contract). The kernel still owns the path: it asks for one plain name in a
// directory it holds, or a run of names with no symlink between them.
//
// The handles made here are for directories on the way to a name. The kernel
// closes each before its syscall ends (`HostIO::host_open_step`), so none
// reaches kernel state, where the kernel Worker would look for it.

import { STRUCT_SIZE_WASM_STAT } from "../generated/abi";
import { encodeComponentWalk, encodeWasmStat, negErrno } from "../host-file-records";
import { HostLookups, type HostMountRoot } from "../vfs/host-lookups";
import type { HostLookupImports, LentKernelMemory } from "./direct-kernel-instance";

const EFAULT = -14;
/** The first handle made here: far above any the kernel Worker gives out. */
const FIRST_HANDLE = 2 ** 40;

export function hostLookupImports(kernel: LentKernelMemory, roots: readonly HostMountRoot[]): HostLookupImports {
  const lookups = new HostLookups(FIRST_HANDLE, roots);
  const decoder = new TextDecoder();
  const encoder = new TextEncoder();
  const statBytes = new Uint8Array(STRUCT_SIZE_WASM_STAT);
  const statView = new DataView(statBytes.buffer);
  /**
   * What `look` returns for the name at `pointer`, or the errno it failed
   * with. Nothing may be thrown into the kernel: it holds its lock.
   */
  const lookUp = (pointer: number, length: number, look: (name: string) => number): number => {
    try {
      const name = kernel.read(pointer, length);
      return name === undefined ? EFAULT : look(decoder.decode(name));
    } catch (error) {
      return negErrno(error);
    }
  };
  return {
    // In this thread the kernel opens only directories on the way to a name.
    host_openat: (dir, name, nameLength) =>
      BigInt(lookUp(name, nameLength, (entry) => lookups.openDirectory(Number(dir), entry))),
    host_close: (handle) => {
      try {
        return lookups.close(Number(handle));
      } catch (error) {
        return negErrno(error);
      }
    },
    host_fstatat: (dir, name, nameLength, flags, stat) => lookUp(name, nameLength, (entry) => {
      encodeWasmStat(statView, lookups.fstatat(Number(dir), entry, flags));
      return kernel.write(stat, statBytes) ? 0 : EFAULT;
    }),
    host_lstat_components: (dir, names, namesLength, stats, statsLength, outcome) =>
      lookUp(names, namesLength, (joined) => {
        const capacity = Math.floor(statsLength / STRUCT_SIZE_WASM_STAT);
        const walk = lookups.lstatComponents(Number(dir), joined.split("/").slice(0, capacity));
        const found = encodeComponentWalk(walk, capacity);
        return kernel.write(stats, found.stats) && kernel.write(outcome, found.outcome) ? found.count : EFAULT;
      }),
    host_readlinkat: (dir, name, nameLength, target, targetLength) => lookUp(name, nameLength, (entry) => {
      const bytes = encoder.encode(lookups.readlinkat(Number(dir), entry)).subarray(0, targetLength);
      return kernel.write(target, bytes) ? bytes.length : EFAULT;
    }),
  };
}
