/**
 * The cache of generated resume modules: one module per stack shape, the
 * kernel's generator asked only on a miss, a bounded number kept, and a
 * Worker seeded with the modules its program's other Workers compiled. Also
 * the Worker's registry of programs a stack's frames belong to, and the
 * stack shapes, which name programs by content.
 */
import { describe, expect, it } from "vitest";
import {
  ForkResumeCode,
  ForkResumeModuleCache,
  ForkResumePrograms,
  forkResumeProgramKey,
  forkResumeStack,
  forkResumeStackPrograms,
  forkResumeStackShape,
  type ForkResumeFrame,
  type ForkResumeProgram,
  type ForkResumeSite,
  type ForkResumeSource,
} from "../src/program/fork-on-demand-resume";
import type { ForkResumeClientStack } from "../src/program/fork-resume-service";

const EMPTY_MODULE = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

function program(key: string): ForkResumeProgram {
  const module = new WebAssembly.Module(new Uint8Array(EMPTY_MODULE));
  return { key, bytes: new Uint8Array(EMPTY_MODULE), instance: new WebAssembly.Instance(module) };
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

function counting(): ForkResumeSource & { generated: string[]; prepared: string[] } {
  const shape = (stack: ForkResumeClientStack) =>
    `${stack.programs.map(({ key }) => key).join(",")}|${stack.sites.map(({ program, ordinal, call }) => `${program}:${ordinal}.${call}`).join(" ")}`;
  const source = {
    generated: [] as string[],
    prepared: [] as string[],
    generate: (stack: ForkResumeClientStack) => {
      source.generated.push(shape(stack));
      return new Uint8Array(EMPTY_MODULE);
    },
    prepare: (stack: ForkResumeClientStack) => {
      source.prepared.push(shape(stack));
    },
  };
  return source;
}

describe("ForkResumeCode", () => {
  it("generates a stack shape once, whatever its payload addresses", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
    const first = code.module(frames([3, 1], [7, 0]), "test");
    const moved = frames([3, 1], [7, 0]).map((frame) => ({ ...frame, payload: frame.payload + 4096 }));
    expect(code.module(moved, "test")).toBe(first);
    expect(source.generated).toEqual(["main|0:3.1 0:7.0"]);
  });

  it("generates each new shape", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
    const shallow = code.module(frames([3, 1]), "test");
    const deep = code.module(frames([3, 1], [3, 1]), "test");
    expect(deep).not.toBe(shallow);
    expect(source.generated).toEqual(["main|0:3.1", "main|0:3.1 0:3.1"]);
  });

  it("resumes a seeded shape without asking the generator", () => {
    const parent = counting();
    const reported: [string, WebAssembly.Module][] = [];
    const parentCode = new ForkResumeCode(parent, [], (shape, module) => reported.push([shape, module]));
    const module = parentCode.module(frames([3, 1], [7, 0]), "parent");
    expect(reported).toEqual([["main|0:3.1 0:7.0", module]]);
    // The kernel worker collects what the parent reported and seeds the child.
    const child = counting();
    const childCode = new ForkResumeCode(child, new ForkResumeModuleCache(reported).entries());
    expect(childCode.module(frames([3, 1], [7, 0]), "child")).toBe(module);
    expect(child.generated).toEqual([]);
    // A shape the parent never compiled is generated, and reported, here.
    childCode.module(frames([3, 2]), "child");
    expect(child.generated).toEqual(["main|0:3.2"]);
  });

  it("asks the generator ahead only for a shape it does not have", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
    const sites: ForkResumeSite[] = frames([3, 1], [7, 0]).map(({ program, ordinal, call }) => ({ program, ordinal, call }));
    code.prepare(sites, "test");
    expect(source.prepared).toEqual(["main|0:3.1 0:7.0"]);
    code.module(frames([3, 1], [7, 0]), "test");
    code.prepare(sites, "test");
    code.prepare([], "test");
    expect(source.prepared).toHaveLength(1);
  });

  it("keeps the most recently used shapes within its limit", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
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
    expect(source.generated).toEqual(["main|0:1.0"]);
  });
});

