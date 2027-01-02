import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, renameSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  buildContinuationArchive,
  CONTINUATION_INCLUDE,
} from "./support/local-continuation-fixtures";
import { stampFixtureAbiContract } from "./support/stamp-abi-contract";

/** The side modules' guest paths, in the order the programs take them. */
export const CONTINUATION_LIBRARIES = ["/lib/libfirst.so", "/lib/libsecond.so"] as const;

const forked = (pauses: number) =>
  `child pauses ${pauses} total 8005\nparent pauses ${pauses} total 8005\n`;

/** How each program runs: its mode argument, and what it prints. */
export const CONTINUATION_LIBRARY_CASES: readonly {
  readonly name: string;
  readonly mode?: string;
  /** Only the program that can fork has this mode. */
  readonly forks?: true;
  /** False for vfork, which shared-memory groups do not support. */
  readonly groupable?: false;
  readonly stdout: string;
}[] = [
  {
    name: "on two threads",
    stdout: ["main", "thread"].map((who) =>
      `${who} pauses 17 total 8005\n${who} pauses 24 total 8005\n`).join(""),
  },
  {
    name: "and in the same modules loaded again",
    mode: "close",
    stdout: ["before", "after"].map((who) =>
      `${who} pauses 17 total 8005\n${who} pauses 24 total 8005\n`).join(""),
  },
  {
    name: "beside a fork, in the child too",
    mode: "fork",
    forks: true,
    stdout: forked(12).repeat(4),
  },
  {
    name: "around a vfork",
    mode: "vfork",
    forks: true,
    groupable: false,
    stdout: "vfork pauses 12 total 8005\n".repeat(2),
  },
];

/**
 * continuation-through-library.cpp and its side modules, built as packages
 * build theirs. Shared by the Node test and the browser spec so both hosts
 * run the same bytes.
 */
export interface ContinuationLibraryFixture {
  /** Cannot fork. */
  readonly programPath: string;
  readonly forkingPath: string;
  /** Guest path -> host path of each side module. */
  readonly libraries: ReadonlyMap<string, string>;
  cleanup(): void;
}

export function buildContinuationLibraryFixture(
  instrumentArgs: readonly string[] = [],
): ContinuationLibraryFixture {
  const testDir = dirname(fileURLToPath(import.meta.url));
  const repoRoot = join(testDir, "../..");
  const outputRoot = join(repoRoot, "local-binaries", "test-fixtures");
  mkdirSync(outputRoot, { recursive: true });
  const buildDir = mkdtempSync(join(outputRoot, "continuation-library-"));
  const cleanup = (): void => rmSync(buildDir, { recursive: true, force: true });
  try {
    // Absolute path, never a bare `wasm32-kandelo-c++`: a bare name resolves
    // through PATH and can pick up a different worktree's SDK.
    const cxx = join(repoRoot, "sdk", "bin", "wasm32-kandelo-c++");
    const instrument = join(repoRoot, "scripts", "run-wasm-fork-instrument.sh");
    const build = (source: string, name: string, flags: readonly string[]): string => {
      const path = join(buildDir, name);
      execFileSync(cxx, [
        "-O2", "-nostdlib++", "-fwasm-exceptions", `-I${CONTINUATION_INCLUDE}`,
        `-I${join(repoRoot, "libc", "glue")}`, join(testDir, "fixtures", source), ...flags,
        "-o", path,
      ], { stdio: "pipe" });
      execFileSync(instrument, [...instrumentArgs, path, "-o", `${path}.out`], { stdio: "pipe" });
      renameSync(`${path}.out`, path);
      stampFixtureAbiContract(path);
      return path;
    };
    const archive = join(buildDir, "libkandelo-continuation.a");
    buildContinuationArchive(archive);
    const program = [
      archive, "-pthread", "-rdynamic",
      // The side modules' setjmp runtime, which a program only carries if it
      // names it.
      "-Wl,--export=__wasm_setjmp,--export=__wasm_setjmp_test,--export=__wasm_longjmp",
    ];
    return {
      programPath: build("continuation-through-library.cpp", "program.wasm", program),
      forkingPath: build("continuation-through-library.cpp", "forking.wasm", [...program, "-DFORKS", "-ldl"]),
      libraries: new Map(CONTINUATION_LIBRARIES.map((path, index) =>
        [path, build("continuation-library.cpp", `library${index}.so`, ["-shared", "-fPIC"])])),
      cleanup,
    };
  } catch (error) {
    cleanup();
    throw error;
  }
}
