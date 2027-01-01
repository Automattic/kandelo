import { describe, expect, it } from "vitest";
import { runInNewContext } from "node:vm";
import { setFlagsFromString } from "node:v8";
import { WASM_PAGE_SIZE } from "../src/shared/constants";
import { ERRNO } from "../src/generated/abi";
import { grantedMemories } from "./support/granted-memories";
import { programDriverFixture } from "./support/program-driver-fixture";

const request = (initialPages: number, maximumPages = initialPages, ptrWidth: 4 | 8 = 4) =>
  ({ ptrWidth, initialPages, maximumPages });
const bytes = (memory: WebAssembly.Memory) => new Uint8Array(memory.buffer);
const refusal = (errno: number) => ({ name: "ProcessMemoryRefusedError", errno });

describe("the memories of a computer's programs", () => {
  it.each([4, 8] as const)("makes a %i-byte memory and says so until its last user is gone", async (ptrWidth) => {
    const { memories, facts } = grantedMemories({ maxTotalBytes: 10 * WASM_PAGE_SIZE });
    const lease = await memories.fresh(request(2, 4, ptrWidth));
    const { memory } = lease;
    expect(memory.buffer.byteLength).toBe(2 * WASM_PAGE_SIZE);
    memory.grow((ptrWidth === 8 ? 1n : 1) as number);
    const vfork = lease.retainAlias();
    expect(vfork.memory).toBe(memory);
    lease.release();
    expect(() => lease.memory).toThrow("released");
    expect(() => lease.release()).toThrow("released");
    expect(() => lease.retainAlias()).toThrow("released");
    expect(memories.live).toEqual({ memories: 1, users: 1 });
    expect(() => memories.close()).toThrow("still in use");
    vfork.release();
    memories.close();
    expect(facts).toEqual([
      { kind: "memoryLimits", program: 0, a: 10, b: 10 },
      { kind: "memoryWanted", program: 1, a: 2, b: 0 },
      { kind: "memoryMade", program: 1, a: 2 },
      { kind: "memoryEnded", program: 1, a: 3 },
    ]);
  });

  it("says what all programs use when it wants another memory", async () => {
    const { memories, facts } = grantedMemories();
    const first = await memories.fresh(request(1, 5));
    first.memory.grow(3);
    await memories.fresh(request(2));
    expect(facts.at(-2)).toEqual({ kind: "memoryWanted", program: 2, a: 2, b: 4 });
  });

  it.each(["sparse", "dense"] as const)("gives a fork child a %s copy of its own", async (forkCopy) => {
    const { memories } = grantedMemories({ forkCopy });
    const parent = (await memories.fresh(request(3, 5))).memory;
    bytes(parent).set([1, 2, 3], 2 * WASM_PAGE_SIZE - 1);
    const child = (await memories.forkClone(parent, 4, 5, () => {})).memory;
    expect(Buffer.compare(bytes(child), bytes(parent))).toBe(0);
    bytes(child)[0] = 9;
    expect(bytes(parent)[0]).toBe(0);
    expect(child.grow(2)).toBe(3);
  });

  it("copies the parent before another realm makes the child's memory", async () => {
    const made = Promise.withResolvers<void>();
    const { memories, facts } = grantedMemories({
      createMemoryAsync: async ({ initialPages, maximumPages }) => {
        await made.promise;
        return new WebAssembly.Memory({ initial: initialPages, maximum: maximumPages, shared: true });
      },
    });
    const parent = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    bytes(parent).fill(79);
    const child = memories.forkClone(parent, 4, 1, () => {});
    // The copy takes room as well.
    expect(facts.at(-1)).toMatchObject({ kind: "memoryWanted", a: 2 });
    bytes(parent).fill(33);
    made.resolve();
    expect(bytes((await child).memory).every((byte) => byte === 79)).toBe(true);
    expect(facts.at(-1)).toMatchObject({ kind: "memoryMade", a: 1 });
  });

  it("makes nothing for a fork whose parent is gone", async () => {
    const { memories, facts } = grantedMemories();
    const parent = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    await expect(memories.forkClone(parent, 4, 1, () => { throw new Error("replaced"); })).rejects.toThrow("replaced");
    expect(facts.at(-1)).toEqual({ kind: "memoryUnwanted", program: 1 });
    expect(memories.live.memories).toBe(0);
  });

  it.each([new RangeError("could not allocate memory"), "out of memory"])(
    "reports %s as a refusal of the engine, and tries again when told to", async (error) => {
      let refusals = 2;
      const { memories, facts, answer } = grantedMemories({
        createMemoryAsync: async () => {
          if (refusals-- > 0) throw error;
          return new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
        },
      });
      const wanted = memories.fresh(request(1));
      for (const told of [1, 2]) {
        await expect.poll(() => facts.filter(({ kind }) => kind === "memoryRefused").length).toBe(told);
        answer("makeMemory", 1);
      }
      expect((await wanted).memory.buffer.byteLength).toBe(WASM_PAGE_SIZE);
    });

  it("passes on what the kernel refuses", async () => {
    const { memories, facts, answer } = grantedMemories({
      createMemoryAsync: () => Promise.reject(new RangeError("no")),
    });
    const wanted = memories.fresh(request(1));
    await expect.poll(() => facts.at(-1)?.kind).toBe("memoryRefused");
    answer("refuseMemory", 1, ERRNO.ENOMEM);
    await expect(wanted).rejects.toMatchObject(refusal(ERRNO.ENOMEM));
  });

  it("reports a memory as collected once nothing refers to it", async () => {
    setFlagsFromString("--expose-gc");
    const gc = runInNewContext("gc") as () => void;
    const { memories, facts } = grantedMemories();
    const views: Uint8Array[] = [];
    await (async () => {
      const [first, second] = [await memories.fresh(request(1)), await memories.fresh(request(1))];
      views.push(bytes(second.memory));
      memories.observe(second.memory, views[0]!);
      first.release();
      second.release();
    })();
    const collected = () => facts.filter(({ kind }) => kind === "memoryCollected").map(({ program }) => program);
    const collect = async (count: number) => {
      for (let turn = 0; turn < 200 && collected().length < count; turn++) {
        gc();
        await new Promise<void>((resolve) => setImmediate(resolve));
      }
    };
    await collect(1);
    expect(collected()).toEqual([1]);
    views.length = 0;
    await collect(2);
    expect(collected()).toEqual([1, 2]);
  });
});

