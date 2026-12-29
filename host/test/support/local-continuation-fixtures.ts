/**
 * Programs that use the SDK's guest-local continuation provider
 * (sdk/kandelo/continuation), built as a package builds them: the Rust static
 * library from its build-archive.sh, linked into a C program through
 * continuation.h, and lowered by wasm-fork-instrument. Shared by the Node
 * (host/test/local-continuation.test.ts) and browser
 * (apps/browser-demos/test/fork-on-demand-resume.spec.ts) suites.
 *
 * Every program exercises the dispatcher's stack switch, which the
 * shadow-stack check bounds by the thread's [__stack_limit, __stack_base]
 * window.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { stampFixtureAbiContract } from "./stamp-abi-contract";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const provider = join(root, "sdk/kandelo/continuation");

export interface ContinuationCase {
  readonly name: string;
  readonly source: string;
  readonly stdout: string;
  /** Compiler arguments the source needs. */
  readonly cflags?: readonly string[];
  /** Why the case does not apply to replay, when it does not. */
  readonly refusesReplay?: string;
  /** False for vfork, which shared-memory groups do not support. */
  readonly groupable?: false;
}

const fixture = (name: string) => join(root, "host/test/fixtures", name);

export const CONTINUATION_CASES: readonly ContinuationCase[] = [
  {
    name: "the provider's fixture: pthreads, fork and saved roots",
    source: join(provider, "test.c"),
    stdout: "compiled continuations ok\n",
  },
  {
    // No fork entry: the driver keeps it unoptimized, and the instrumenter
    // takes it, only because it carries continuations.
    name: "a program that does not fork, on the continuation's own stack",
    source: fixture("local-continuation-without-fork.c"),
    stdout: "enter 1 0 steps 2\n",
  },
  {
    name: "suspends in a tail call, in a program without fork",
    source: fixture("local-continuation-tail.c"),
    cflags: ["-mtail-call"],
    stdout: "parent 0 1 0 steps 1\n",
  },
  {
    name: "suspends in a tail call, also in a forked child",
    source: fixture("local-continuation-tail.c"),
    cflags: ["-mtail-call", "-DFORKS"],
    refusesReplay: "replay calls a function whose frame a tail call ended again from its start",
    stdout: "child 0 1 0 steps 1\nparent 0 1 0 steps 1\n",
  },
  {
    // One instrumentation serves both captures: the fork passes through the
    // running continuation, and each process can suspend it again.
    name: "a fork inside a running continuation; both processes resume it",
    source: fixture("local-continuation-fork-inside.c"),
    stdout: "child steps 4\nparent steps 4\n",
  },
  {
    name: "a fork inside a running continuation whose functions are large",
    source: fixture("local-continuation-fork-inside.c"),
    cflags: ["-DLARGE"],
    stdout: "child steps 4\nparent steps 4\n",
  },
  {
    name: "a fork inside a nested continuation; both processes suspend and finish both",
    source: fixture("local-continuation-fork-nested.c"),
    stdout: "child inner 3 outer 2\nparent inner 3 outer 2\n",
  },
  {
    // The child is a new instance in the parent's memory.
    name: "a vfork child that resumes a continuation the parent goes on resuming",
    source: fixture("local-continuation-vfork.c"),
    stdout: "steps 123123123\nvfork inside ok\n",
    groupable: false,
  },
  {
    name: "vfork beside a continuation that holds an exception",
    source: fixture("local-continuation-vfork-references.cpp"),
    stdout: "cleaned 70 result 3141\nrefused\n",
    groupable: false,
  },
  {
    name: "callers that come back by a return or an exception, across suspends, a fork and an exit",
    source: fixture("local-continuation-callers.cpp"),
    stdout: "main value 28 suspends 11, jumped 1000 cleaned 8 suspends 6\nthread value 28 suspends 11, jumped 1000 cleaned 8 suspends 6\nchild value 1015 suspends 3\nparent value 2015 suspends 3\nexited 9\n",
  },
  {
    name: "what the saved callers of a running continuation hold is visited",
    source: fixture("local-continuation-visit-running.c"),
    refusesReplay: "replay brings every caller back at once, so none is saved while one runs",
    stdout: "suspended 1, running 0 1 0, result 42\n",
  },
  {
    name: "tail calls in a resumed function whose callers are still saved",
    source: fixture("local-continuation-callers-tail.c"),
    cflags: ["-mtail-call"],
    refusesReplay: "replay calls a function whose frame a tail call ended again from its start",
    stdout: "11101 11205 -105 11107 11212 calls 9 suspends 9\n",
  },
  {
    name: "references and an exception held across a suspend, also in a forked child",
    source: fixture("local-continuation-references.cpp"),
    stdout: "child steps 3 cleaned 30 result 3115\nparent steps 3 cleaned 30 result 3115\n",
  },
  {
    name: "references and an exception held across a suspend, on two threads of a program without fork",
    source: fixture("local-continuation-references-without-fork.cpp"),
    stdout: "main steps 3 cleaned 30 result 3115\nthread steps 3 cleaned 30 result 3115\n",
  },
];

