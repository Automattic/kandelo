import { afterAll, beforeAll, describe, expect, it } from "vitest";
import * as G from "../src/generated/program-extensions";
import { instantiateGuestBridge, type DirectGroupMemory } from "../src/direct/direct-kernel-instance";
import { DIRECT_DONE, DIRECT_EXITED, DIRECT_FALLBACK, CH_STATUS, CH_SYSCALL, ABI_SYSCALLS } from "../src/generated/abi";
import { memoryGroupAccess } from "../src/program/memory-group-notification";
import { MemoryGroupImportGuard } from "../src/program/memory-group-import-guard";
import { trapProcessWorker } from "../src/program/process-trap";
import { isSyscallSubmitModuleExport, syscallSubmitImports } from "../src/program/syscall-submit";
import { groupMemoryLayout } from "./support/group-memory-layout";

const PAGE = 65536, PID = 41;
const EFAULT = -14, EINVAL = -22;
const receipt = { group: 3, pid: PID, tid: PID, serial: 0x1_0000_0007n, generation: 0x2_0000_0009n };

type Proc = (pid: number, address: bigint, a: number, b: number) => number;

/** Guest pages 0-4: two scattered read-write pages, one read-only, one
 * write-only, and one that is not mapped. Pages 5 and 6 are contiguous. */
function fixture() {
  const group = groupMemoryLayout({ receipt, initialPages: 7 });
  const { root, replica, maximumVirtualPages } = group.launch.expectation;
  const words = new Uint32Array(group.memory.buffer);
  const entry = (root + G.MEMORY_GROUP_ROOT_HEADER_BYTES) / 4;
  [20 * PAGE | 3, 9 * PAGE | 3, 12 * PAGE | 1, 14 * PAGE | 2, 0, 16 * PAGE | 3, 17 * PAGE | 3]
    .forEach((pte, page) => { words[entry + page] = pte; });
  const guest: DirectGroupMemory = {
    memory: group.memory, root, replica, maximumPages: maximumVirtualPages,
    serial: receipt.serial, generation: receipt.generation, access: memoryGroupAccess(group.memory),
  };
  const kernel = new WebAssembly.Memory({ initial: 4, maximum: 16384, shared: true });
  const bridge = instantiateGuestBridge(kernel, 0, PID, guest) as unknown as {
    host_proc_read_bytes: Proc; host_proc_write_bytes: Proc; host_proc_validate_range: Proc;
  };
  return { ...group, guest, words, replica, kernel, kernelBytes: new Uint8Array(kernel.buffer),
    groupBytes: new Uint8Array(group.memory.buffer), bridge };
}

/** A JavaScript operation's result in the bridge's terms. */
function errno(operation: () => void): number {
  try { operation(); return 0; } catch { return EFAULT; }
}

