/**
 * The kernel's fork resume generator Worker and a client of it: a real
 * generator Worker running the kernel's generator, reached the way a
 * process Worker reaches it, through a channel handed over at its first
 * use. Covers generating a module (in the window and, longer, fetched),
 * the generator asking for a program it does not hold, the generator
 * starting work ahead (`prepare`), the generator cutting a stack at a large
 * function's frame, a program it refuses, a host with no
 * generator Worker, and a generator Worker that dies. Also covers the
 * generator's memory as a computer runs ever more programs that fork.
 */
import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { readProgramFacts } from "./support/wasm-reader";
import { createNodeForkResumeServiceWorker } from "../src/kernel/node/fork-resume-service";
import {
  FORK_RESUME_HEADER_BYTES,
  FORK_RESUME_RESPONSE_BYTES,
  forkResumePart,
  ForkResumeServiceClient,
  ForkResumeServiceHost,
  type ForkResumeClientProgram,
  type ForkResumeServiceWorker,
} from "../src/program/fork-resume-service";
import { ForkResumeGenerator } from "../src/program/fork-resume-generator";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { kernelForkResumeModule, kernelRetirementChecksModule, kernelWasmReader } from "./support/syscall-submit-module";
import { RETIREMENT_IMPORT_MODULE } from "../src/generated/abi";
import { useRetirementChecks } from "../src/program/retirement-checks";

const ON_DEMAND = ["--resume", "on-demand", "--post-optimize", "none"];
const BUILD_TIMEOUT_MS = 120_000;
const EMPTY_MODULE = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);

let generator: WebAssembly.Module;
let reader: WebAssembly.Module;
let retirementChecks: WebAssembly.Module;
let program: ForkResumeClientProgram;
/** One whose `main` forks in a loop. */
let looping: ForkResumeClientProgram;
/** One with a large function on its stacks. */
let large: ForkResumeClientProgram;
const cleanups: (() => void)[] = [];

/** Build a C source under the repository as an on-demand program. */
function onDemandProgram(key: string, source: string): ForkResumeClientProgram {
  const fixture = compileSdkFixture(new URL(`../../${source}`, import.meta.url), [], {
    forkInstrument: true, forkInstrumentArgs: ON_DEMAND, timeout: BUILD_TIMEOUT_MS,
  });
  cleanups.push(fixture.cleanup);
  const bytes = new Uint8Array(readFileSync(fixture.programPath));
  const module = new WebAssembly.Module(bytes);
  expect(readProgramFacts(bytes).resumesOnDemand).toBe(true);
  return { key, bytes };
}

beforeAll(async () => {
  generator = await kernelForkResumeModule();
  reader = (await kernelWasmReader()).module;
  retirementChecks = await kernelRetirementChecksModule();
  program = onDemandProgram("p01", "programs/p_01_fork_main_thread.c");
  looping = onDemandProgram("churn", "host/test/fixtures/fork-churn.c");
  large = onDemandProgram("large", "host/test/fixtures/fork-large-frames.c");
}, 3 * BUILD_TIMEOUT_MS + 30_000);

afterAll(() => cleanups.forEach((cleanup) => cleanup()));

/** A host whose generator Workers the test can see; null for none. */
function host(create: (() => ForkResumeServiceWorker) | null = createNodeForkResumeServiceWorker) {
  const workers: ForkResumeServiceWorker[] = [];
  const service = new ForkResumeServiceHost(
    create === null ? undefined : (() => {
      const worker = create();
      workers.push(worker);
      return worker;
    }),
    () => generator,
    () => reader,
  );
  return { service, workers };
}

/** A client whose response buffer has a `window`-byte window. */
function client(service: ForkResumeServiceHost, window?: number): ForkResumeServiceClient {
  return new ForkResumeServiceClient(
    (port, response) => service.connect({ port, response }),
    service.status,
    window === undefined ? undefined : FORK_RESUME_HEADER_BYTES + window,
  );
}

