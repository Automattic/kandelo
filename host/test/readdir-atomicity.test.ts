import { describe, expect, it, vi } from "vitest";
import { createKernelInstanceTestHarness } from "../src/kernel/instance";
import type { PlatformIO } from "../src/shared/types";

const KERNEL_CONFIG = {
};

function createKernelBridge(entries: Array<{ name: string; type: number; ino: number }>) {
  let index = 0;
  // A directory is opened through `openat` — one component relative to a
  // directory handle — and released through the same `close` a file uses.
  const io = {
    readdir: vi.fn(() => entries[index++] ?? null),
    close: vi.fn(() => 0),
  };
  const memory = new WebAssembly.Memory({ initial: 1 });
  const kernel = createKernelInstanceTestHarness({
    config: KERNEL_CONFIG,
    io: io as unknown as PlatformIO,
    memory,
    pointerWidth: 4,
  });
  const imports = kernel.testAuthority.buildImportObject(memory).env as Record<string, (...args: any[]) => any>;
  return { io, imports, memory };
}

describe("host readdir retry atomicity", () => {
  it("keeps a NAME_MAX entry pending when the caller is one byte short", () => {
    const name = "n".repeat(255);
    const { io, imports, memory } = createKernelBridge([
      { name, type: 8, ino: 42 },
    ]);
    const hostReaddir = imports.host_readdir;
    const bytes = new Uint8Array(memory.buffer);
    bytes.fill(0x6d, 16, 32);
    bytes.fill(0x7e, 128, 128 + name.length);

    expect(hostReaddir(7n, 16, 128, name.length - 1)).toBe(-34); // ERANGE
    expect(io.readdir).toHaveBeenCalledTimes(1);
    expect(bytes.slice(16, 32)).toEqual(new Uint8Array(16).fill(0x6d));
    expect(bytes.slice(128, 128 + name.length)).toEqual(
      new Uint8Array(name.length).fill(0x7e),
    );

    expect(hostReaddir(7n, 16, 128, name.length)).toBe(1);
    expect(io.readdir).toHaveBeenCalledTimes(1);
    const view = new DataView(memory.buffer);
    expect(view.getUint32(28, true)).toBe(name.length);
    expect(new TextDecoder().decode(bytes.slice(128, 128 + name.length)))
      .toBe(name);
  });

  it("replays an entry when Wasm output marshalling fails after the backend read", () => {
    let failFirstNameRead = true;
    const entry = {
      get name(): string {
        if (failFirstNameRead) {
          failFirstNameRead = false;
          throw new Error("malformed first marshalling attempt");
        }
        return "retry-me";
      },
      type: 8,
      ino: 42,
    };
    const { io, imports, memory } = createKernelBridge([entry]);
    const hostReaddir = imports.host_readdir;

    const result = hostReaddir(7n, 16, 128, 64);
    expect(result).toBeLessThan(0);
    expect(io.readdir).toHaveBeenCalledTimes(1);

    expect(hostReaddir(7n, 16, 128, 64)).toBe(1);
    expect(io.readdir).toHaveBeenCalledTimes(1);

    const view = new DataView(memory.buffer);
    expect(view.getBigUint64(16, true)).toBe(42n);
    expect(view.getUint32(24, true)).toBe(8);
    expect(view.getUint32(28, true)).toBe(entry.name.length);
    expect(
      new TextDecoder().decode(
        new Uint8Array(memory.buffer, 128, entry.name.length),
      ),
    ).toBe(entry.name);
    expect(hostReaddir(7n, 16, 128, 64)).toBe(0);
    expect(io.readdir).toHaveBeenCalledTimes(2);
  });

  it("drops a staged entry when a directory handle closes", () => {
    let failFirstNameRead = true;
    const { io, imports, memory } = createKernelBridge([
      {
        get name(): string {
          if (failFirstNameRead) {
            failFirstNameRead = false;
            throw new Error("malformed old iterator entry");
          }
          return "old-iterator";
        },
        type: 8,
        ino: 1,
      },
      { name: "new-iterator", type: 4, ino: 2 },
    ]);

    expect(imports.host_readdir(7n, 16, 128, 64)).toBeLessThan(0);
    expect(imports.host_close(7n)).toBe(0);
    expect(imports.host_readdir(7n, 16, 128, 64)).toBe(1);

    expect(io.close).toHaveBeenCalledWith(7);
    expect(io.readdir).toHaveBeenCalledTimes(2);
    expect(
      new TextDecoder().decode(
        new Uint8Array(memory.buffer, 128, "new-iterator".length),
      ),
    ).toBe("new-iterator");
  });

  it("clears a staged entry even when the backend close fails", () => {
    let failFirstNameRead = true;
    const { io, imports } = createKernelBridge([
      {
        get name(): string {
          if (failFirstNameRead) {
            failFirstNameRead = false;
            throw new Error("malformed old iterator entry");
          }
          return "old-iterator";
        },
        type: 8,
        ino: 1,
      },
    ]);
    io.close.mockImplementationOnce(() => {
      throw new Error("injected close failure");
    });

    expect(imports.host_readdir(7n, 16, 128, 64)).toBeLessThan(0);
    expect(imports.host_close(7n)).toBeLessThan(0);
    expect(imports.host_readdir(7n, 16, 128, 64)).toBe(0);
    expect(io.close).toHaveBeenCalledWith(7);
    expect(io.readdir).toHaveBeenCalledTimes(2);
  });
});
