/**
 * On-demand fork resume, end to end: fork fixtures built with
 * `wasm-fork-instrument --resume on-demand` run through the kernel's resume
 * generator instead of in-body replay.
 *
 * The fixtures are fork-instrument-coverage's P-* and K-03 cases (a child
 * and its parent resuming, a fork from inside generated code, a deep
 * continuation, a fork from a pthread and from its cleanup handler, vfork),
 * a vfork child several frames deep, a pthread-forked child returning from
 * its start routine, a fork the kernel refuses after the frames were
 * saved, and P-11, whose frame storage runs out mid-capture: on demand the
 * frame it runs out at saves itself into the room kept for it and resumes
 * in place, and the fork returns ENOMEM. Last, fork sinks: the sink saves
 * itself and resumes itself and the frames below it in place after the fork,
 * and a child starts at the sink's frame.
 * See docs/plans/2026-12-18-on-demand-fork-resume-design.md.
 */
import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { readProgramFacts } from "./support/wasm-reader";
import { WPK_FORK_BOUNDARIES_SECTION } from "../src/generated/abi";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const ON_DEMAND = ["--resume", "on-demand", "--post-optimize", "none"];
const BUILD_TIMEOUT_MS = 120_000;
/** Ends a program that hangs, and shows its output. Not a measure of speed: a busy host system needs many times the usual second. */
const HANG_TIMEOUT_MS = 120_000;

interface Case {
  readonly name: string;
  readonly source: string | URL;
  readonly contains: readonly string[];
  readonly maxProcessMemoryBytes?: number;
  readonly maxProgramMemoryBytes?: number;
  /** The instrumenter must plan fork sinks (boundaries) for the fixture. */
  readonly sinks?: boolean;
  /** The engine stack of the program's Worker, instead of the host's 32 MiB. */
  readonly stackMb?: number;
}

const cases: readonly Case[] = [
  {
    name: "P-01 child and parent resume",
    source: "p_01_fork_main_thread.c",
    contains: ["PRE_FORK", "CHILD: pid=", "PARENT: child=", "PASS: P-01"],
  },
  {
    name: "P-03 child inherits a locked mutex",
    source: "p_03_fork_holding_mutex.c",
    contains: ["LOCKED", "PRE_FORK", "CHILD: trylock=EBUSY", "CHILD: unlocked", "PASS: P-03"],
  },
  {
    name: "P-07 a resumed child forks again from generated code",
    source: "p_07_recursive_fork.c",
    contains: [
      "PARENT: pre-fork-1",
      "CHILD: pre-fork-2",
      "GRANDCHILD: ok",
      "CHILD: child=",
      "PARENT: child=",
      "PASS: P-07",
    ],
  },
  {
    name: "P-10 a deep linked continuation",
    source: "p_10_deep_linked_continuation.c",
    contains: ["PRE_DEEP_FORK", "DEEP_CHILD: ok", "DEEP_PARENT: child=", "PASS: P-10"],
  },
  {
    name: "frames of a large function resume in code of their own",
    source: new URL("./fixtures/fork-large-frames.c", import.meta.url),
    contains: ["GRANDCHILD: ok", "CHILD: ok", "PARENT: ok"],
  },
  {
    name: "P-06 fork from a pthread",
    source: "p_06_fork_from_thread.c",
    contains: ["THREAD_STARTED", "PRE_FORK_THREAD", "CHILD_THREAD: ok", "PARENT_THREAD: child=", "PASS: P-06"],
  },
  {
    name: "K-03 fork from a pthread cleanup handler",
    source: "k_03_fork_in_pthread_cleanup.c",
    contains: ["THREAD_STARTED", "IN_CLEANUP arg=42", "PRE_FORK", "CHILD: ok", "PASS: K-03"],
  },
  {
    name: "a child forked from a pthread returns from its start routine",
    source: new URL("./fixtures/fork-thread-return.c", import.meta.url),
    contains: ["CHILD_THREAD: saved=42", "PARENT_THREAD: saved=42", "PASS"],
  },
  {
    name: "P-08 vfork",
    source: "p_08_vfork.c",
    contains: ["PRE_VFORK", "PARENT: child=", "PASS: P-08"],
  },
  {
    name: "a vfork child resumes from the parent's frames, and so does the parent",
    source: new URL("./fixtures/fork-vfork-deep.c", import.meta.url),
    contains: ["PRE_VFORK", "PARENT: sum=110", "PASS"],
  },
  {
    name: "a fork the kernel refuses resumes the parent with errno",
    source: new URL("./fixtures/fork-refused-resume.c", import.meta.url),
    contains: ["REFUSED: ", "saved=42", "RECOVERED", "PASS"],
    // A few of the fixture's 64 MiB copies fill it.
    maxProcessMemoryBytes: 400 * 1024 * 1024,
  },
  {
    name: "P-11 frame storage that runs out returns ENOMEM and keeps the parent",
    source: "p_11_fork_continuation_enomem.c",
    contains: [
      "ROOT_CONTINUATION_ENOMEM: ok",
      "ROOT_NO_PHANTOM_CHILD: ok",
      "ROOT_PARENT_USABLE: ok",
      "CONTINUATION_ENOMEM: ok",
      "NO_PHANTOM_CHILD: ok",
      "CONTINUATION_PAGE_REUSED: ok",
      "RECOVERY_CHILD: ok",
      "RECOVERY_PARENT: child=",
      "PASS: P-11",
    ],
    // The fixture fills its address space; keep that small.
    maxProgramMemoryBytes: 24 * 1024 * 1024,
  },
  {
    name: "fork sinks resume in place, and a sink-rooted child forks again",
    source: new URL("./fixtures/fork-sink.c", import.meta.url),
    contains: ["PRE_FORK", "SINK 1: 111", "SINK 2: 130", "SINK 3: 119", "VFORK_SINK: 158", "PASS"],
    sinks: true,
  },
  {
    name: "fork sinks that fork in a loop leave nothing on the stack",
    source: new URL("./fixtures/fork-sink-loop.c", import.meta.url),
    contains: ["PRE_FORK", "SUM 640", "PASS"],
    sinks: true,
    stackMb: 1,
  },
];

