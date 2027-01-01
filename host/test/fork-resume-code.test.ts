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
  isForkResumeShapeCode,
  type ForkResumeFrame,
  type ForkResumeModuleEntry,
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
    generate: (stack: ForkResumeClientStack): Uint8Array<ArrayBuffer> | readonly number[] => {
      source.generated.push(shape(stack));
      return new Uint8Array(EMPTY_MODULE);
    },
    prepare: (stack: ForkResumeClientStack) => {
      source.prepared.push(shape(stack));
    },
  };
  return source;
}

/** The one module that resumes `stack`, which is not cut. */
function module(code: ForkResumeCode, stack: ForkResumeFrame[], label: string): WebAssembly.Module {
  const parts = code.parts(stack, label);
  expect(parts).toHaveLength(1);
  expect(parts[0]!.frames).toBe(stack);
  return parts[0]!.module;
}

describe("ForkResumeCode", () => {
  it("generates a stack shape once, whatever its payload addresses", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
    const first = module(code, frames([3, 1], [7, 0]), "test");
    const moved = frames([3, 1], [7, 0]).map((frame) => ({ ...frame, payload: frame.payload + 4096 }));
    expect(module(code, moved, "test")).toBe(first);
    expect(source.generated).toEqual(["main|0:3.1 0:7.0"]);
  });

  it("generates each new shape", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
    const shallow = module(code, frames([3, 1]), "test");
    const deep = module(code, frames([3, 1], [3, 1]), "test");
    expect(deep).not.toBe(shallow);
    expect(source.generated).toEqual(["main|0:3.1", "main|0:3.1 0:3.1"]);
  });

  it("resumes a seeded shape without asking the generator", () => {
    const parent = counting();
    const reported: ForkResumeModuleEntry[] = [];
    const parentCode = new ForkResumeCode(parent, [], (shape, code) => reported.push([shape, code]));
    const compiled = module(parentCode, frames([3, 1], [7, 0]), "parent");
    expect(reported).toEqual([["main|0:3.1 0:7.0", compiled]]);
    // The kernel worker collects what the parent reported and seeds the child.
    const child = counting();
    const childCode = new ForkResumeCode(child, new ForkResumeModuleCache(reported).entries());
    expect(module(childCode, frames([3, 1], [7, 0]), "child")).toBe(compiled);
    expect(child.generated).toEqual([]);
    // A shape the parent never compiled is generated, and reported, here.
    module(childCode, frames([3, 2]), "child");
    expect(child.generated).toEqual(["main|0:3.2"]);
  });

  it("asks the generator ahead only for a shape it does not have", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
    const sites: ForkResumeSite[] = frames([3, 1], [7, 0]).map(({ program, ordinal, call }) => ({ program, ordinal, call }));
    code.prepare(sites, "test");
    expect(source.prepared).toEqual(["main|0:3.1 0:7.0"]);
    module(code, frames([3, 1], [7, 0]), "test");
    code.prepare(sites, "test");
    code.prepare([], "test");
    expect(source.prepared).toHaveLength(1);
  });

  it("keeps the most recently used shapes within its limit", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
    const kept = module(code, frames([0, 0]), "test");
    for (let depth = 1; depth < ForkResumeModuleCache.LIMIT; depth++) {
      module(code, frames([depth, 0]), "test");
    }
    // Using the oldest shape again makes the next oldest the one dropped.
    expect(module(code, frames([0, 0]), "test")).toBe(kept);
    module(code, frames([99, 0]), "test");
    expect(code.size).toBe(ForkResumeModuleCache.LIMIT);
    expect(module(code, frames([0, 0]), "test")).toBe(kept);
    source.generated.length = 0;
    module(code, frames([1, 0]), "test");
    expect(source.generated).toEqual(["main|0:1.0"]);
  });
});