// Safari before 27.3 runs the second (host/src/direct/script-bridge.ts).
describe.each(["Wasm", "JavaScript"])("the grouped in-thread copy bridge in %s", (language) => {
  beforeAll(() => { if (language === "JavaScript") process.env.KANDELO_TEST_NO_MULTI_MEMORY = "1"; });
  afterAll(() => { delete process.env.KANDELO_TEST_NO_MULTI_MEMORY; });

  it("allows and refuses exactly what the kernel Worker's address space does", () => {
    const { bridge, source, kernelBytes } = fixture();
    const addresses = [0, 1, PAGE - 1, PAGE, 2 * PAGE - 3, 2 * PAGE, 3 * PAGE - 1, 3 * PAGE, 4 * PAGE - 1, 4 * PAGE,
      5 * PAGE, 6 * PAGE - 5, 7 * PAGE - 1, 7 * PAGE, 7 * PAGE + 1, 0xffff_fffe];
    const lengths = [0, 1, 2, 72, PAGE - 1, PAGE, PAGE + 1, 2 * PAGE];
    const outcomes = new Set<number>();
    for (const address of addresses) for (const length of lengths) {
      const at = `address ${address} length ${length}`;
      const readable = errno(() => source.checkAccessRange(address, length, "read"));
      const writable = errno(() => source.checkAccessRange(address, length, "write"));
      outcomes.add(readable).add(writable);
      expect(bridge.host_proc_validate_range(PID, BigInt(address), length, 1), at).toBe(readable);
      expect(bridge.host_proc_validate_range(PID, BigInt(address), length, 2), at).toBe(writable);
      expect(bridge.host_proc_read_bytes(PID, BigInt(address), 64, length), at).toBe(readable);
      if (readable === 0) {
        const wanted = source.readBytes(address, length);
        expect(Buffer.compare(kernelBytes.slice(64, 64 + length), wanted), at).toBe(0);
      }
      expect(bridge.host_proc_write_bytes(PID, BigInt(address), 64, length), at).toBe(writable);
    }
    expect([...outcomes].sort()).toEqual([EFAULT, 0]);
  });

  it("copies across scattered pages in both directions", () => {
    const { bridge, source, kernelBytes } = fixture();
    const bytes = Uint8Array.from({ length: PAGE + 7 }, (_, i) => (i * 31 + 5) & 0xff);
    kernelBytes.set(bytes, 100);
    expect(bridge.host_proc_write_bytes(PID, BigInt(PAGE - 9), 100, PAGE - 4)).toBe(0);
    expect(Buffer.compare(source.readBytes(PAGE - 9, PAGE - 4), bytes.slice(0, PAGE - 4))).toBe(0);
    source.writeBytes(5 * PAGE + 3, bytes);
    kernelBytes.fill(0);
    expect(bridge.host_proc_read_bytes(PID, BigInt(5 * PAGE + 3), 11, bytes.length)).toBe(0);
    expect(Buffer.compare(kernelBytes.slice(11, 11 + bytes.length), bytes)).toBe(0);
    expect(kernelBytes[10]).toBe(0);
    expect(kernelBytes[11 + bytes.length]).toBe(0);
  });

  it("copies nothing when a later page refuses the transfer", () => {
    const { bridge, kernelBytes, groupBytes } = fixture();
    kernelBytes.fill(7);
    const before = groupBytes.slice();
    // Pages 0 and 1 are writable, page 2 is not; pages 1 and 2 are readable,
    // page 3 is not. The first span ends where the pages are scattered,
    // before the page that refuses.
    expect(bridge.host_proc_write_bytes(PID, BigInt(PAGE - 2), 0, PAGE + 4)).toBe(EFAULT);
    expect(bridge.host_proc_read_bytes(PID, BigInt(2 * PAGE - 2), 0, PAGE + 4)).toBe(EFAULT);
    expect(Buffer.compare(groupBytes, before)).toBe(0);
    expect(kernelBytes.every((byte) => byte === 7)).toBe(true);
  });

  it("answers EFAULT, without a trap, for a bad kernel range, pid or address", () => {
    const { bridge, kernelBytes } = fixture();
    const end = kernelBytes.length;
    for (const copy of [bridge.host_proc_read_bytes, bridge.host_proc_write_bytes]) {
      expect(copy(PID, 0n, end - 4, 4)).toBe(0);
      expect(copy(PID, 0n, end - 3, 4)).toBe(EFAULT);
      expect(copy(PID, 0n, -1, 4)).toBe(EFAULT);
      expect(copy(PID, 0n, 0, -1)).toBe(EFAULT);
      expect(copy(PID + 1, 0n, 0, 4)).toBe(EFAULT);
      expect(copy(PID, -1n, 0, 4)).toBe(EFAULT);
      expect(copy(PID, 0x1_0000_0000n, 0, 4)).toBe(EFAULT);
      expect(copy(PID, 0x1_0000_0000n, 0, 0)).toBe(EFAULT);
    }
    expect(bridge.host_proc_validate_range(PID + 1, 0n, 4, 1)).toBe(EFAULT);
    expect(bridge.host_proc_validate_range(PID, 0x1_0000_0000n, 0, 1)).toBe(EFAULT);
    for (const access of [0, 3, -1]) expect(bridge.host_proc_validate_range(PID, 0n, 4, access)).toBe(EINVAL);
  });

  it("refuses every copy once the kernel stops the replica or gives its block to another image", () => {
    const { bridge, words, replica } = fixture();
    const refused = (): void => {
      expect(bridge.host_proc_read_bytes(PID, 0n, 0, 4)).toBe(EFAULT);
      expect(bridge.host_proc_write_bytes(PID, 0n, 0, 4)).toBe(EFAULT);
      expect(bridge.host_proc_validate_range(PID, 0n, 4, 1)).toBe(EFAULT);
    };
    for (const offset of [G.MEMORY_GROUP_REPLICA_RUN, G.MEMORY_GROUP_REPLICA_SERIAL + 4,
      G.MEMORY_GROUP_REPLICA_GENERATION, G.MEMORY_GROUP_REPLICA_ROOT]) {
      const at = (replica + offset) / 4, value = words[at]!;
      words[at] = 0;
      refused();
      words[at] = value;
      expect(bridge.host_proc_read_bytes(PID, 0n, 0, 4)).toBe(0);
    }
  });

  it("refuses a page-table entry past the end of group memory", () => {
    const { bridge, words, guest } = fixture();
    words[(guest.root + G.MEMORY_GROUP_ROOT_HEADER_BYTES) / 4] = 32 * PAGE | 3;
    expect(bridge.host_proc_read_bytes(PID, 0n, 0, 4)).toBe(EFAULT);
    expect(bridge.host_proc_write_bytes(PID, 0n, 0, 4)).toBe(EFAULT);
  });
});

/** (module (type (func (param i32 i32))) (import "h" "f" (func (type 0)))
 *  (export "f" (func 0))): a Wasm function around a JavaScript one, since a
 *  table holds only Wasm functions. */
