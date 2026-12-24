import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, renameSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  buildContinuationArchive,
  CONTINUATION_INCLUDE,
} from "./support/local-continuation-fixtures";
import { stampFixtureAbiContract } from "./support/stamp-abi-contract";

/**
 * Main programs that can dlopen but have no fork entry, built as the SDK
 * builds them without `-ldl`, and the side modules they load. Shared by the
 * Node test and the browser spec so both hosts run the same bytes.
 */
export interface NoForkDlopenFixture {
  /** Single-threaded main program: no-fork-dlopen-main.c. */
  readonly programPath: string;
  /** Threaded main program: no-fork-dlopen-threads.c. */
  readonly threadsPath: string;
  /**
   * no-fork-dlopen-main.c linked with -ldl and then
   * -Wl,--no-kandelo-fork-for-plugins, which declares that its plugins
   * never fork.
   */
  readonly declaredPath: string;
  /** Threaded, with guest-local continuations: no-fork-dlopen-continuation.c. */
  readonly continuationPath: string;
  /** The same program linked with -ldl, which keeps its fork entry. */
  readonly forkingContinuationPath: string;
  /**
   * The same program resumed by replay (`--resume=replay`), which cannot
   * suspend a side module's functions.
   */
  readonly replayContinuationPath: string;
  /** no-fork-dlopen-threads.c left uninstrumented. */
  readonly threadsRawPath: string;
  /** Guest path -> host path of each side module. */
  readonly libraries: ReadonlyMap<string, string>;
  /** `wasm-fork-instrument --sink-report` of each linked main program. */
  readonly sinkReports: {
    readonly program: string;
    readonly threads: string;
    readonly declared: string;
  };
  cleanup(): void;
}

/** Uninstrumented, never forks. */
export const NO_FORK_DLOPEN_PLAIN = "/lib/libplain.so";
/** Fork-instrumented as a package install instruments it, never forks. */
export const NO_FORK_DLOPEN_INSTRUMENTED = "/lib/libinstrumented.so";
/** Fork-instrumented with `--resume=replay`, never forks. */
export const NO_FORK_DLOPEN_REPLAY = "/lib/libreplay.so";
/** Fork-instrumented, calls fork. */
export const NO_FORK_DLOPEN_FORKS = "/lib/libforks.so";
/** Uninstrumented, calls fork. */
export const NO_FORK_DLOPEN_FORKS_RAW = "/lib/libforks-raw.so";

export function buildNoForkDlopenFixture(): NoForkDlopenFixture {
  const testDir = dirname(fileURLToPath(import.meta.url));
  const repoRoot = join(testDir, "../..");
  const outputRoot = join(repoRoot, "local-binaries", "test-fixtures");
  mkdirSync(outputRoot, { recursive: true });
  const buildDir = mkdtempSync(join(outputRoot, "no-fork-dlopen-"));
  const cleanup = (): void => rmSync(buildDir, { recursive: true, force: true });
  try {
    // Absolute path, never a bare `wasm32posix-cc`: a bare name resolves
    // through PATH and can pick up a different worktree's SDK.
    const cc = join(repoRoot, "sdk", "bin", "wasm32posix-cc");
    const instrument = join(repoRoot, "scripts", "run-wasm-fork-instrument.sh");
    const glueDir = join(repoRoot, "libc", "glue");
    const plugin = join(testDir, "fixtures", "no-fork-dlopen-plugin.c");

    const side = (name: string, defines: string[], entry: string[] | null): string => {
      const path = join(buildDir, name);
      execFileSync(cc, [
        "-shared", "-fPIC", "-O2", `-I${glueDir}`, ...defines, plugin, "-o", path,
      ], { stdio: "pipe" });
      if (entry !== null) {
        execFileSync(instrument, [...entry, path, "-o", `${path}.out`], { stdio: "pipe" });
        renameSync(`${path}.out`, path);
      }
      stampFixtureAbiContract(path);
      return path;
    };
    const libraries = new Map([
      [NO_FORK_DLOPEN_PLAIN, side("libplain.so", [], null)],
      [NO_FORK_DLOPEN_INSTRUMENTED, side("libinstrumented.so", [], [])],
      [NO_FORK_DLOPEN_REPLAY, side("libreplay.so", [], ["--resume=replay"])],
      [NO_FORK_DLOPEN_FORKS, side("libforks.so", ["-DPLUGIN_FORKS"], ["--entry", "env.fork"])],
      [NO_FORK_DLOPEN_FORKS_RAW, side("libforks-raw.so", ["-DPLUGIN_FORKS"], null)],
    ]);

    const main = (
      source: string,
      flags: string[],
      name = source,
      entry: string[] | null = [],
    ): { path: string; report: string } => {
      const path = join(buildDir, `${name}.wasm`);
      execFileSync(cc, ["-O2", join(testDir, "fixtures", `${source}.c`), ...flags, "-o", path], {
        stdio: "pipe",
      });
      const report = execFileSync(instrument, [path, "--sink-report"], {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
      });
      if (entry !== null) {
        execFileSync(instrument, [...entry, path, "-o", `${path}.out`], { stdio: "pipe" });
        renameSync(`${path}.out`, path);
      }
      stampFixtureAbiContract(path);
      return { path, report };
    };
    const program = main("no-fork-dlopen-main", []);
    const threads = main("no-fork-dlopen-threads", ["-pthread"]);
    const declared = main(
      "no-fork-dlopen-main",
      ["-ldl", "-Wl,--no-kandelo-fork-for-plugins"],
      "no-fork-dlopen-declared",
    );
    const threadsRaw = main("no-fork-dlopen-threads", ["-pthread"], "no-fork-dlopen-threads-raw", null);
    const continuationArchive = join(buildDir, "libkandelo-continuation.a");
    buildContinuationArchive(continuationArchive);
    const continuationFlags = ["-pthread", `-I${CONTINUATION_INCLUDE}`, continuationArchive];
    const continuation = main("no-fork-dlopen-continuation", continuationFlags);
    const forkingContinuation = main(
      "no-fork-dlopen-continuation",
      [...continuationFlags, "-ldl"],
      "fork-dlopen-continuation",
    );
    const replayContinuation = main(
      "no-fork-dlopen-continuation",
      continuationFlags,
      "replay-dlopen-continuation",
      ["--resume=replay"],
    );
    return {
      programPath: program.path,
      threadsPath: threads.path,
      declaredPath: declared.path,
      continuationPath: continuation.path,
      forkingContinuationPath: forkingContinuation.path,
      replayContinuationPath: replayContinuation.path,
      threadsRawPath: threadsRaw.path,
      libraries,
      sinkReports: {
        program: program.report,
        threads: threads.report,
        declared: declared.report,
      },
      cleanup,
    };
  } catch (error) {
    cleanup();
    throw error;
  }
}