// Replay runs the same fixtures as the baseline: a case that fails there is
// a fixture problem, not an on-demand one.
const modes = [
  { mode: "replay", args: ["--resume", "replay"] },
  { mode: "on-demand", args: ON_DEMAND },
] as const;

// A wasm64 program carries 64-bit pointers through the frame accessors, the
// node links and the generated cursors; these cases cover each of those.
const wasm64Cases = cases.filter(({ name }) =>
  /^(P-01|P-07|P-10|P-06|P-08|frames of a large function) /.test(name) || name.startsWith("fork sinks"));

const runs = [
  ...modes.map((mode) => ({ ...mode, arch: "wasm32" as const, cases })),
  ...modes.map((mode) => ({ ...mode, arch: "wasm64" as const, cases: wasm64Cases })),
];

describe.each(runs)("$mode fork resume ($arch)", ({ mode, args, arch, cases }) => {
  it.each(cases)("$name", async ({ source, contains, maxProcessMemoryBytes, maxProgramMemoryBytes, sinks, stackMb }) => {
    const url = typeof source === "string"
      ? new URL(`../../programs/${source}`, import.meta.url)
      : source;
    const fixture = compileSdkFixture(
      url,
      [],
      { forkInstrument: true, forkInstrumentArgs: args, arch, timeout: BUILD_TIMEOUT_MS },
    );
    if (stackMb !== undefined) vi.stubEnv("KANDELO_NODE_WORKER_STACK_SIZE_MB", String(stackMb));
    try {
      const bytes = readFileSync(fixture.programPath);
      const module = new WebAssembly.Module(bytes);
      expect(readProgramFacts(bytes).resumesOnDemand).toBe(mode === "on-demand");
      if (sinks) {
        expect(WebAssembly.Module.customSections(module, WPK_FORK_BOUNDARIES_SECTION)).toHaveLength(1);
      }
      const result = await runCentralizedProgram({
        programPath: fixture.programPath,
        argv: ["fork-on-demand"],
        timeout: HANG_TIMEOUT_MS,
        useDefaultRootfs: false,
        maxProcessMemoryBytes,
        maxProgramMemoryBytes,
      });
      expect(result.exitCode, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`).toBe(0);
      for (const fragment of contains) expect(result.stdout).toContain(fragment);
    } finally {
      vi.unstubAllEnvs();
      fixture.cleanup();
    }
  }, BUILD_TIMEOUT_MS + HANG_TIMEOUT_MS + 30_000);
});