/**
 * Programs built before `kandelo.continuation-resume.v3`, kept byte for byte
 * (fixtures/frozen/README.md). In those built before version 2, every saved
 * function comes back at once. Hosts keep running them all.
 */
export const FROZEN_CONTINUATION_PROGRAMS = [
  {
    name: "kandelo.fork-resume.v1",
    file: "whole-stack-continuations.wasm",
    sha256: "55266fe8a98cf86eec7b26852b4f403067d094d13be7877a32fb482dd5e3130f",
    groupedSha256: "c0b481415dd3c710f342faff271139483ab05428e9e0ff6d3482505b748c19ad",
    stdout: "child steps 3 cleaned 30 result 3115\nparent steps 3 cleaned 30 result 3115\n",
  },
  {
    name: "kandelo.continuation-resume.v1",
    file: "whole-stack-continuations-without-fork.wasm",
    sha256: "28f6a084a4e1a5e6bfde2d721987304af58be030af6e77d11ac5acb7f35925fe",
    groupedSha256: "03c046adf8433f1839c856598a90cd0ab561ad5768db5f68bfd60fe827b3d07a",
    stdout: "main steps 3 cleaned 30 result 3115\nthread steps 3 cleaned 30 result 3115\n",
  },
  {
    name: "kandelo.continuation-resume.v2",
    file: "frame-continuations.wasm",
    sha256: "39161baf4c52291fbbb5b02dfd192bcdc10609614cbfeeb8ea1dcd43e3d18be3",
    groupedSha256: "4810323da007b66ff369888a68d124c997b7942f7d6179ce20274647995b26ae",
    stdout: "child steps 3 cleaned 30 result 3115\nparent steps 3 cleaned 30 result 3115\n",
  },
] as const;

/**
 * The path of a frozen program, or of its variant for memory groups, whose
 * bytes must be the recorded ones.
 */
export function frozenContinuationProgram(
  frozen: (typeof FROZEN_CONTINUATION_PROGRAMS)[number],
  grouped = false,
): string {
  const file = grouped ? frozen.file.replace(/\.wasm$/, ".grouped.wasm") : frozen.file;
  const expected = grouped ? frozen.groupedSha256 : frozen.sha256;
  const path = fixture(`frozen/${file}`);
  const actual = createHash("sha256").update(readFileSync(path)).digest("hex");
  if (actual !== expected) throw new Error(`${file} is not the frozen program: sha256 ${actual}`);
  return path;
}

/** Where `continuation.h` is, for a compiler's `-I`. */
export const CONTINUATION_INCLUDE = provider;

/** Builds the provider's static library, as a package does, at `archive`. */
export function buildContinuationArchive(archive: string): void {
  // Cargo's target directory persists in the checkout for incremental
  // rebuilds; it holds only Cargo's build products.
  execFileSync("bash", [join(provider, "build-archive.sh"), "--out", archive], {
    cwd: root,
    stdio: "pipe",
    env: { ...process.env, CARGO_TARGET_DIR: join(root, "target/kandelo-continuation") },
  });
}

/** Builds `source` with the given extra wasm-fork-instrument arguments. */
export function buildContinuationProgram(
  source: string,
  instrumentArgs: readonly string[],
  cflags: readonly string[] = [],
) {
  const base = join(root, "target/host-fs-test-scratch");
  mkdirSync(base, { recursive: true });
  const scratch = mkdtempSync(join(base, "continuation-"));
  const cleanup = () => rmSync(scratch, { recursive: true, force: true });
  const archive = join(scratch, "libkandelo-continuation.a");
  const linked = join(scratch, "probe.linked.wasm");
  const programPath = join(scratch, "probe.wasm");
  const run = (command: string, args: string[]) =>
    execFileSync(command, args, { cwd: root, stdio: "pipe" });
  try {
    buildContinuationArchive(archive);
    // Absolute path, never a bare `wasm32posix-cc`: a bare name resolves
    // through PATH and can pick up a different worktree's SDK.
    const cxx = source.endsWith(".cpp");
    run(join(root, `sdk/bin/wasm32posix-${cxx ? "c++" : "cc"}`), [
      ...(cxx ? ["-nostdlib++", "-fwasm-exceptions"] : []),
      "-O2", "-pthread", ...cflags, `-I${provider}`, source, archive, "-o", linked,
    ]);
    run("bash", [
      join(root, "scripts/run-wasm-fork-instrument.sh"), ...instrumentArgs, linked, "-o", programPath,
    ]);
    stampFixtureAbiContract(programPath);
    return { programPath, cleanup };
  } catch (error) { cleanup(); throw error; }
}