// The first activation's first call: every on-demand program has one.
const STACK = () => ({ programs: [program], sites: [{ program: 0, ordinal: 0, call: 0 }] });

describe("fork resume generator Worker", () => {
  it("generates a module, asking for the program it does not hold", () => {
    const { service, workers } = host();
    try {
      const bytes = client(service).generate(STACK(), "test");
      expect(WebAssembly.validate(bytes)).toBe(true);
      expect(workers).toHaveLength(1);
      // A second Worker's client finds the module the first one generated.
      expect(client(service).generate(STACK(), "test")).toEqual(bytes);
      expect(workers).toHaveLength(1);
    } finally {
      service.terminate();
    }
  });

  it("fetches a module longer than the response window", () => {
    const { service } = host();
    try {
      const whole = client(service).generate(STACK(), "test");
      const fetched = client(service, 16).generate(STACK(), "test");
      expect(whole.byteLength).toBeGreaterThan(16);
      expect(fetched).toEqual(whole);
    } finally {
      service.terminate();
    }
  });

  it("generates ahead for a prepared stack", () => {
    const { service } = host();
    try {
      const ahead = client(service);
      ahead.prepare(STACK(), "test");
      expect(WebAssembly.validate(ahead.generate(STACK(), "test"))).toBe(true);
    } finally {
      service.terminate();
    }
  });

  it("cuts a stack at a large function's frame, and makes the parts ahead", () => {
    const { service } = host();
    try {
      const program = large;
      const asking = client(service);
      const twice = (ordinal: number) => ({
        programs: [program],
        sites: [0, 1].map(() => ({ program: 0, ordinal, call: 0 })),
      });
      // `large` is the only function whose frames are cut. The C library's
      // functions that return nothing can't call themselves here.
      const cut: number[] = [];
      for (let ordinal = 0; ; ordinal += 1) {
        try {
          const answer = asking.generate(twice(ordinal), "test");
          if (!Array.isArray(answer)) continue;
          expect(answer).toEqual([0, 1]);
          cut.push(ordinal);
        } catch (error) {
          if (/no on-demand activation has ordinal/.test(String(error))) break;
          expect(String(error)).toMatch(/does not return what frame 0 called/);
        }
      }
      expect(cut).toHaveLength(1);
      const stack = twice(cut[0]!);
      asking.prepare(stack, "test");
      expect(asking.generate(stack, "test")).toEqual([0, 1]);
      const part = forkResumePart(stack.programs, stack.sites, 1, undefined);
      expect(WebAssembly.validate(asking.generate(part, "test") as Uint8Array<ArrayBuffer>)).toBe(true);
    } finally {
      service.terminate();
    }
  }, BUILD_TIMEOUT_MS);

  // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
  it("adds retirement checks only for a Worker that supplies their imports", () => {
    // On JavaScriptCore the generator has the rewriter, and serves programs in
    // memory groups too, whose Workers use no checks and supply no import.
    const service = new ForkResumeServiceHost(
      createNodeForkResumeServiceWorker, () => generator, () => reader, () => retirementChecks,
    );
    // `main` and the two libc functions under it. The checks go in `main`'s
    // loop: code with no loop or unknown call gets none.
    const stack = () => ({
      programs: [looping],
      sites: [2, 1, 0].map((ordinal) => ({ program: 0, ordinal, call: 0 })),
    });
    const imported = (bytes: Uint8Array<ArrayBuffer>) =>
      WebAssembly.Module.imports(new WebAssembly.Module(bytes)).map((entry) => entry.module);
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    try {
      const plain = client(service);
      const unchecked = plain.generate(stack(), "test");
      expect(imported(unchecked)).not.toContain(RETIREMENT_IMPORT_MODULE);
      useRetirementChecks(retirementChecks, 0, 4, memory);
      const checked = client(service).generate(stack(), "test");
      expect(imported(checked)).toContain(RETIREMENT_IMPORT_MODULE);
      useRetirementChecks(undefined, 0, 4, memory);
      expect(plain.generate(stack(), "test")).toEqual(unchecked);
    } finally {
      useRetirementChecks(undefined, 0, 4, memory);
      service.terminate();
    }
  });

  it("reports a program it refuses", () => {
    const { service } = host();
    try {
      const plain = { key: "plain", bytes: EMPTY_MODULE };
      expect(() => client(service).generate({ programs: [plain], sites: [{ program: 0, ordinal: 0, call: 0 }] }, "test"))
        .toThrow(/rejected program plain: program has no .*resume_map section/);
    } finally {
      service.terminate();
    }
  });

  it("refuses every request on a host with no generator Worker", () => {
    const { service } = host(null);
    expect(() => client(service).generate(STACK(), "test")).toThrow(/runs no fork resume generator Worker/);
  });

  it("fails a request on a channel whose generator Worker died, and starts another", async () => {
    // The host here shares the test's thread, which a waiting client blocks,
    // so the generator dies before the request, not during it; the client's
    // check is the same either way.
    const { service, workers } = host();
    try {
      const doomed = client(service);
      doomed.prepare(STACK(), "test");
      expect(workers).toHaveLength(1);
      workers[0]!.terminate();
      await vi.waitFor(() => expect(Atomics.load(new Int32Array(service.status), 0)).toBe(1));
      expect(service.running).toBe(false);
      expect(() => doomed.generate(STACK(), "test")).toThrow(/generator Worker failed/);
      expect(WebAssembly.validate(doomed.generate(STACK(), "test"))).toBe(true);
      expect(workers).toHaveLength(2);
    } finally {
      service.terminate();
    }
  });

  it("sizes the response buffer the kernel worker checks", () => {
    expect(FORK_RESUME_RESPONSE_BYTES).toBe(FORK_RESUME_HEADER_BYTES + 128 * 1024);
  });
});

