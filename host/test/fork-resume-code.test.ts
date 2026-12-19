/**
 * The cache of generated resume modules: one module per stack shape, the
 * generator loaded only on a miss, a bounded number kept, and a Worker
 * seeded with the modules its program's other Workers compiled. Also the
 * Worker's registry of programs a stack's frames belong to.
 */
import { describe, expect, it } from "vitest";
import {
  ForkResumeCode,
  ForkResumeModuleCache,
  ForkResumePrograms,
  forkResumeStackPrograms,
  forkResumeStackShape,
  type ForkResumeFrame,
  type ForkResumeProgram,
  type ForkResumeSource,
} from "../src/fork-on-demand-resume";

const EMPTY_MODULE = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

function program(key: string, shared = key === "main"): ForkResumeProgram {
  const module = new WebAssembly.Module(new Uint8Array(EMPTY_MODULE));
  return { key, shared, module, bytes: new Uint8Array(EMPTY_MODULE), instance: new WebAssembly.Instance(module) };
}

const MAIN = program("main");

function frames(...sites: ([number, number] | [number, number, ForkResumeProgram])[]): ForkResumeFrame[] {
  return sites.map(([ordinal, call, owner], index) => ({
    program: owner ?? MAIN,
    payload: 0x1000 + index * 64,
    ordinal,
    call,
  }));
}

function counting(): { load: () => ForkResumeSource; loads: number; generated: string[]; forgotten: string[] } {
  const state = {
    loads: 0,
    generated: [] as string[],
    forgotten: [] as string[],
    load: () => {
      state.loads += 1;
      return {
        generate: (stack: readonly ForkResumeFrame[]) => {
          state.generated.push(forkResumeStackShape(stack));
          return new Uint8Array(EMPTY_MODULE);
        },
        forget: (key: string) => {
          state.forgotten.push(key);
        },
      };
    },
  };
  return state;
}

describe("ForkResumeCode", () => {
  it("generates a stack shape once, whatever its payload addresses", () => {
    const source = counting();
    const code = new ForkResumeCode(source.load);
    const first = code.module(frames([3, 1], [7, 0]), "test");
    const moved = frames([3, 1], [7, 0]).map((frame) => ({ ...frame, payload: frame.payload + 4096 }));
    expect(code.module(moved, "test")).toBe(first);
    expect(source.generated).toEqual(["main:3.1 main:7.0"]);
    expect(source.loads).toBe(1);
  });

  it("generates each new shape and loads the generator once", () => {
    const source = counting();
    const code = new ForkResumeCode(source.load);
    const shallow = code.module(frames([3, 1]), "test");
    const deep = code.module(frames([3, 1], [3, 1]), "test");
    expect(deep).not.toBe(shallow);
    expect(source.generated).toEqual(["main:3.1", "main:3.1 main:3.1"]);
    expect(source.loads).toBe(1);
  });

  it("does not load the generator until a resume misses", () => {
    const source = counting();
    const code = new ForkResumeCode(source.load);
    expect(source.loads).toBe(0);
    expect(code.loaded).toBe(false);
  });

  it("resumes a seeded shape without loading the generator", () => {
    const parent = counting();
    const reported: [string, WebAssembly.Module][] = [];
    const parentCode = new ForkResumeCode(parent.load, [], (shape, module) => reported.push([shape, module]));
    const module = parentCode.module(frames([3, 1], [7, 0]), "parent");
    expect(reported).toEqual([["main:3.1 main:7.0", module]]);
    // The kernel worker collects what the parent reported and seeds the child.
    const child = counting();
    const childCode = new ForkResumeCode(child.load, new ForkResumeModuleCache(reported).entries());
    expect(childCode.module(frames([3, 1], [7, 0]), "child")).toBe(module);
    expect(child.loads).toBe(0);
    expect(childCode.loaded).toBe(false);
    // A shape the parent never compiled is generated, and reported, here.
    childCode.module(frames([3, 2]), "child");
    expect(child.loads).toBe(1);
  });

  it("keeps the most recently used shapes within its limit", () => {
    const source = counting();
    const code = new ForkResumeCode(source.load);
    const kept = code.module(frames([0, 0]), "test");
    for (let depth = 1; depth < ForkResumeModuleCache.LIMIT; depth++) {
      code.module(frames([depth, 0]), "test");
    }
    // Using the oldest shape again makes the next oldest the one dropped.
    expect(code.module(frames([0, 0]), "test")).toBe(kept);
    code.module(frames([99, 0]), "test");
    expect(code.size).toBe(ForkResumeModuleCache.LIMIT);
    expect(code.module(frames([0, 0]), "test")).toBe(kept);
    source.generated.length = 0;
    code.module(frames([1, 0]), "test");
    expect(source.generated).toEqual(["main:1.0"]);
  });
});