describe("ForkResumeCode across side modules", () => {
  const side = program("side");

  it("numbers a stack's programs by first appearance, outermost first", () => {
    const other = program("other");
    const stack = frames([1, 0], [4, 2, side], [2, 1], [0, 0, other]);
    expect(forkResumeStackPrograms(stack).map(({ key }) => key)).toEqual(["main", "side", "other"]);
    expect(forkResumeStackShape(stack)).toBe("main,side,other|0:1.0 1:4.2 0:2.1 2:0.0");
  });

  it("keeps two instances of the same bytes apart", () => {
    // Two activations of one library: one key, two programs of the stack,
    // each with its own frame chain and instance.
    const again = program("side");
    const stack = frames([1, 0], [4, 2, side], [4, 2, again]);
    expect(forkResumeStack(stack).sites.map(({ program }) => program)).toEqual([0, 1, 2]);
    expect(forkResumeStackShape(stack)).toBe("main,side,side|0:1.0 1:4.2 2:4.2");
    expect(forkResumeStackShape(frames([1, 0], [4, 2, side], [4, 2, side]))).toBe("main,side|0:1.0 1:4.2 1:4.2");
  });

  it("reports every shape, since keys name content in every Worker", () => {
    const source = counting();
    const reported: string[] = [];
    const code = new ForkResumeCode(source, [], (shape) => reported.push(shape));
    code.module(frames([1, 0], [4, 2, side]), "test");
    code.module(frames([1, 0]), "test");
    expect(reported).toEqual(["main,side|0:1.0 1:4.2", "main|0:1.0"]);
  });

  it("forgets the shapes that cross a closed program", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
    const crossing = code.module(frames([1, 0], [4, 2, side]), "test");
    const own = code.module(frames([1, 0]), "test");
    code.forget("side");
    expect(code.module(frames([1, 0]), "test")).toBe(own);
    expect(code.module(frames([1, 0], [4, 2, side]), "test")).not.toBe(crossing);
  });
});

describe("ForkResumePrograms", () => {
  it("gives each saved frame the program of its activation", () => {
    const programs = new ForkResumePrograms();
    const side = program("side");
    programs.add(0, MAIN, "test");
    programs.add(3, side, "test");
    const saved = [
      { activation: 0, payload: 0x1000, ordinal: 1, call: 0 },
      { activation: 3, payload: 0x2000, ordinal: 4, call: 1 },
    ];
    expect(programs.frames(saved, "test").map((frame) => frame.program)).toEqual([MAIN, side]);
    expect(programs.sites(saved, "test")).toEqual([
      { program: MAIN, ordinal: 1, call: 0 },
      { program: side, ordinal: 4, call: 1 },
    ]);
    expect(() => programs.add(3, side, "test")).toThrow(/already has an on-demand program/);
    expect(programs.remove(3)).toBe(side);
    expect(() => programs.frames(saved, "test")).toThrow(/activation 3 saved a frame but has no on-demand program/);
  });

  it("keys a program by its template ID in hex", () => {
    expect(forkResumeProgramKey(new Uint8Array([0, 1, 0xab, 0xff]))).toBe("0001abff");
  });
});

describe("ForkResumeModuleCache", () => {
  it("keeps the most recently used modules and lists them oldest first", () => {
    const modules = Array.from({ length: ForkResumeModuleCache.LIMIT + 1 }, () =>
      new WebAssembly.Module(new Uint8Array(EMPTY_MODULE)));
    const cache = new ForkResumeModuleCache();
    modules.slice(0, ForkResumeModuleCache.LIMIT).forEach((module, index) => cache.set(`main|0:${index}.0`, module));
    expect(cache.get("main|0:0.0")).toBe(modules[0]);
    cache.set("main|0:last.0", modules[ForkResumeModuleCache.LIMIT]!);
    expect(cache.get("main|0:1.0")).toBeUndefined();
    const shapes = cache.entries().map(([shape]) => shape);
    expect(shapes.length).toBe(ForkResumeModuleCache.LIMIT);
    expect(shapes.slice(-2)).toEqual(["main|0:0.0", "main|0:last.0"]);
    // Seeding from more than the limit keeps the newest.
    const seeded = new ForkResumeModuleCache([...cache.entries(), ["main|0:extra.0", modules[1]!]]);
    expect(seeded.size).toBe(ForkResumeModuleCache.LIMIT);
    expect(seeded.get(shapes[0]!)).toBeUndefined();
    expect(seeded.get("main|0:extra.0")).toBe(modules[1]);
  });
});
