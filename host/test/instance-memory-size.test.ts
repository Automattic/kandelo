import { afterEach, describe, expect, it, vi } from "vitest";

// The race itself needs an affected engine; the browser spec
// apps/browser-demos/test/instance-memory-size.spec.ts covers that. Here a
// grow inside `create` stands for another thread's grow during the
// instantiation, so every case is deterministic on any engine.

const PAGE = 65536;
const SAFARI = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.3 Safari/605.1.15";
const CHROME = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/160.0.0.0 Safari/537.36";
const EMPTY = new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]);

const instance = () => new WebAssembly.Instance(new WebAssembly.Module(EMPTY));
const shared = (initial: number, maximum: number) => new WebAssembly.Memory({ initial, maximum, shared: true });
const pages = (memory: WebAssembly.Memory) => memory.buffer.byteLength / PAGE;

async function load(userAgent: string) {
  vi.stubGlobal("navigator", { userAgent });
  vi.resetModules();
  return await import("../src/program/instance-memory-size");
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe("instantiating on process memory that other threads grow", () => {
  it.each([["Safari", SAFARI], ["Bun", "Bun/1.4.4"]])("creates one instance when no grow overlaps on %s", async (_engine, userAgent) => {
    const { instantiateOnProcessMemory, instancesCanMissGrows } = await load(userAgent);
    expect(instancesCanMissGrows).toBe(true);
    const memory = shared(2, 8);
    const only = instance();
    const create = vi.fn(() => only);
    expect(instantiateOnProcessMemory(memory, 4, create)).toBe(only);
    expect(create).toHaveBeenCalledTimes(1);
    expect(pages(memory)).toBe(2);
  });

  it("creates the instance again for every grow that overlaps, and takes no memory itself", async () => {
    const { instantiateOnProcessMemory } = await load(SAFARI);
    const memory = shared(2, 8);
    const last = instance();
    let overlaps = 3;
    const create = vi.fn(() => {
      if (overlaps === 0) return last;
      overlaps--;
      memory.grow(1);
      return instance();
    });
    expect(instantiateOnProcessMemory(memory, 4, create)).toBe(last);
    expect(create).toHaveBeenCalledTimes(4);
    expect(pages(memory)).toBe(5);
  });

  it("creates the instance again when the overlapping grow reached the maximum", async () => {
    const { instantiateOnProcessMemory } = await load(SAFARI);
    const memory = shared(2, 4);
    const [first, second] = [instance(), instance()];
    const create = vi.fn(() => second).mockImplementationOnce(() => { memory.grow(2); return first; });
    expect(instantiateOnProcessMemory(memory, 4, create)).toBe(second);
    expect(create).toHaveBeenCalledTimes(2);
    expect(pages(memory)).toBe(4);
  });

  it("leaves an unshared memory's buffer attached", async () => {
    const { instantiateOnProcessMemory } = await load(SAFARI);
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
    const view = new Uint8Array(memory.buffer);
    instantiateOnProcessMemory(memory, 4, instance);
    expect(view.byteLength).toBe(PAGE);
  });

  it("does the same for an asynchronous instantiation", async () => {
    const { instantiateOnProcessMemoryAsync } = await load(SAFARI);
    const memory = shared(2, 4);
    const [first, second] = [instance(), instance()];
    const create = vi.fn(async () => second).mockImplementationOnce(async () => { memory.grow(2); return first; });
    expect(await instantiateOnProcessMemoryAsync(memory, 4, create)).toBe(second);
    expect(create).toHaveBeenCalledTimes(2);
  });

  it("keeps a replaced instance for the Worker's drain", async () => {
    const { instantiateOnProcessMemory } = await load(SAFARI);
    const retention = await import("../src/program/wasm-instance-retention");
    const note = vi.spyOn(retention, "noteProcessMemoryInstance");
    const memory = shared(1, 2);
    const [first, second] = [instance(), instance()];
    const create = vi.fn(() => second).mockImplementationOnce(() => { memory.grow(1); return first; });
    instantiateOnProcessMemory(memory, 4, create);
    expect(note.mock.calls.map(([kept]) => kept)).toEqual([first]);
  });

  it("uses BigInt page counts for memory64", async () => {
    const { instantiateOnProcessMemory } = await load(SAFARI);
    const memory = new WebAssembly.Memory({
      initial: 1n, maximum: 8n, shared: true, address: "i64",
    } as unknown as WebAssembly.MemoryDescriptor);
    const [first, second] = [instance(), instance()];
    const create = vi.fn(() => second)
      .mockImplementationOnce(() => { memory.grow(1n as unknown as number); return first; });
    expect(instantiateOnProcessMemory(memory, 8, create)).toBe(second);
    expect(pages(memory)).toBe(2);
  });

  it.each([["Chromium", CHROME], ["Node.js", "Node.js/24"]])("only creates the instance on %s", async (_engine, userAgent) => {
    const { instantiateOnProcessMemory, instantiateOnProcessMemoryAsync } = await load(userAgent);
    const memory = shared(2, 8);
    const grow = vi.spyOn(memory, "grow");
    const only = instance();
    expect(instantiateOnProcessMemory(memory, 4, () => only)).toBe(only);
    expect(await instantiateOnProcessMemoryAsync(memory, 4, async () => only)).toBe(only);
    expect(grow).not.toHaveBeenCalled();
  });
});