describe("ForkResumeCode of a stack the generator cuts", () => {
  const side = program("side");

  /** Cuts at each frame of activation 9, as the generator does at a large function's. */
  function cutting(): ReturnType<typeof counting> {
    const source = counting();
    const whole = source.generate;
    source.generate = (stack) => {
      const starts = stack.sites.flatMap(({ ordinal }, index) =>
        (index === 0 || ordinal === 9 || stack.sites[index - 1]!.ordinal === 9 ? [index] : []));
      const bytes = whole(stack, "test");
      return starts.length > 1 ? starts : bytes;
    };
    return source;
  }

  it("resumes each part with a module that other stacks share", () => {
    const source = cutting();
    const reported: ForkResumeModuleEntry[] = [];
    const code = new ForkResumeCode(source, [], (shape, code) => reported.push([shape, code]));
    const stack = frames([1, 0], [2, 0], [9, 4], [3, 0, side], [9, 4], [5, 0]);
    const parts = code.parts(stack, "test");
    expect(parts.map((part) => part.frames)).toEqual(
      [[0, 2], [2, 3], [3, 4], [4, 5], [5, 6]].map(([start, end]) => stack.slice(start, end)));
    expect(parts[3]!.module).toBe(parts[1]!.module);
    // A part numbers its programs from zero.
    expect(source.generated).toEqual([
      "main,side|0:1.0 0:2.0 0:9.4 1:3.0 0:9.4 0:5.0",
      "main|0:1.0 0:2.0", "main|0:9.4", "side|0:3.0", "main|0:5.0",
    ]);

    source.generated.length = 0;
    const other = code.parts(frames([7, 0], [9, 4], [5, 0]), "test");
    expect(other.slice(1).map(({ module }) => module)).toEqual([parts[1]!.module, parts[4]!.module]);
    expect(source.generated).toEqual(["main|0:7.0 0:9.4 0:5.0", "main|0:7.0"]);

    // A fork child gets the cuts too, and need not ask.
    const child = cutting();
    const childCode = new ForkResumeCode(child, new ForkResumeModuleCache(reported).entries());
    expect(childCode.parts(stack, "child").map(({ module }) => module)).toEqual(parts.map(({ module }) => module));
    expect(child.generated).toEqual([]);
  });

  it("asks the generator ahead for the parts it does not have", () => {
    const source = cutting();
    const cut: ForkResumeModuleEntry = ["main|0:1.0 0:9.4 0:5.0", [0, 1, 2]];
    const have: ForkResumeModuleEntry = ["main|0:9.4", new WebAssembly.Module(new Uint8Array(EMPTY_MODULE))];
    const code = new ForkResumeCode(source, [cut, have]);
    code.prepare(frames([1, 0], [9, 4], [5, 0]), "test");
    expect(source.prepared).toEqual(["main|0:1.0", "main|0:5.0"]);
  });

  it("refuses a part cut again", () => {
    const code = new ForkResumeCode({ generate: () => [0, 1] });
    expect(() => code.parts(frames([1, 0], [2, 0]), "test")).toThrow(/cut part of a stack again/);
  });

  it("takes only a module or cuts from another Worker", () => {
    expect(isForkResumeShapeCode(new WebAssembly.Module(new Uint8Array(EMPTY_MODULE)))).toBe(true);
    expect(isForkResumeShapeCode([0, 2, 3])).toBe(true);
    for (const wrong of [undefined, {}, [], [0], [1, 2], [0, 2, 2], [0, 1.5], [0, "1"]]) {
      expect(isForkResumeShapeCode(wrong)).toBe(false);
    }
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
    module(code, frames([1, 0], [4, 2, side]), "test");
    module(code, frames([1, 0]), "test");
    expect(reported).toEqual(["main,side|0:1.0 1:4.2", "main|0:1.0"]);
  });

  it("forgets the shapes that cross a closed program", () => {
    const source = counting();
    const code = new ForkResumeCode(source);
    const crossing = module(code, frames([1, 0], [4, 2, side]), "test");
    const own = module(code, frames([1, 0]), "test");
    code.forget("side");
    expect(module(code, frames([1, 0]), "test")).toBe(own);
    expect(module(code, frames([1, 0], [4, 2, side]), "test")).not.toBe(crossing);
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