describe("the kernel's answers", () => {
  it("refuses more than the computer has, and lets the next program have what one leaves", async () => {
    const { driver } = await programDriverFixture();
    const memories = driver.openMemories({ maxTotalBytes: 4 * WASM_PAGE_SIZE });
    const first = await memories.fresh(request(3));
    await expect(memories.fresh(request(2))).rejects.toMatchObject(refusal(ERRNO.ENOMEM));
    first.release();
    (await memories.fresh(request(4))).release();
    driver.closeMemories();
    await expect(memories.fresh(request(1))).rejects.toThrow("The computer is gone");
  });

  // A parent learns of a child's end before the child's Worker has stopped,
  // and starts the next program at once.
  it("lets the next program wait for the memory of one that is ending, and no longer", async () => {
    const f = await programDriverFixture();
    const memories = f.driver.openMemories({ maxTotalBytes: 4 * WASM_PAGE_SIZE });
    const image = Object.assign(f.run(100), { memoryLease: await memories.fresh(request(4)) });
    const done = f.driver.exited(100, 0);
    const [next, second] = [memories.fresh(request(4)), memories.fresh(request(1))];
    const never = memories.fresh(request(5));
    await expect(never).rejects.toMatchObject(refusal(ERRNO.ENOMEM));
    second.catch(() => {});
    expect(memories.live.memories).toBe(1);
    image.workerQuiescence!.settle();
    await done;
    const lease = await next;
    // Nothing is ending any more, so this one is not kept waiting.
    await expect(second).rejects.toMatchObject(refusal(ERRNO.ENOMEM));
    lease.release();
    f.driver.closeMemories();
  });

  it("lets a program wait after a burst of ends, and start by itself", async () => {
    const { driver } = await programDriverFixture();
    const memories = driver.openMemories({ maxTotalBytes: 1024 * WASM_PAGE_SIZE });
    const leases = await Promise.all(Array.from({ length: 16 }, () => memories.fresh(request(1))));
    for (const lease of leases) lease.release();
    let started = false;
    const next = memories.fresh(request(1)).then((lease) => { started = true; return lease; });
    await new Promise<void>((resolve) => setImmediate(resolve));
    expect(started).toBe(false);
    (await next).release();
    driver.closeMemories();
  });

  it("tells a program to try again when the engine keeps refusing while memories are left to collect", async () => {
    const { driver } = await programDriverFixture();
    let refusing = false;
    const memories = driver.openMemories({
      maxTotalBytes: 1024 * WASM_PAGE_SIZE,
      createMemoryAsync: async () => {
        if (refusing) throw new RangeError("could not allocate memory");
        return new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
      },
    });
    const first = await memories.fresh(request(1));
    const { memory } = first;
    first.release();
    refusing = true;
    const wanted = memories.fresh(request(1));
    setTimeout(() => { refusing = false; }, 120);
    (await wanted).release();
    // Used here so that it is not collected before.
    expect(memory.buffer.byteLength).toBeGreaterThan(0);
    driver.closeMemories();
  });
});
