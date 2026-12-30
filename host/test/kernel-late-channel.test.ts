import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { resolveBinary } from "../src/shared/binary-resolver";
import { readImportedMemoryLimits } from "../src/shared/constants";
import { detectPtrWidth } from "./support/pointer-width";
import {
  ABI_SYSCALLS,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_ERRNO,
  CH_RETURN,
  CH_SYSCALL,
  CH_TOTAL_SIZE,
  HOST_PROCESS_FAILURES,
} from "../src/generated/abi";

const ESRCH = 3;

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
}

async function instantiateKernelOnly(
  bytes: Uint8Array,
  imports: Record<string, unknown> = {},
): Promise<WebAssembly.Instance> {
  const ptrWidth = detectPtrWidth(toArrayBuffer(bytes));
  // Match host/src/kernel/instance.ts: start at the kernel Wasm's declared minimum.
  const initial = readImportedMemoryLimits(toArrayBuffer(bytes))!.minimum;
  const memory = ptrWidth === 8
    ? new WebAssembly.Memory({
        initial: BigInt(initial),
        maximum: 16384n,
        shared: true,
        address: "i64",
      } as unknown as WebAssembly.MemoryDescriptor)
    : new WebAssembly.Memory({
        initial,
        maximum: 16384,
        shared: true,
      });
  const module = await WebAssembly.compile(bytes as BufferSource);
  const importObject: WebAssembly.Imports = { env: { memory, ...imports } };
  const envImports = importObject.env as Record<string, unknown>;
  for (const imp of WebAssembly.Module.imports(module)) {
    if (imp.module !== "env" || imp.name === "memory") continue;
    envImports[imp.name] ??=
      imp.kind === "function"
        ? (..._args: unknown[]) => 0
        : imp.kind === "global"
          ? new WebAssembly.Global({ value: "i32", mutable: true }, 0)
          : undefined;
  }
  return await WebAssembly.instantiate(module, importObject);
}

describe("kernel_handle_channel", () => {
  it("returns ESRCH instead of trapping for a late syscall from a reaped process", async () => {
    const instance = await instantiateKernelOnly(readFileSync(resolveBinary("kernel.wasm")));
    const memory = instance.exports.memory as WebAssembly.Memory;
    const allocScratch = instance.exports.kernel_alloc_scratch as (size: number) => number;
    const createProcess = instance.exports.kernel_create_process as () => number;
    const removeProcess = instance.exports.kernel_remove_process as (pid: number) => number;
    const handleChannel = instance.exports.kernel_handle_channel as (
      offset: number,
      capacity: number,
      pid: number,
      retryToken: bigint,
    ) => number;

    const pid = createProcess();
    const channelOffset = allocScratch(CH_TOTAL_SIZE);
    const channel = new Uint8Array(memory.buffer, channelOffset, CH_TOTAL_SIZE);
    channel.fill(0);
    const view = new DataView(memory.buffer, channelOffset, CH_TOTAL_SIZE);

    expect(pid).toBeGreaterThan(0);
    expect(removeProcess(pid)).toBe(0);

    channel.fill(0);
    view.setUint32(CH_SYSCALL, ABI_SYSCALLS.Mmap, true);
    view.setBigInt64(CH_ARGS + CH_ARG_SIZE * 0, 0n, true);
    view.setBigInt64(CH_ARGS + CH_ARG_SIZE * 1, 4096n, true);
    view.setBigInt64(CH_ARGS + CH_ARG_SIZE * 2, 0n, true);
    view.setBigInt64(CH_ARGS + CH_ARG_SIZE * 3, 0x22n, true);
    view.setBigInt64(CH_ARGS + CH_ARG_SIZE * 4, -1n, true);
    view.setBigInt64(CH_ARGS + CH_ARG_SIZE * 5, 0n, true);

    expect(handleChannel(channelOffset, CH_TOTAL_SIZE, pid, 0n)).toBe(
      -ESRCH,
    );
    expect(view.getBigInt64(CH_RETURN, true)).toBe(-1n);
    expect(view.getUint32(CH_ERRNO, true)).toBe(ESRCH);
  });
});
