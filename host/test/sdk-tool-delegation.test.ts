/**
 * SDK tool delegation: a Node host operator lets the guest's SDK compiler,
 * linker, archiver and symbol lister run as the build machine's native SDK
 * tool (docs/sdk-guide.md, "Running SDK tools natively").
 *
 * The same commands run on two machines with identical guest paths, one with
 * delegation and one without, and everything they produce must be the same
 * bytes: objects (with and without debug info), programs, archives, symbol
 * listings, dependency files, preprocessor output, diagnostics and exit
 * statuses. Programs built either way run in the guest, one that forks
 * included: each SDK instruments it as it links it. Delegated links
 * reuse the glue an earlier link of the same service compiled. Then: a command that
 * names a file off the host-backed mounts runs in the guest; commands the
 * mapping cannot translate are refused and never reach a host path outside
 * the mounts; a native tool that tries to read past them anyway (a symbolic
 * link, an `#include` of a host path) is stopped by its sandbox; and the
 * delegated process keeps guest process semantics (exit status, death by
 * signal, SIGINT, SIGKILL, standard streams, a closed output pipe, a terminal
 * on standard error, machine teardown).
 *
 * GNU hello 2.12.2 (`./configure && make`) is compared and timed when
 * KANDELO_GNU_HELLO_TARBALL names its release tarball (sha256 below).
 */
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import {
  existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import {
  createSourceOnlyBinarySnapshotSession,
  tryResolveBinaries,
} from "../src/binary-resolver";
import { NodeKernelHost, type NodeKernelHostOptions } from "../src/node-kernel-host";
import { parseGuestBuildArgs, validateGuestBuildRequest } from "../src/guest-build-request";
import {
  SDK_DRIVER_PROGRAMS,
  SdkToolDelegationService,
  copiedLinkTarget,
  validateSdkToolDelegationOptions,
  type SdkToolDecision,
} from "../src/sdk-tool-delegation";
import { partialGuestCompilerShell } from "./fixtures/guest-compiler-shell";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const nativeDriver = join(repoRoot, "sdk/.build/bin/kandelo-cc");

const artifactNames = ["kernel.wasm", "programs/wasm32/shell.kandelo-disk"];
const sourceOnly = process.env.WASM_POSIX_RESOLUTION_POLICY === "source-only-v1";
const artifacts = sourceOnly
  ? createSourceOnlyBinarySnapshotSession().snapshots(artifactNames, 512 * 1024 * 1024)
    .map((snapshot) => snapshot?.bytes ?? null)
  : tryResolveBinaries(artifactNames).map((path) =>
      path === null ? null : new Uint8Array(readFileSync(path)));
artifacts[1] ??= partialGuestCompilerShell(repoRoot, ["make", "gawk", "diffutils"]);
const available = artifacts.every((bytes) => bytes !== null);
if (!available && (sourceOnly || process.env.KANDELO_REQUIRE_GUEST_COMPILER === "1")) {
  throw new Error("Build the current kernel and browser-main-shell product before SDK tool delegation (or a partial shell image with kandelo-sdk-browser-bundle, make, gawk and diffutils)");
}

const HELLO_SHA256 = "5a9a996dc292cc24dcf411cee87e92f6aae5b8d13bd9c6819b4c7a9dce0818ab";
const helloTarball = process.env.KANDELO_GNU_HELLO_TARBALL;

const sources: Record<string, string> = {
  "hello.c": `#include <stdio.h>
#include <stdarg.h>
static int sum(int n, ...) { va_list ap; va_start(ap, n); int s = 0; while (n--) s += va_arg(ap, int); va_end(ap); return s; }
int main(void) { printf("hello %d %s\\n", sum(2, 1, 2), __FILE__); return 0; }
`,
  "util.c": "int util_value(int x) { return x * 3; }\n",
  "main.c": `#include <stdio.h>
int util_value(int);
int main(void) { printf("%d\\n", util_value(4)); return 0; }
`,
  "dep.h": "#define DEP_VALUE 5\n",
  "dep.c": "#include \"dep.h\"\n#include <stdio.h>\nint dep(void) { return DEP_VALUE; }\n",
  "bad.c": "int main(void) { return undeclared_name; }\n",
  // A program that forks: either SDK instruments it when it links it, so it
  // runs as linked (docs/sdk-guide.md, "Where instrumentation runs").
  "fork.c": `#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>
int main(void) {
  pid_t pid = fork();
  if (pid == 0) { write(1, "child\\n", 6); _exit(3); }
  int status = 0;
  waitpid(pid, &status, 0);
  printf("parent %d\\n", WEXITSTATUS(status));
  return 0;
}
`,
  "io.cpp": `#include <iostream>
#include <vector>
int main() { std::vector<int> v{1, 2, 3}; std::cout << v.size() << std::endl; return 0; }
`,
  // Big enough that its object overflows a one-block RLIMIT_FSIZE. The
// compile's standard error goes to /dev/null: a signal that ends the native
// clang makes LLVM print a crash report, which the guest's clang does not,
// and that report would itself run into the limit (docs/sdk-guide.md).
  "big.c": Array.from({ length: 200 }, (_, i) => `int f${i}(int x) { return x * ${i} + ${i * 7}; }`).join("\n") + "\n",
  "link.rsp": "-O2\nmain.c\nutil.c\n-o\nrsp.wasm\n",
  // Preprocessed output far larger than every buffer between the tool and
  // the guest, so a reader that stops early closes the pipe while the tool
  // is still writing, delegated or not.
  "wide.c": Array.from({ length: 200_000 }, (_, i) => `int wide_${i};`).join("\n") + "\n",
};

/** One shell script per comparison; every file it leaves is compared. */
const comparisonScript = String.raw`set -u
run() { "$@"; echo "status $?: $*" >> transcript; }
run cc -O2 -c hello.c -o hello.o
run cc -g -O0 -c hello.c -o hello-g.o
run cc -g -O0 -ffile-prefix-map="$PWD"=. -c "$PWD/hello.c" -o hello-map.o
run cc -O2 -fmacro-prefix-map="$PWD"=src "$PWD/hello.c" -o hello-map.wasm
run cc -O2 hello.c -o hello.wasm
run c++ -O2 io.cpp -o io.wasm
run cc -O2 -c util.c main.c
run wasm32posix-ar rc libsum.a util.o
run wasm32posix-ranlib libsum.a
wasm32posix-nm libsum.a main.o > symbols.txt; echo "status $?: nm" >> transcript
run cc -O2 main.o -L. -lsum -o archive.wasm
run cc -O2 -c "$PWD/util.c" -o "$PWD/abs-util.o"
run cc -O2 "$PWD/main.c" "$PWD/abs-util.o" -o "$PWD/abs.wasm"
run cc -MMD -MP -c dep.c -o dep.o
cc -M dep.c > dep.M; echo "status $?: cc -M" >> transcript
cc -E hello.c > hello.i; echo "status $?: cc -E" >> transcript
run cc @link.rsp
run cc -O2 fork.c -o fork.wasm
run cc fork.c -o fork-O0.wasm
cc -c bad.c 2> bad.err; echo "status $?: cc -c bad.c" >> transcript
(ulimit -f 1; cc -O0 -c big.c -o big.o 2> /dev/null; echo "status $?: fsize" >> transcript)
cc -E wide.c 2> wide.err | head -c 64 > wide.head; echo "status $PIPESTATUS: cc -E | head" >> transcript
for p in hello.wasm hello-map.wasm io.wasm archive.wasm abs.wasm rsp.wasm fork.wasm fork-O0.wasm; do ./$p >> runs.txt; echo "status $?: run $p" >> transcript; done
`;

const decisions: SdkToolDecision[] = [];
const scratch = mkdtempSync(join(tmpdir(), "kandelo-sdk-delegation-test-"));

function sha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

function arrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

interface Machine {
  host: NodeKernelHost;
  run(command: string, options?: { cwd?: string }): Promise<{ exitCode: number; stdout: string; stderr: string }>;
}

/** Boot a machine with `workspace` mounted at /work, as uid 1000. */
async function boot(workspace: string, delegate: boolean, extra: Partial<NodeKernelHostOptions> = {}): Promise<Machine> {
  const [kernel, shell] = artifacts as Uint8Array[];
  let stdout = "";
  let stderr = "";
  const host = new NodeKernelHost({
    // No lazy-asset options: the host serves the image's deferred programs
    // (the SDK, make, gawk, diff, ...) from this worktree's packages on first
    // use, as it does for a developer's partial image.
    rootfsImage: shell!,
    // Files a native tool creates take the mount's owner; the build user
    // owns the workspace, as it owns what it creates in the guest.
    extraMounts: [{ mountPoint: "/work", hostPath: workspace, exclusiveNativeWriters: true, uid: 1000, gid: 1000 }],
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    ...(delegate && {
      sdkToolDelegation: {
        programs: SDK_DRIVER_PROGRAMS,
        driver: nativeDriver,
        onDecision: (decision: SdkToolDecision) => decisions.push(decision),
      },
    }),
    ...extra,
  });
  await host.init(arrayBuffer(kernel!));
  return {
    host,
    async run(command, options = {}) {
      stdout = "";
      stderr = "";
      const { exit } = await host.spawnFromVfs("/bin/bash", ["bash", "-c", command], {
        env: ["PATH=/usr/bin:/bin", "HOME=/work", "USER=maker", "TMPDIR=/tmp", "LC_ALL=C", "SOURCE_DATE_EPOCH=1704067200"],
        cwd: options.cwd ?? "/work",
        uid: 1000,
        gid: 1000,
        stdin: new Uint8Array(),
      });
      return { exitCode: await exit, stdout, stderr };
    },
  };
}

function writeSources(dir: string): void {
  mkdirSync(dir, { recursive: true });
  for (const [name, text] of Object.entries(sources)) writeFileSync(join(dir, name), text);
}

/**
 * Every file under `dir`, by relative path, with its bytes' digest.
 * `config.log` records the names of clang's temporary files, which end in
 * six random hex digits on every run, delegated or not; only that suffix is
 * masked.
 */
function tree(dir: string): Map<string, string> {
  const files = new Map<string, string>();
  const walk = (path: string) => {
    for (const entry of readdirSync(path, { withFileTypes: true })) {
      const full = join(path, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.name === "config.log") {
        const text = readFileSync(full, "latin1").replace(/(\/tmp\/[A-Za-z0-9_.+]+-)[0-9a-f]{6}(\.[a-z]+)/g, "$1XXXXXX$2");
        files.set(relative(dir, full), sha256(Buffer.from(text, "latin1")));
      } else if (entry.isFile()) files.set(relative(dir, full), sha256(readFileSync(full)));
    }
  };
  walk(dir);
  return files;
}

/** Where two files first differ, for a failure report. */
function firstDifference(off: string, on: string): string {
  const a = readFileSync(off);
  const b = readFileSync(on);
  let at = 0;
  while (at < a.length && at < b.length && a[at] === b[at]) at++;
  const line = a.subarray(0, at).toString("latin1").split("\n").length;
  const excerpt = (bytes: Buffer) => JSON.stringify(bytes.subarray(Math.max(0, at - 80), at + 160).toString("latin1"));
  return `${off}: first differs at byte ${at} (line ${line})\n  off: ${excerpt(a)}\n  on:  ${excerpt(b)}`;
}

/**
 * Whether a native process has `marker` in its command line. The dev shell does
 * not put the system's ps on PATH, so fall back to its usual locations, as
 * the suite health reporter does.
 */
async function hasNativeProcess(marker: string): Promise<boolean> {
  for (const ps of ["ps", "/bin/ps", "/usr/bin/ps"]) {
    const child = spawn(ps, ["-axo", "command="], { stdio: ["ignore", "pipe", "inherit"] });
    const completed = new Promise<number | null>((resolve, reject) => {
      child.once("error", reject);
      child.once("close", resolve);
    });
    try {
      const matching = (async () => {
        let found = false;
        const lines = createInterface({ input: child.stdout, crlfDelay: Infinity });
        for await (const line of lines) found ||= line.includes(marker);
        return found;
      })();
      const [status, found] = await Promise.all([completed, matching]);
      if (status !== 0) throw new Error(`${ps} failed listing native processes (exit ${status})`);
      return found;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") continue;
      throw error;
    }
  }
  throw new Error("no ps program to list native processes with");
}

/** The machine's delegation service, for what only it can show: its glue cache. */
function delegationService(machine: Machine): Promise<SdkToolDelegationService> {
  const service = (machine.host as unknown as { sdkToolDelegation?: Promise<SdkToolDelegationService> })
    .sdkToolDelegation;
  if (service === undefined) throw new Error("the machine has no SDK tool delegation service");
  return service;
}

/** The published entries of a glue cache (crates/kandelo-cc/src/glue_cache.rs). */
function glueCacheEntries(cache: string): string[] {
  return readdirSync(cache).filter((name) => !name.startsWith("."));
}

async function eventually(check: () => boolean | Promise<boolean>, ms = 10_000): Promise<boolean> {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (await check()) return true;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  return check();
}

describe("copying the guest SDK", () => {
  it("keeps symbolic links inside the copy", () => {
    const root = "/usr/lib/kandelo/wasm32posix/sysroot";
    expect(copiedLinkTarget(root, `${root}/lib/libc.so`, "libc.a")).toBe("libc.a");
    expect(copiedLinkTarget(root, `${root}/lib/x.a`, `${root}/include/x.h`)).toBe("../include/x.h");
    expect(() => copiedLinkTarget(root, `${root}/lib/x.a`, "/etc/passwd")).toThrow(/points outside/);
    expect(() => copiedLinkTarget(root, `${root}/lib/x.a`, "../../../../../etc/passwd")).toThrow(/points outside/);
  });
});

let delegated: Machine | undefined;
let delegatedWork = "";

describe.skipIf(!available)("SDK tool delegation (Node host)", () => {
  beforeAll(() => {
    // The native SDK driver is a build-machine program, built with the
    // build machine's compiler.
    const env = { ...process.env };
    for (const key of ["CC", "CXX", "AR", "RANLIB", "NM", "LD", "CPP", "CFLAGS", "CXXFLAGS", "CPPFLAGS", "LDFLAGS"]) delete env[key];
    execFileSync("bash", [join(repoRoot, "scripts/build-kandelo-cc.sh"), "--if-stale"], { env, stdio: "pipe" });
  }, 600_000);

  afterAll(async () => {
    await delegated?.host.destroy();
    rmSync(scratch, { recursive: true, force: true });
  });

  it("validates operator options", async () => {
    expect(() => validateSdkToolDelegationOptions({ programs: [], driver: nativeDriver })).toThrow(/at least one/);
    // Which programs may be delegated is the native driver's decision, made
    // before the service listens.
    const unusedHost = {
      serveHostTcp: () => { throw new Error("the service must not listen"); },
      readDirFromVfs: () => { throw new Error("unused"); },
      readFileRangeFromVfs: () => { throw new Error("unused"); },
    };
    for (const program of ["/bin/sh", "/usr/bin/git"]) {
      await expect(SdkToolDelegationService.start(unusedHost, { programs: [program], driver: nativeDriver }, []))
        .rejects.toThrow(/does not name a delegable SDK tool/);
    }
    expect(() => validateSdkToolDelegationOptions({ programs: ["usr/bin/cc"], driver: nativeDriver }))
      .toThrow(/absolute guest path/);
    expect(() => validateSdkToolDelegationOptions({ programs: ["/usr/bin/cc"], driver: "kandelo-cc" }))
      .toThrow(/absolute host path/);
    const cli = parseGuestBuildArgs([
      "--kernel", "/k", "--image", "/i", "--workspace", "/w", "--timeout-ms", "1",
      "--source-date-epoch", "0", "--delegate-sdk-tools", "/d/kandelo-cc", "--", "/bin/sh",
    ]);
    expect(cli.request.delegateSdkTools).toEqual({ driver: "/d/kandelo-cc" });
    expect(validateGuestBuildRequest(cli.request).sdkDriver).toBe("/d/kandelo-cc");
    const off = parseGuestBuildArgs([
      "--kernel", "/k", "--image", "/i", "--workspace", "/w", "--timeout-ms", "1",
      "--source-date-epoch", "0", "--", "/bin/sh",
    ]);
    expect(validateGuestBuildRequest(off.request).sdkDriver).toBeUndefined();
  });

  it("builds the same bytes with and without delegation", async () => {
    const work = { off: join(scratch, "off"), on: join(scratch, "on") };
    const transcripts: Record<string, string> = {};
    let glueCache = "";
    for (const side of ["off", "on"] as const) {
      writeSources(join(work[side], "c"));
      const machine = await boot(work[side], side === "on");
      try {
        decisions.length = 0;
        const started = performance.now();
        const result = await machine.run(comparisonScript, { cwd: "/work/c" });
        console.log(`comparison script, delegation ${side}: ${Math.round(performance.now() - started)} ms`);
        expect(result.exitCode, result.stderr).toBe(0);
        transcripts[side] = readFileSync(join(work[side], "c/transcript"), "utf8");
        if (side === "on") {
          // Every SDK tool ran natively: no command here needs the guest.
          expect(decisions.filter((d) => !d.delegated)).toEqual([]);
          // One per SDK command in comparisonScript.
          expect(decisions).toHaveLength(22);
        }
        // Natively created files look to the guest as guest-created ones do.
        const modes = await machine.run("stat -c '%a %u %g %n' hello.o hello.wasm libsum.a dep.d", { cwd: "/work/c" });
        transcripts[`${side}-modes`] = modes.stdout;
        if (side === "on") {
          // The links shared the service's glue cache. Its entries: the C
          // glue of links that compile a source, which the C++ link reuses
          // too; the C glue of links of objects only, which declares the
          // thread slot differently; and the C++ glue.
          glueCache = (await delegationService(machine)).glueCache;
          expect(glueCacheEntries(glueCache)).toHaveLength(3);
        }
      } finally {
        await machine.host.destroy();
      }
    }
    // The cache was the service's, and went with it.
    expect(existsSync(glueCache)).toBe(false);
    expect(transcripts.on).toBe(transcripts.off);
    expect(transcripts.off).toMatch(/status 1: cc -c bad.c/);
    expect(transcripts.off).not.toMatch(/status 0: fsize/);
    // The compile met the closed pipe instead of finishing its output.
    expect(transcripts.off).not.toMatch(/status 0: cc -E \| head/);
    expect(transcripts["on-modes"]).toBe(transcripts["off-modes"]);
    expect(readFileSync(join(work.on, "c/runs.txt"), "utf8"))
      .toBe("hello 3 hello.c\nhello 3 src/hello.c\n3\n12\n12\n12\nchild\nparent 3\nchild\nparent 3\n");
    // The listings the native tools print name guest files only.
    for (const name of ["dep.d", "dep.M", "hello.i", "bad.err"]) {
      const text = readFileSync(join(work.on, "c", name), "utf8");
      expect(text, name).not.toContain(scratch);
    }
    expect(readFileSync(join(work.on, "c/dep.M"), "utf8")).toContain("/usr/lib/kandelo/wasm32posix/sysroot/include/stdio.h");
    const off = tree(join(work.off, "c"));
    const on = tree(join(work.on, "c"));
    const differing = [...off.keys()].filter((name) => on.get(name) !== off.get(name));
    for (const name of differing) console.log(firstDifference(join(work.off, "c", name), join(work.on, "c", name)));
    expect([...on.keys()].sort()).toEqual([...off.keys()].sort());
    expect(differing, "files that differ between the guest and the native SDK").toEqual([]);
  }, 1_800_000);

  it.skipIf(helloTarball === undefined)("configures and makes GNU hello 2.12.2 the same way", async () => {
    const tarball = readFileSync(helloTarball!);
    expect(sha256(tarball)).toBe(HELLO_SHA256);
    const timings: Record<string, number> = {};
    const trees: Record<string, Map<string, string>> = {};
    for (const side of ["off", "on"] as const) {
      const work = join(scratch, `hello-${side}`);
      mkdirSync(work, { recursive: true });
      execFileSync("tar", ["-xzf", helloTarball!, "-C", work]);
      // Kandelo recognition in the release's config.guess and config.sub.
      execFileSync("python3", [join(repoRoot, "sdk/src/refresh-gnu-config.py"), join(work, "hello-2.12.2")]);
      const machine = await boot(work, side === "on");
      try {
        decisions.length = 0;
        let started = performance.now();
        const configure = await machine.run("./configure > configure.log 2>&1", { cwd: "/work/hello-2.12.2" });
        timings[`configure-${side}`] = performance.now() - started;
        expect(configure.exitCode, readFileSync(join(work, "hello-2.12.2/configure.log"), "utf8").slice(-4000)).toBe(0);
        started = performance.now();
        const make = await machine.run("make > make.log 2>&1", { cwd: "/work/hello-2.12.2" });
        timings[`make-${side}`] = performance.now() - started;
        expect(make.exitCode, readFileSync(join(work, "hello-2.12.2/make.log"), "utf8").slice(-4000)).toBe(0);
        const greeting = await machine.run("./hello && ./hello -g bonjour", { cwd: "/work/hello-2.12.2" });
        expect(greeting.stdout).toBe("Hello, world!\nbonjour\n");
        if (side === "on") {
          const refused = decisions.filter((d) => !d.delegated);
          console.log(`hello: ${decisions.length - refused.length} delegated, ${refused.length} in the guest`);
          for (const d of refused) console.log(`  in the guest: ${d.name} ${d.args.join(" ")}: ${d.reason}`);
        }
      } finally {
        await machine.host.destroy();
      }
      trees[side] = tree(join(work, "hello-2.12.2"));
    }
    console.log(`GNU hello timings (ms): ${JSON.stringify(Object.fromEntries(
      Object.entries(timings).map(([k, v]) => [k, Math.round(v)])))}`);
    const differing = [...trees.off!.keys()].filter((name) => trees.on!.get(name) !== trees.off!.get(name));
    for (const name of differing) {
      console.log(firstDifference(
        join(scratch, "hello-off/hello-2.12.2", name), join(scratch, "hello-on/hello-2.12.2", name)));
    }
    expect([...trees.on!.keys()].sort()).toEqual([...trees.off!.keys()].sort());
    expect(differing, "hello files that differ between the guest and the native SDK").toEqual([]);
  }, 3_600_000);

  describe("one machine with delegation", () => {
    beforeAll(async () => {
      delegatedWork = join(scratch, "single");
      writeSources(join(delegatedWork, "c"));
      delegated = await boot(join(delegatedWork), true);
    }, 600_000);

    it("links with the glue an earlier link compiled, to the same bytes", async () => {
      // The service makes its cache when it first delegates a run; empty
      // it of what earlier tests' links left, so the first link compiles.
      const cache = (await delegationService(delegated!)).glueCache;
      if (existsSync(cache)) {
        for (const entry of readdirSync(cache)) rmSync(join(cache, entry), { recursive: true, force: true });
      }
      decisions.length = 0;
      const link = (output: string) => delegated!.run(`cc -O2 hello.c -o ${output}`, { cwd: "/work/c" });
      const first = await link("uncached.wasm");
      expect(first.exitCode, first.stderr).toBe(0);
      const entries = glueCacheEntries(cache);
      expect(entries).toHaveLength(1);
      const second = await link("cached.wasm");
      expect(second.exitCode, second.stderr).toBe(0);
      expect(decisions.map((d) => d.delegated)).toEqual([true, true]);
      expect(sha256(readFileSync(join(delegatedWork, "c/cached.wasm"))))
        .toBe(sha256(readFileSync(join(delegatedWork, "c/uncached.wasm"))));
      // The second link read its glue from the cache: with the entry's
      // objects replaced, the same link fails.
      const entry = join(cache, entries[0]!);
      for (const object of readdirSync(entry)) writeFileSync(join(entry, object), "not an object\n");
      const poisoned = await link("poisoned.wasm");
      expect(poisoned.exitCode).not.toBe(0);
      rmSync(entry, { recursive: true, force: true });
    }, 600_000);

    it("runs in the guest when a file is not on a host-backed mount", async () => {
      decisions.length = 0;
      const result = await delegated!.run(
        "set -e; mkdir -p /tmp/fallback; cp /work/c/hello.c /tmp/fallback/; cd /tmp/fallback; cc -O2 hello.c -o hello.wasm; ./hello.wasm",
      );
      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stdout).toBe("hello 3 hello.c\n");
      expect(decisions).toHaveLength(1);
      expect(decisions[0]).toMatchObject({ name: "cc", delegated: false });
      expect(decisions[0]!.reason).toMatch(/not on a host-backed mount/);
    }, 600_000);

    it("refuses what it cannot translate and never touches host paths outside the mounts", async () => {
      // A host directory beside the workspace, reachable from the workspace
      // only through a host symlink.
      const outside = join(scratch, "outside");
      mkdirSync(outside, { recursive: true });
      writeFileSync(join(outside, "sentinel"), "untouched\n");
      symlinkSync(outside, join(delegatedWork, "escape"));
      writeFileSync(join(delegatedWork, "c/plugin.so"), "");
      const before = tree(outside);
      decisions.length = 0;
      const commands = [
        "cc -c hello.c -o /work/escape/x.o",
        "cc -c /work/escape/../c/hello.c -o x1.o",
        "cc -fplugin=/work/c/plugin.so -c hello.c -o x2.o",
        "cc -B/work/c -c hello.c -o x3.o",
        "cc -include /etc/passwd -c hello.c -o x4.o",
        "cc @/work/c/missing.rsp",
        "cc -c hello.c -o ../../tmp/x5.o",
        "CPATH=/work/c cc -c hello.c -o x6.o",
        "cc -Xclang -load -Xclang /work/c/plugin.so -c hello.c -o x7.o",
        "wasm32posix-ar rcT thin.a hello.c",
        "cc --sysroot /work/c -c hello.c -o x8.o",
        "cc -c hello.c -o x9.o -dependency-file x9.d",
        "cc -c hello.c -o x10.o --serialize-diagnostics x10.dia",
        "cc -c hello.c -o x11.o -fnot-an-option x11.out",
        "cc -fdebug-prefix-map=/etc=/x -c hello.c -o x12.o",
        "cc -ffile-prefix-map=c=/x -c hello.c -o x13.o",
      ];
      for (const command of commands) await delegated!.run(command, { cwd: "/work/c" });
      expect(decisions.map((d) => [d.args.join(" "), d.delegated])).toEqual(
        commands.map((command) => [command.replace(/^CPATH=\S+ /, "").split(" ").slice(1).join(" "), false]),
      );
      for (const decision of decisions) expect(decision.reason, decision.args.join(" ")).toBeTruthy();
      expect(tree(outside)).toEqual(before);
      expect(existsSync(join(outside, "x.o"))).toBe(false);
    }, 600_000);

    it("confines the native tool to the mounts, the SDK and the toolchain", async () => {
      // Host files the guest cannot reach, named from the workspace through
      // a host symlink and an absolute host path. The commands' arguments
      // name only workspace files, so they run natively, in the sandbox.
      const secrets = join(scratch, "secrets");
      mkdirSync(secrets, { recursive: true });
      writeFileSync(join(secrets, "secret.h"), "int leaked_secret_value;\n");
      symlinkSync(join(secrets, "secret.h"), join(delegatedWork, "c/linked.h"));
      writeFileSync(join(delegatedWork, "c/through-link.c"), "#include \"linked.h\"\n");
      writeFileSync(join(delegatedWork, "c/absolute.c"), `#include "${join(secrets, "secret.h")}"\n`);
      writeFileSync(join(delegatedWork, "c/embedded.c"), `const char s[] = {\n#embed "${join(secrets, "secret.h")}"\n};\n`);
      decisions.length = 0;
      const result = await delegated!.run(String.raw`
cc -E through-link.c; echo "status=$?"
cc -E absolute.c; echo "status=$?"
cc -std=c23 -E embedded.c; echo "status=$?"
`, { cwd: "/work/c" });
      expect(result.stdout + result.stderr).not.toContain("leaked_secret_value");
      // 105, 110: "in", the secret's first bytes, as #embed spells them.
      expect(result.stdout).not.toMatch(/\b105\s*,\s*110\b/);
      expect(result.stdout.match(/status=1/g)).toHaveLength(3);
      expect(decisions.map((d) => d.delegated)).toEqual([true, true, true]);
    }, 600_000);

    it("reports the native tool's exit status and keeps the guest's standard streams", async () => {
      const result = await delegated!.run(String.raw`
cc -c bad.c -o bad.o 2> err.txt; echo "status=$?"
grep -c "bad.c:1:" err.txt
printf 'int marker_x;\n' | cc -x c -E - | grep -c marker_x
cc -c bad.c 2>&1 >/dev/null | grep -c error:
printf 'keep\n' | { cc -c hello.c -o keep.o; cat; }
`, { cwd: "/work/c" });
      expect(result.stdout).toBe("status=1\n1\n1\n1\nkeep\n");
    }, 600_000);

    /**
     * Start `cc` reading a pipe that stays open, wait until its native
     * process runs, then send it `signal` from the guest shell. bash's
     * `wait` waits for the whole pipeline, so once the native process is
     * gone the script ends the pipe's writer, then waits.
     */
    async function signalWhileRunning(signal: string, marker: string, jobControl: boolean) {
      const flag = join(delegatedWork, "c", `.running-${marker}`);
      const pending = delegated!.run(String.raw`
${jobControl ? "set -m" : ""}
(echo $BASHPID > .writer-${marker}; exec sleep 120) | cc -x c -fsyntax-only -D${marker} - &
pid=$!
while [ ! -e .running-${marker} ]; do sleep 0.1; done
kill -${signal} $pid
while [ ! -e .gone-${marker} ]; do sleep 0.1; done
kill $(cat .writer-${marker})
wait $pid; echo "status=$?"
`, { cwd: "/work/c" });
      const running = await eventually(() => hasNativeProcess(marker), 120_000);
      writeFileSync(flag, "");
      const gone = await eventually(async () => !await hasNativeProcess(marker), 120_000);
      writeFileSync(join(delegatedWork, "c", `.gone-${marker}`), "");
      const result = await pending;
      return { running, gone, result };
    }

    it("delivers SIGINT and SIGTERM to the native tool and reports the signal through wait", async () => {
      for (const [signal, status] of [["INT", 130], ["TERM", 143]] as const) {
        const marker = `MARKER_${signal}_${process.pid}`;
        decisions.length = 0;
        // Job control, so the background job does not start with SIGINT
        // ignored, as an interactive shell runs it.
        const { running, gone, result } = await signalWhileRunning(signal, marker, true);
        expect(running).toBe(true);
        expect(gone).toBe(true);
        expect(result.stdout, result.stderr).toContain(`status=${status}`);
        expect(decisions.at(-1)).toMatchObject({ delegated: true, exit: { signal } });
      }
    }, 600_000);

    it("ends the native tool when the guest process is killed or the machine goes away", async () => {
      const killed = `MARKER_KILL_${process.pid}`;
      const { running, gone, result } = await signalWhileRunning("KILL", killed, false);
      expect(running).toBe(true);
      expect(gone).toBe(true);
      expect(result.stdout).toContain("status=137");

      const orphan = `MARKER_DESTROY_${process.pid}`;
      const work = join(scratch, "destroyed");
      writeSources(join(work, "c"));
      const machine = await boot(work, true);
      const { exit } = await machine.host.spawnFromVfs("/bin/bash", ["bash", "-c", `(sleep 600) | cc -x c -fsyntax-only -D${orphan} -`], {
        env: ["PATH=/usr/bin:/bin", "HOME=/work", "TMPDIR=/tmp"], cwd: "/work/c", uid: 1000, gid: 1000, stdin: new Uint8Array(),
      });
      void exit.catch(() => {});
      expect(await eventually(() => hasNativeProcess(orphan), 120_000)).toBe(true);
      await machine.host.destroy();
      expect(await eventually(async () => !await hasNativeProcess(orphan))).toBe(true);
    }, 600_000);
  });

  it("searches the guest's /usr/local unasked, delegated or not", async () => {
    // As a Unix compiler does, the guest's cc searches /usr/local/include
    // and /usr/local/lib without -I or -L (toolchain::LocalDirs in
    // crates/kandelo-cc). Delegated, the native tool must search the same
    // directories: at their host path when /usr/local is a host-backed
    // mount, and not at all, keeping the run in the guest, when the guest's
    // copy holds files the host cannot reach.
    const library = "int kdemo_value(void) { return 42; }\n";
    const program = "#include <stdio.h>\n#include <kdemo/kdemo.h>\nint main(void) { printf(\"kdemo %d\\n\", kdemo_value()); return 0; }\n";
    const install = String.raw`set -e
mkdir -p /usr/local/include/kdemo /usr/local/lib
printf 'int kdemo_value(void);\n' > /usr/local/include/kdemo/kdemo.h
cc -O2 -c kdemo.c -o kdemo.o
wasm32posix-ar rc /usr/local/lib/libkdemo.a kdemo.o
`;
    const build = "set -e; cc -O2 use.c -lkdemo -o use.wasm; ./use.wasm";
    const programs: Record<string, string> = {};
    for (const side of ["off", "on", "image"] as const) {
      const work = join(scratch, `local-${side}`);
      mkdirSync(join(work, "c"), { recursive: true });
      writeFileSync(join(work, "c/kdemo.c"), library);
      writeFileSync(join(work, "c/use.c"), program);
      const prefix = join(scratch, `local-${side}-prefix`);
      mkdirSync(prefix, { recursive: true });
      const machine = await boot(work, side !== "off", side === "image" ? {} : {
        extraMounts: [
          { mountPoint: "/work", hostPath: work, exclusiveNativeWriters: true, uid: 1000, gid: 1000 },
          { mountPoint: "/usr/local", hostPath: prefix, exclusiveNativeWriters: true, uid: 1000, gid: 1000 },
        ],
      });
      try {
        decisions.length = 0;
        if (side === "image") {
          // The image's /usr/local belongs to root.
          const { exit } = await machine.host.spawnFromVfs("/bin/bash", ["bash", "-c", `${install}chmod -R a+rX /usr/local`], {
            env: ["PATH=/usr/bin:/bin", "HOME=/work", "TMPDIR=/tmp", "LC_ALL=C"], cwd: "/work/c", uid: 0, gid: 0,
            stdin: new Uint8Array(),
          });
          expect(await exit).toBe(0);
        } else {
          const installed = await machine.run(install, { cwd: "/work/c" });
          expect(installed.exitCode, installed.stderr).toBe(0);
        }
        const before = decisions.length;
        const result = await machine.run(build, { cwd: "/work/c" });
        expect(result.exitCode, result.stderr).toBe(0);
        expect(result.stdout).toBe("kdemo 42\n");
        programs[side] = sha256(readFileSync(join(work, "c/use.wasm")));
        const link = decisions.slice(before);
        if (side === "on") {
          expect(decisions.filter((d) => !d.delegated)).toEqual([]);
          expect(link).toHaveLength(1);
        }
        if (side === "image") {
          // The run needs the guest's /usr/local, which the host cannot see.
          expect(link).toMatchObject([{ name: "cc", delegated: false }]);
          expect(link[0]!.reason).toMatch(/the guest's \/usr\/local\/(include|lib) holds files/);
        }
      } finally {
        await machine.host.destroy();
      }
    }
    expect(programs.on).toBe(programs.off);
    expect(programs.image).toBe(programs.off);
  }, 1_800_000);

  it("gives the native tool terminals where the guest has them", async () => {
    const outputs: Record<string, string> = {};
    for (const side of ["off", "on"] as const) {
      const work = join(scratch, `terminal-${side}`);
      writeSources(join(work, "c"));
      let output = "";
      const machine = await boot(work, side === "on", {
        onPtyOutput: (_pid, bytes) => { output += new TextDecoder().decode(bytes); },
      });
      try {
        decisions.length = 0;
        const { exit } = await machine.host.spawnFromVfs("/bin/bash", ["bash", "-c", "cc -c bad.c -o bad.o; echo status=$?"], {
          env: ["PATH=/usr/bin:/bin", "HOME=/work", "TMPDIR=/tmp", "LC_ALL=C", "TERM=xterm-256color"],
          cwd: "/work/c", uid: 1000, gid: 1000, pty: true, ptyCols: 50, ptyRows: 20,
        });
        expect(await exit).toBe(0);
        if (side === "on") expect(decisions).toMatchObject([{ delegated: true, exit: { status: 1 } }]);
      } finally {
        await machine.host.destroy();
      }
      outputs[side] = output;
    }
    // Colours and the window's width: the compiler saw terminals, of the
    // same size.
    expect(outputs.off).toContain("\x1b[");
    expect(outputs.off, "wrapped to 50 columns").not.toContain("identifier 'undeclared_name'");
    expect(outputs.on).toBe(outputs.off);
  }, 600_000);

  it("is off by default: the guest connects to no service", async () => {
    const work = join(scratch, "default");
    writeSources(join(work, "c"));
    decisions.length = 0;
    const machine = await boot(work, false);
    try {
      const marker = `MARKER_DEFAULT_${process.pid}`;
      let seen = false;
      let done = false;
      const pending = machine.run(`cc -O2 -D${marker} hello.c -o hello.wasm && ./hello.wasm`, { cwd: "/work/c" })
        .finally(() => { done = true; });
      while (!done) {
        seen ||= await hasNativeProcess(marker);
        await new Promise((resolve) => setTimeout(resolve, 50));
      }
      const result = await pending;
      expect(result.stdout, result.stderr).toBe("hello 3 hello.c\n");
      expect(seen, "a native process ran the compile").toBe(false);
      expect(decisions).toEqual([]);
      expect(statSync(join(work, "c/hello.wasm")).size).toBeGreaterThan(0);
    } finally {
      await machine.host.destroy();
    }
  }, 600_000);
});