describe("fork resume generator memory", () => {
  it("serves any number of programs, one after another", () => {
    const programs = new ForkResumeGenerator(generator);
    let first: Uint8Array | undefined;
    // Each key is a new program to the generator, which holds 16. The memory
    // of those it dropped used to fill up at about the 1,200th.
    let maximum = 0;
    for (let index = 0; index < 4000; index++) {
      const key = `program-${index}`;
      programs.add({ ...program, key });
      const bytes = programs.generate([key], [{ program: 0, ordinal: 0, call: 0 }], "test");
      first ??= bytes;
      if (!Buffer.from(bytes).equals(Buffer.from(first))) throw new Error(`program ${index} differs`);
      if (index === ForkResumeGenerator.PROGRAMS) maximum = programs.maximumPages;
    }
    // It freed them, rather than starting over with more memory.
    expect(programs.maximumPages).toBe(maximum);
    expect(programs.size).toBe(ForkResumeGenerator.PROGRAMS);
  }, 60_000);

  it("keeps few large programs, but always those of the last stack", () => {
    // The program followed by a custom section as large as a compiler library.
    const large = new Uint8Array(200 * 1024 * 1024);
    large.set(program.bytes);
    let at = program.bytes.byteLength;
    large[at++] = 0;
    for (let shift = 0, size = large.byteLength - at - 5; shift < 5; shift++, size = Math.floor(size / 128)) {
      large[at++] = (size % 128) | (shift < 4 ? 0x80 : 0);
    }
    const programs = new ForkResumeGenerator(generator);
    const generate = (...keys: string[]) => {
      for (const key of keys) programs.add({ key, bytes: large });
      programs.generate(keys, keys.map((_, index) => ({ program: index, ordinal: 0, call: 0 })), "test");
    };
    generate("one");
    generate("two");
    expect([programs.has("one"), programs.has("two")]).toEqual([false, true]);
    generate("three", "four");
    expect([programs.size, programs.has("three"), programs.has("four")]).toEqual([2, true, true]);
  });
});