describe("ForkResumeCode across side modules", () => {
  const side = program("activation.2");

  it("numbers a stack's programs by first appearance, outermost first", () => {
    const other = program("activation.5");
    const stack = frames([1, 0], [4, 2, side], [2, 1], [0, 0, other]);
    expect(forkResumeStackPrograms(stack).map(({ key }) => key)).toEqual(["main", "activation.2", "activation.5"]);
    expect(forkResumeStackShape(stack)).toBe("main:1.0 activation.2:4.2 main:2.1 activation.5:0.0");
  });

  it("reports only the shapes of programs every Worker names alike", () => {
    const source = counting();
    const reported: string[] = [];
    const code = new ForkResumeCode(source.load, [], (shape) => reported.push(shape));
    code.module(frames([1, 0], [4, 2, side]), "test");
    code.module(frames([1, 0]), "test");
    expect(reported).toEqual(["main:1.0"]);
  });

  it("forgets the shapes that cross a closed program", () => {
    const source = counting();
    const code = new ForkResumeCode(source.load);
    const crossing = code.module(frames([1, 0], [4, 2, side]), "test");
    const own = code.module(frames([1, 0]), "test");
    code.forget("activation.2");
    expect(source.forgotten).toEqual(["activation.2"]);
    expect(code.module(frames([1, 0]), "test")).toBe(own);
    expect(code.module(frames([1, 0], [4, 2, side]), "test")).not.toBe(crossing);
  });
});

describe("ForkResumePrograms", () => {
  it("gives each saved frame the program of its activation", () => {
    const programs = new ForkResumePrograms();
    const side = program("activation.3");
    programs.add(0, MAIN, "test");
    programs.add(3, side, "test");
    const saved = [
      { activation: 0, payload: 0x1000, ordinal: 1, call: 0 },
      { activation: 3, payload: 0x2000, ordinal: 4, call: 1 },
    ];
    expect(programs.frames(saved, "test").map((frame) => frame.program)).toEqual([MAIN, side]);
    expect(() => programs.add(3, side, "test")).toThrow(/already has an on-demand program/);
    expect(programs.remove(3)).toBe(side);
    expect(() => programs.frames(saved, "test")).toThrow(/activation 3 saved a frame but has no on-demand program/);
  });
});

describe("ForkResumeModuleCache", () => {
  it("keeps the most recently used modules and lists them oldest first", () => {
    const modules = Array.from({ length: ForkResumeModuleCache.LIMIT + 1 }, () =>
      new WebAssembly.Module(new Uint8Array(EMPTY_MODULE)));
    const cache = new ForkResumeModuleCache();
    modules.slice(0, ForkResumeModuleCache.LIMIT).forEach((module, index) => cache.set(`${index}.0`, module));
    expect(cache.get("0.0")).toBe(modules[0]);
    cache.set("last.0", modules[ForkResumeModuleCache.LIMIT]!);
    expect(cache.get("1.0")).toBeUndefined();
    const shapes = cache.entries().map(([shape]) => shape);
    expect(shapes.length).toBe(ForkResumeModuleCache.LIMIT);
    expect(shapes.slice(-2)).toEqual(["0.0", "last.0"]);
    // Seeding from more than the limit keeps the newest.
    const seeded = new ForkResumeModuleCache([...cache.entries(), ["extra.0", modules[1]!]]);
    expect(seeded.size).toBe(ForkResumeModuleCache.LIMIT);
    expect(seeded.get(shapes[0]!)).toBeUndefined();
    expect(seeded.get("extra.0")).toBe(modules[1]);
  });
});

