/**
 * The SDK's guest-local continuation provider (sdk/kandelo/continuation),
 * built as a package builds it: the Rust static library from its
 * build-archive.sh, linked into a C program through continuation.h, and
 * lowered by wasm-fork-instrument.
 *
 * Both programs exercise the dispatcher's stack switch, which the
 * shadow-stack check bounds by the thread's [__stack_limit, __stack_base]
 * window. The provider's own fixture also resumes on pthreads, forks inside
 * a continuation and visits saved roots. The second program never forks, so
 * the driver keeps it unoptimized only because it carries continuations,
 * and the instrumenter lowers it without the fork pass. The fork fixtures
 * check that one instrumentation serves both captures: a fork passes
 * through running continuations, and each process can suspend them again.
 *
 * Every program is instrumented both ways a fork-capable program can resume:
 * by replaying its own code, and by code generated on demand. The one that
 * never forks resumes by replay in both.
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const provider = join(repoRoot, "sdk/kandelo/continuation");
// Absolute path, never a bare `wasm32posix-cc`: a bare name resolves through
// PATH and can pick up a different worktree's SDK.
const cc = join(repoRoot, "sdk/bin/wasm32posix-cc");
const cxx = join(repoRoot, "sdk/bin/wasm32posix-c++");
const instrument = join(repoRoot, "scripts/run-wasm-fork-instrument.sh");
const buildArchive = join(provider, "build-archive.sh");
const temp = mkdtempSync(join(tmpdir(), "kandelo-continuation-"));
afterAll(() => rmSync(temp, { recursive: true, force: true }));

let providerArchive: string | undefined;
function buildProgram(resume: string, name: string, source: string): string {
  if (!providerArchive) {
    providerArchive = join(temp, "libkandelo-continuation.a");
    // Cargo's target directory persists in the checkout for incremental
    // rebuilds; it holds only Cargo's build products.
    execFileSync("bash", [buildArchive, "--out", providerArchive], {
      cwd: repoRoot,
      stdio: "pipe",
      env: { ...process.env, CARGO_TARGET_DIR: join(repoRoot, "target/kandelo-continuation") },
    });
  }
  const linked = join(temp, `${resume}-${name}.linked.wasm`);
  const program = join(temp, `${resume}-${name}.wasm`);
  const isCxx = source.endsWith(".cpp");
  execFileSync(isCxx ? cxx : cc, [
    ...(isCxx ? ["-nostdlib++", "-fwasm-exceptions"] : []),
    "-O2", "-pthread", `-I${provider}`, source, providerArchive, "-o", linked,
  ], { cwd: repoRoot, stdio: "pipe" });
  execFileSync("bash", [instrument, `--resume=${resume}`, linked, "-o", program], {
    cwd: repoRoot,
    stdio: "pipe",
  });
  return program;
}

describe.each(["replay", "on-demand"])("SDK guest-local continuations, resumed by %s", (resume) => {
  it("passes the provider's fixture: pthreads, fork and saved roots", async () => {
    const program = buildProgram(resume, "provider-fixture", join(provider, "test.c"));
    const result = await runCentralizedProgram({
      programPath: program,
      argv: ["continuation-test"],
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toBe("compiled continuations ok\n");
  }, 300_000);

  it("runs a program that does not fork on the continuation's own stack", async () => {
    const program = buildProgram(
      resume,
      "without-fork",
      join(repoRoot, "host/test/fixtures/local-continuation-without-fork.c"),
    );
    const result = await runCentralizedProgram({
      programPath: program,
      argv: ["continuation-without-fork"],
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toBe("enter 1 0 steps 2\n");
  }, 300_000);

  it("forks inside a running continuation; both processes resume it", async () => {
    const program = buildProgram(
      resume,
      "fork-inside",
      join(repoRoot, "host/test/fixtures/local-continuation-fork-inside.c"),
    );
    const result = await runCentralizedProgram({
      programPath: program,
      argv: ["continuation-fork-inside"],
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toBe("child steps 4\nparent steps 4\n");
  }, 300_000);

  it("forks inside a nested continuation; both processes suspend and finish both", async () => {
    const program = buildProgram(
      resume,
      "fork-nested",
      join(repoRoot, "host/test/fixtures/local-continuation-fork-nested.c"),
    );
    const result = await runCentralizedProgram({
      programPath: program,
      argv: ["continuation-fork-nested"],
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toBe("child inner 3 outer 2\nparent inner 3 outer 2\n");
  }, 300_000);

  it("holds references and an exception across a suspend, also in a forked child", async () => {
    const program = buildProgram(
      resume,
      "references",
      join(repoRoot, "host/test/fixtures/local-continuation-references.cpp"),
    );
    const result = await runCentralizedProgram({
      programPath: program,
      argv: ["continuation-references"],
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toBe(
      "child steps 3 cleaned 30 result 3115\nparent steps 3 cleaned 30 result 3115\n",
    );
  }, 300_000);
});