function wasmFunction(parameters: number[], results: number[], f: (...args: any[]) => unknown): WebAssembly.ExportValue {
  const type = [0x60, parameters.length, ...parameters, results.length, ...results];
  const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, type.length + 1, 1, ...type,
    2, 7, 1, 1, 104, 1, 102, 0, 0, 7, 5, 1, 1, 102, 0, 0]);
  return new WebAssembly.Instance(new WebAssembly.Module(bytes), { h: { f } }).exports.f!;
}
const I32 = 0x7f, I64 = 0x7e;
/** A module importing only kandelo.syscall-submit.v2's submit(i32, i32, i32) -> i32. */
function program(): WebAssembly.Module {
  const name = (text: string) => [text.length, ...new TextEncoder().encode(text)];
  const type = [1, 0x60, 3, I32, I32, I32, 1, I32];
  const imported = [1, ...name(G.SYSCALL_SUBMIT2_MODULE), ...name(G.SYSCALL_SUBMIT2_IMPORT), 0, 0];
  return new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0,
    1, type.length, ...type, 2, imported.length, ...imported]));
}

describe("the grouped in-thread submit", () => {
  const CHANNEL = 5 * PAGE + 128;
  function submitFixture(answer: number) {
    const f = fixture(), events: string[] = [], guard = new MemoryGroupImportGuard();
    guard.bindCheckpoint(() => { events.push("guard"); });
    let table: WebAssembly.Table | undefined;
    const imports = syscallSubmitImports(program(), {
      modules: undefined, memory: f.source, ptrWidth: 4,
      direct: wasmFunction([I64], [I32], (channel: bigint) => { events.push(`direct ${channel}`); return answer; }) as any,
      grouped: {
        directMemory: f.guest,
        bindCheckpointSlot: (slot) => { table = slot; },
        guardHostFunctions: (functions) => guard.wrap({ h: functions as any }).h!,
        wait32: (address, expected) => {
          events.push(`wait ${address - CHANNEL} ${expected}`);
          if (answer === DIRECT_EXITED) return trapProcessWorker();
          f.source.atomicStoreI32(CHANNEL + CH_STATUS, 0);
          return 1; // The word no longer holds the expected value.
        },
      },
    });
    const submit = imports[G.SYSCALL_SUBMIT2_MODULE]![G.SYSCALL_SUBMIT2_IMPORT] as (c: number, f: number, r: number) => number;
    const poll = wasmFunction([I32, I32], [], (root: number, replica: number) => {
      expect([root, replica]).toEqual([f.guest.root, f.guest.replica]);
      events.push("poll");
    });
    table!.set(0, poll);
    const call = (nr: number, flags = 0): number => {
      f.source.atomicStoreI32(CHANNEL + CH_SYSCALL, nr);
      return submit(CHANNEL, flags, 0);
    };
    return { ...f, events, submit, call, table: table! };
  }

  it("answers an offered syscall in-thread between two checkpoints", () => {
    const { call, events, submit } = submitFixture(DIRECT_DONE);
    expect(call(ABI_SYSCALLS.Getpid)).toBe(0);
    expect(events).toEqual(["poll", `direct ${CHANNEL}`, "poll"]);
    // The guard must not put JavaScript back around it.
    expect(isSyscallSubmitModuleExport(submit)).toBe(true);
    expect(new MemoryGroupImportGuard().wrap({ s: { submit: submit as any } }).s!.submit).toBe(submit);
  });

  it("sends a refused, unoffered or unreadable request to the channel, and refuses flags", () => {
    const { call, events, submit } = submitFixture(DIRECT_FALLBACK);
    expect(call(ABI_SYSCALLS.Getpid)).toBe(0);
    expect(events).toEqual(["poll", `direct ${CHANNEL}`, "guard", "wait 0 1", "guard"]);
    for (const nr of [0, ABI_SYSCALLS.Fork, 0x7fff_ffff, -1]) {
      events.length = 0;
      expect(call(nr)).toBe(0);
      expect(events).toEqual(["poll", "guard", "wait 0 1", "guard"]);
    }
    events.length = 0;
    expect(call(ABI_SYSCALLS.Getpid, 1)).toBe(EINVAL);
    expect(events).toEqual(["poll", "guard", "guard"]);
    events.length = 0;
    expect(() => submit(4 * PAGE, 0, 0)).toThrow(); // An unmapped channel.
    expect(events).toEqual(["poll", "guard", "guard"]);
  });

  it("leaves Wasm when the call ended the process, and after the replica is unbound", () => {
    const { call, events, table } = submitFixture(DIRECT_EXITED);
    expect(() => call(ABI_SYSCALLS.Getpid)).toThrow(WebAssembly.RuntimeError);
    expect(events).toEqual(["poll", `direct ${CHANNEL}`, "guard", "wait 0 0", "guard"]);
    events.length = 0;
    table.set(0, null);
    expect(() => call(ABI_SYSCALLS.Getpid)).toThrow(WebAssembly.RuntimeError);
    expect(events).toEqual([]);
  });
});
