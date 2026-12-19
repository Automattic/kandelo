/**
 * The cache of generated resume modules: one module per stack shape, the
 * generator loaded only on a miss, a bounded number kept, and a Worker
 * seeded with the modules its program's other Workers compiled.
 */
import { describe, expect, it } from "vitest";
import {
  ForkResumeCode,
  ForkResumeModuleCache,
  forkResumeStackShape,
  type ForkResumeFrame,
  type ForkResumeSource,
} from "../src/fork-on-demand-resume";

const EMPTY_MODULE = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

function frames(...sites: [number, number][]): ForkResumeFrame[] {
  return sites.map(([ordinal, call], index) => ({ payload: 0x1000 + index * 64, ordinal, call }));
}

function counting(): { load: () => ForkResumeSource; loads: number; generated: string[] } {
  const state = {
    loads: 0,
    generated: [] as string[],
    load: () => {
      state.loads += 1;
      return {
        generate: (stack: readonly ForkResumeFrame[]) => {
          state.generated.push(forkResumeStackShape(stack));
          return new Uint8Array(EMPTY_MODULE);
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
    expect(source.generated).toEqual(["3.1 7.0"]);
    expect(source.loads).toBe(1);
  });

  it("generates each new shape and loads the generator once", () => {
    const source = counting();
    const code = new ForkResumeCode(source.load);
    const shallow = code.module(frames([3, 1]), "test");
    const deep = code.module(frames([3, 1], [3, 1]), "test");
    expect(deep).not.toBe(shallow);
    expect(source.generated).toEqual(["3.1", "3.1 3.1"]);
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
    expect(reported).toEqual([["3.1 7.0", module]]);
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
    expect(source.generated).toEqual(["1.0"]);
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

