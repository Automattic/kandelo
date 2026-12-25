import { vi } from "vitest";

/** Exports of a kernel double whose exec request 5, by an exec or for a spawn
 * child, finds target 31: a program that can run and holds `program`. */
export function preparedExecExports(
  memory: WebAssembly.Memory,
  program: Uint8Array,
  argv: readonly Uint8Array[] = [],
  envp: readonly Uint8Array[] = [],
) {
  const entries = [argv, envp];
  return {
    kernel_exec_request_begin: vi.fn(() => 5),
    kernel_exec_request_of_spawn: vi.fn(() => 5),
    kernel_exec_request_resolve: vi.fn(() => 31),
    kernel_exec_request_read: vi.fn((
      _pid: number, _request: number, kind: number, index: number, out: number,
    ) => {
      const entry = entries[kind]?.[index];
      if (entry === undefined) return -22;
      new Uint8Array(memory.buffer).set(entry, out);
      return entry.byteLength;
    }),
    kernel_exec_request_end: vi.fn(() => 0),
    kernel_exec_target_size: vi.fn(() => BigInt(program.byteLength)),
    kernel_exec_target_read: vi.fn((
      _pid: number, _target: number, offset: bigint, out: number, capacity: number,
    ) => {
      const bytes = program.subarray(Number(offset), Number(offset) + capacity);
      new Uint8Array(memory.buffer).set(bytes, out);
      return bytes.byteLength;
    }),
    kernel_exec_target_layout: vi.fn((
      _pid: number, _target: number, maximumPages: number, _threads: number, out: number,
    ) => {
      // Pointer width, initial pages, maximum pages, main channel.
      new BigUint64Array(memory.buffer, out, 4).set([4n, 32n, BigInt(maximumPages), 0x1e0000n]);
      return 0;
    }),
    kernel_exec_target_cancel: vi.fn(() => 0),
    // The kernel's launch decisions: no memory group, the ordinary backend.
    kernel_memory_group_launch_target: vi.fn(() => 0n),
    kernel_exec_target_backend: vi.fn(() => 0),
  };
}
