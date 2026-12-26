/**
 * The SDK inside Kandelo builds what the build machine's SDK builds.
 *
 * Both SDKs run one driver (crates/kandelo-cc): natively on the build
 * machine, as a Kandelo program in kandelo-sdk.zip. That is what lets a Node
 * host run a guest's compiler, archiver or symbol lister natively (SDK tool
 * delegation, host/test/sdk-tool-delegation.test.ts): every tool it may
 * delegate is compared here. The guest's clang has the
 * compiler-facts plugin compiled in, and the guest ships the build machine's
 * Binaryen release. Both toolchains must produce identical objects, archives
 * and linked programs (with clang's post-link wasm-opt). A fork-capable
 * program the guest SDK links is instrumented at link, so it must be what
 * wasm-fork-instrument, with its default options, makes of the build
 * machine's link (docs/sdk-guide.md, "Where instrumentation runs"). For
 * shared libraries, compare the PIC objects, then load each library after
 * its normal preparation.
 * Every executable either side links carries the running kernel's
 * kandelo.abi.contract digest, so the host checks it instead of admitting
 * it as an unstamped legacy binary.
 *
 * Both sides compile against the sysroot and glue inside kandelo-sdk.zip: the
 * build machine's side extracts them and points the SDK at them, so the
 * comparison is of the two toolchains, not of two sysroots. The SDK maps
 * both locations to the same stable paths (/usr/src/kandelo-sdk/...).
 *
 * Out of scope: -g builds. DWARF records the compiler's resource directory,
 * which is a different path on each side. The guest SDK prepares shared
 * libraries at link time with a plugin's settings; the build machine's
 * package installer prepares them with the standalone instrumenter
 * (docs/sdk-guide.md), so their bytes are not compared.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

import {
  createSourceOnlyBinarySnapshotSession,
  tryResolveBinaries,
} from "../src/binary-resolver";
import { ABI_CONTRACT_SECTION, readWasmCustomSectionPayload } from "../src/constants";
import { NodeKernelHost } from "../src/node-kernel-host";
import { resolveImageOwnedLazyAsset } from "../src/vfs/vfs-asset-group-reference";
import { extractZipEntry, parseZipCentralDirectory } from "../../images/vfs/lib/zip";
import { SHELL_LAZY_BINARY_SPECS, shellLazyPlaceholderUrl } from "../../images/vfs/lib/init/shell-program-manifests";
import { SHELL_LAZY_ARCHIVE_SPECS } from "../../images/vfs/scripts/shell-lazy-archives";
import { partialGuestCompilerShell } from "./fixtures/guest-compiler-shell";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const hostCc = join(repoRoot, "sdk/bin/wasm32posix-cc");
const hostAr = join(repoRoot, "sdk/bin/wasm32posix-ar");

const utilityNames = ["coreutils", "grep", "sed"];
const utilitySpecs = utilityNames.map((name) =>
  SHELL_LAZY_BINARY_SPECS.find((spec) => spec.id === name)!);
const sdkSpec = SHELL_LAZY_ARCHIVE_SPECS.find((spec) => spec.id === "kandelo-sdk")!;
const artifactNames = [
  "kernel.wasm",
  "programs/wasm32/shell.kandelo-disk",
  sdkSpec.resolverPath,
  ...utilitySpecs.map((spec) => spec.resolverPath),
];
const sourceOnly = process.env.WASM_POSIX_RESOLUTION_POLICY === "source-only-v1";
const artifacts = sourceOnly
  ? createSourceOnlyBinarySnapshotSession().snapshots(artifactNames, 512 * 1024 * 1024)
    .map((snapshot) => snapshot?.bytes ?? null)
  : tryResolveBinaries(artifactNames).map((path) =>
      path === null ? null : new Uint8Array(readFileSync(path)));
artifacts[1] ??= partialGuestCompilerShell(repoRoot);
const available = artifacts.every((bytes) => bytes !== null);
if (!available && (sourceOnly || process.env.KANDELO_REQUIRE_GUEST_COMPILER === "1")) {
  throw new Error("Build the current kernel and browser-main-shell product before SDK equivalence (or a partial shell image with kandelo-sdk-browser-bundle)");
}

const sources: Record<string, string> = {
  "hello.c": `#include <stdio.h>
#include <assert.h>
static int add(int a, int b) { return a + b; }
int (*volatile op)(int, int) = add;
int main(int argc, char **argv) {
  assert(argc >= 1);
  printf("hello %d %s\\n", op(argc, 2), __FILE__);
  return 0;
}
`,
  "util.c": "int util_value(int x) { return x * 3; }\n",
  "main.c": `#include <stdio.h>
int util_value(int);
int main(void) { printf("%d\\n", util_value(4)); return 0; }
`,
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
  "thread.c": `#include <pthread.h>
#include <stdio.h>
static void *run(void *arg) { return arg; }
int main(void) {
  pthread_t t; void *r;
  pthread_create(&t, 0, run, (void *)7);
  pthread_join(t, &r);
  printf("%ld\\n", (long)r);
  return 0;
}
`,
  "lib.c": "int side_value(void) { return 42; }\n",
  "load.c": `#include <dlfcn.h>
#include <stdio.h>
int main(int argc, char **argv) {
  if (argc != 2) return 1;
  void *module = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
  if (!module) { fprintf(stderr, "%s\\n", dlerror()); return 2; }
  int (*value)(void) = (int (*)(void))dlsym(module, "side_value");
  if (!value) { fprintf(stderr, "%s\\n", dlerror()); return 3; }
  printf("%d\\n", value());
  return dlclose(module);
}
`,
  "io.cpp": `#include <iostream>
#include <vector>
struct Base { virtual int f() const { return 1; } virtual ~Base() {} };
struct Derived : Base { int f() const override { return 2; } };
int main() {
  std::vector<int> v{1, 2, 3};
  Derived d; const Base &b = d;
  std::cout << v.size() << " " << b.f() << std::endl;
  return 0;
}
`,
  // C++ exceptions with no flag from the caller: the SDK supplies what
  // Wasm exception handling needs (docs/sdk-guide.md, "C++ exceptions").
  "throw.cpp": `#include <cstdio>
#include <stdexcept>
#include <vector>
struct Guard { int &n; ~Guard() { n++; } };
static void fail(int &n) { Guard g{n}; throw std::runtime_error("thrown"); }
int main() {
  int unwound = 0;
  try { fail(unwound); } catch (const std::exception &e) { std::printf("%s %d\\n", e.what(), unwound); }
  try { std::vector<int>(1).at(5); } catch (const std::out_of_range &) { std::puts("out_of_range"); }
  return 0;
}
`,
  "link.rsp": "-O2\nmain.c\nutil.c\n-o\nrsp.wasm\n",
  // The executable a program reports for itself (LLVM's getMainExecutable
  // relies on dladdr; clang starts its own compile jobs at that path).
  "self.c": `#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <unistd.h>
int main(void) {
  char exe[4096];
  Dl_info info;
  ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
  if (n < 0 || !dladdr((void *)main, &info)) return 1;
  exe[n] = 0;
  printf("%s\\n%s\\n", exe, info.dli_fname);
  return 0;
}
`,
};

interface Step {
  /** Tool: an SDK tool name. */
  tool: "cc" | "c++" | "ar" | "ranlib" | "nm";
  args: string[];
  /** Write the tool's standard output to this file. */
  stdout?: string;
}

interface Case {
  name: string;
  steps: Step[];
  /** Files whose bytes must match. */
  outputs: string[];
  /**
   * Fork-capable outputs: the guest SDK instruments them at link, and the
   * build machine's are compared after wasm-fork-instrument.
   */
  instrumentedAtLink?: string[];
  /** Run these programs inside Kandelo and expect this output. */
  runs?: { program: string; stdout: string }[];
}

const cases: Case[] = [
  { name: "compile-O2", steps: [{ tool: "cc", args: ["-O2", "-c", "hello.c", "-o", "hello.o"] }], outputs: ["hello.o"] },
  { name: "compile-O0", steps: [{ tool: "cc", args: ["-c", "hello.c", "-o", "hello.o"] }], outputs: ["hello.o"] },
  {
    name: "link-O2",
    steps: [{ tool: "cc", args: ["-O2", "hello.c", "-o", "hello.wasm"] }],
    outputs: ["hello.wasm"],
    runs: [{ program: "hello.wasm", stdout: "hello 3 hello.c\n" }],
  },
  { name: "link-O0", steps: [{ tool: "cc", args: ["hello.c", "-o", "hello.wasm"] }], outputs: ["hello.wasm"] },
  {
    name: "objects-and-archive",
    steps: [
      { tool: "cc", args: ["-O2", "-c", "util.c", "main.c"] },
      { tool: "ar", args: ["rc", "libutil3.a", "util.o"] },
      { tool: "ranlib", args: ["libutil3.a"] },
      { tool: "nm", args: ["libutil3.a", "main.o"], stdout: "symbols.txt" },
      { tool: "cc", args: ["-O2", "main.o", "-L.", "-lutil3", "-o", "archive.wasm"] },
    ],
    outputs: ["util.o", "main.o", "libutil3.a", "symbols.txt", "archive.wasm"],
    runs: [{ program: "archive.wasm", stdout: "12\n" }],
  },
  { name: "response-file", steps: [{ tool: "cc", args: ["@link.rsp"] }], outputs: ["rsp.wasm"] },
  { name: "pthread", steps: [{ tool: "cc", args: ["-O2", "-pthread", "thread.c", "-o", "thread.wasm"] }], outputs: ["thread.wasm"] },
  {
    name: "shared-library",
    steps: [
      { tool: "cc", args: ["-O2", "-fPIC", "-c", "lib.c", "-o", "lib.o"] },
      { tool: "cc", args: ["-O2", "-shared", "-fPIC", "lib.c", "-o", "lib.so"] },
    ],
    outputs: ["lib.o"],
  },
  {
    name: "cxx",
    // c++ links the C++ library by default; naming it again changes nothing.
    steps: [
      { tool: "c++", args: ["-O2", "io.cpp", "-o", "io.wasm"] },
      { tool: "c++", args: ["-O2", "io.cpp", "-lc++", "-lc++abi", "-o", "io-explicit.wasm"] },
    ],
    outputs: ["io.wasm", "io-explicit.wasm"],
    runs: [{ program: "io.wasm", stdout: "3 2\n" }],
  },
  {
    name: "cxx-exceptions",
    steps: [{ tool: "c++", args: ["-O2", "throw.cpp", "-o", "throw.wasm"] }],
    outputs: ["throw.wasm"],
    runs: [{ program: "throw.wasm", stdout: "thrown 1\nout_of_range\n" }],
  },
  {
    name: "fork",
    // Linked with its facts and code hash and clang's wasm-opt held back,
    // then instrumented: at -O2 with the wasm-opt clang schedules, at -O0
    // with the one it names.
    steps: [
      { tool: "cc", args: ["-O2", "fork.c", "-o", "fork.wasm"] },
      { tool: "cc", args: ["fork.c", "-o", "fork-O0.wasm"] },
    ],
    outputs: ["fork.wasm", "fork-O0.wasm"],
    instrumentedAtLink: ["fork.wasm", "fork-O0.wasm"],
    runs: [
      { program: "fork.wasm", stdout: "child\nparent 3\n" },
      { program: "fork-O0.wasm", stdout: "child\nparent 3\n" },
    ],
  },
  {
    name: "self-path",
    steps: [
      { tool: "cc", args: ["-O2", "self.c", "-o", "self.wasm"] },
      { tool: "cc", args: ["-O2", "self.c", "-ldl", "-o", "self-dl.wasm"] },
    ],
    outputs: ["self.wasm", "self-dl.wasm"],
    // -ldl retains fork as the activation owner for linked side modules.
    instrumentedAtLink: ["self-dl.wasm"],
    runs: [
      {
        program: "self.wasm",
        stdout: "/tmp/equivalence/self-path/self.wasm\n/tmp/equivalence/self-path/self.wasm\n",
      },
      {
        program: "self-dl.wasm",
        stdout: "/tmp/equivalence/self-path/self-dl.wasm\n/tmp/equivalence/self-path/self-dl.wasm\n",
      },
    ],
  },
];

function sha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

function abiContract(bytes: Uint8Array): string | null {
  const payload = readWasmCustomSectionPayload(arrayBuffer(bytes), ABI_CONTRACT_SECTION);
  return payload === null ? null : Buffer.from(payload).toString("hex");
}

/**
 * Each SDK stamps the executables it links (*.wasm here) with the program
 * ABI-contract digest the host compares with the running kernel's; an
 * executable without it runs unchecked, with the host's legacy-binary
 * warning. Objects, archives and shared libraries carry none.
 */
function contractFailure(
  side: string,
  output: string,
  bytes: Uint8Array,
  kernelContract: string,
): string | null {
  const contract = abiContract(bytes);
  const expected = output.endsWith(".wasm") ? kernelContract : null;
  return contract === expected
    ? null
    : `${side} ${output}: kandelo.abi.contract ${contract ?? "absent"}, expected ${expected ?? "absent"}`;
}

function arrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

/** Extract the zip's lib/kandelo/wasm32posix/ tree (sysroot, glue, config.site). */
function extractSdkData(zip: Uint8Array, destination: string): void {
  for (const entry of parseZipCentralDirectory(zip)) {
    // The sysroot (include, and lib apart from other programs' trees) and
    // the glue: the archive is mounted at /usr, whose include and lib are
    // the guest's wasm32 sysroot.
    const name = entry.fileName;
    const sysroot = name.startsWith("include/")
      || (name.startsWith("lib/") && !name.startsWith("lib/llvm/") && !name.startsWith("lib/kandelo/"));
    if (!sysroot && !name.startsWith("lib/kandelo/wasm32posix/")) continue;
    const path = join(destination, entry.fileName);
    if (entry.isDirectory) {
      mkdirSync(path, { recursive: true });
      continue;
    }
    mkdirSync(dirname(path), { recursive: true });
    const bytes = extractZipEntry(zip, entry);
    if (entry.isSymlink) symlinkSync(new TextDecoder().decode(bytes), path);
    else writeFileSync(path, bytes);
  }
}

function hostStep(step: Step, cwd: string, env: NodeJS.ProcessEnv): void {
  const program = step.tool === "cc" ? hostCc : step.tool === "ar" ? hostAr : join(repoRoot, `sdk/bin/wasm32posix-${step.tool}`);
  const stdout = execFileSync(program, step.args, { cwd, env, stdio: "pipe" });
  if (step.stdout !== undefined) writeFileSync(join(cwd, step.stdout), stdout);
}

function guestCommand(step: Step): string {
  const command = [`wasm32posix-${step.tool}`, ...step.args].map((word) => `'${word.replace(/'/g, "'\\''")}'`).join(" ");
  return step.stdout === undefined ? command : `${command} > '${step.stdout}'`;
}

function instrumentWasm(input: string, output: string): void {
  execFileSync("bash", [join(repoRoot, "scripts/run-wasm-fork-instrument.sh"), input, "-o", output], {
    stdio: "pipe",
  });
}

describe.skipIf(!available)("SDK equivalence: inside Kandelo and on the build machine", () => {
  it("builds the same bytes in both places", async () => {
    const [kernel, shell, sdk, ...utilities] = artifacts as Uint8Array[];
    const kernelContract = abiContract(kernel!);
    expect(kernelContract, "the kernel carries its ABI-contract digest").not.toBeNull();
    const contractFailures: string[] = [];
    const work = mkdtempSync(join(tmpdir(), "kandelo-sdk-equivalence-"));
    try {
      // --- The build machine ---
      const sdkData = join(work, "sdk");
      extractSdkData(sdk!, sdkData);
      const env = {
        ...process.env,
        WASM_POSIX_SYSROOT: sdkData,
        WASM_POSIX_GLUE_DIR: join(sdkData, "lib/kandelo/wasm32posix/glue"),
      };
      const hostOutputs = new Map<string, string>();
      for (const sample of cases) {
        const dir = join(work, "host", sample.name);
        mkdirSync(dir, { recursive: true });
        for (const [name, text] of Object.entries(sources)) writeFileSync(join(dir, name), text);
        for (const step of sample.steps) hostStep(step, dir, env);
        for (const output of sample.instrumentedAtLink ?? []) {
          instrumentWasm(join(dir, output), join(dir, output));
        }
        for (const output of sample.outputs) {
          const bytes = new Uint8Array(readFileSync(join(dir, output)));
          hostOutputs.set(`${sample.name}/${output}`, sha256(bytes));
          const failure = contractFailure("build machine", `${sample.name}/${output}`, bytes, kernelContract!);
          if (failure) contractFailures.push(failure);
        }
      }

      // --- Inside Kandelo ---
      let stdout = "";
      let stderr = "";
      const lazyBase = "https://kandelo.invalid/";
      const host = new NodeKernelHost({
        rootfsImage: shell!,
        rootfsLazyUrlBase: lazyBase,
        rootfsLazyAssetDirectory: lazyBase,
        rootfsLazyAssets: [{
          url: resolveImageOwnedLazyAsset(lazyBase, sdkSpec.archiveUrl)!,
          sha256: sha256(sdk!),
          size: sdk!.byteLength,
          bytes: sdk!,
        }, ...utilities.map((bytes, index) => ({
          url: resolveImageOwnedLazyAsset(lazyBase, shellLazyPlaceholderUrl(utilitySpecs[index]!))!,
          sha256: sha256(bytes),
          size: bytes.byteLength,
          bytes,
        }))],
        onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
        onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      });
      async function run(command: string) {
        stdout = "";
        stderr = "";
        const { exit } = await host.spawnFromVfs("/bin/bash", ["bash", "-lc", command], {
          env: ["PATH=/usr/bin:/bin", "HOME=/home/maker", "USER=maker", "TMPDIR=/tmp"],
          cwd: "/tmp",
          uid: 1000,
          gid: 1000,
          stdin: new Uint8Array(),
        });
        return { exitCode: await exit, stdout, stderr };
      }

      try {
        await host.init(arrayBuffer(kernel!));
        const mismatches: string[] = [];
        for (const sample of cases) {
          const dir = `/tmp/equivalence/${sample.name}`;
          const mkdir = await run(`mkdir -p ${dir}`);
          expect(mkdir.exitCode, mkdir.stderr + mkdir.stdout).toBe(0);
          for (const [name, text] of Object.entries(sources)) {
            await host.writeFileToVfs(`${dir}/${name}`, new TextEncoder().encode(text));
          }
          for (const step of sample.steps) {
            const result = await run(`set -eu\ncd ${dir}\n${guestCommand(step)}`);
            expect(result.exitCode, `${sample.name}: ${guestCommand(step)}\n${result.stderr}${result.stdout}`).toBe(0);
          }
          for (const output of sample.outputs) {
            const bytes = await host.readFileFromVfs(`${dir}/${output}`);
            expect(bytes, `${sample.name}/${output} missing inside Kandelo`).not.toBeNull();
            const key = `${sample.name}/${output}`;
            if (sha256(bytes!) !== hostOutputs.get(key)) mismatches.push(key);
            const failure = contractFailure("Kandelo", key, bytes!, kernelContract!);
            if (failure) contractFailures.push(failure);
          }
          for (const expected of sample.runs ?? []) {
            const executed = await run(`cd ${dir} && ./${expected.program}`);
            expect(executed.exitCode, `${sample.name}: ${executed.stderr}`).toBe(0);
            expect(executed.stdout).toBe(expected.stdout);
          }
        }
        const sharedDir = "/tmp/equivalence/shared-library";
        const hostLibrary = join(work, "host", "shared-library", "lib.so");
        const preparedHostLibrary = join(work, "prepared-host-lib.so");
        instrumentWasm(hostLibrary, preparedHostLibrary);
        await host.writeFileToVfs(`${sharedDir}/host-lib.so`, readFileSync(preparedHostLibrary));
        const loader = await run(`cd ${sharedDir} && wasm32posix-cc -O2 load.c -ldl -o load.wasm`);
        expect(loader.exitCode, loader.stderr).toBe(0);
        for (const library of ["lib.so", "host-lib.so"]) {
          const bytes = await host.readFileFromVfs(`${sharedDir}/${library}`);
          expect(bytes, `${library} missing inside Kandelo`).not.toBeNull();
          const failure = contractFailure("shared library", library, bytes!, kernelContract!);
          if (failure) contractFailures.push(failure);
          const result = await run(`cd ${sharedDir} && ./load.wasm ./${library}`);
          expect(result.exitCode, `${library}: ${result.stderr}`).toBe(0);
          expect(result.stdout, library).toBe("42\n");
        }
        expect(contractFailures, "ABI-contract stamps that differ from the kernel's").toEqual([]);
        expect(mismatches, "outputs that differ between the two SDKs").toEqual([]);
      } finally {
        await host.destroy();
      }
    } finally {
      rmSync(work, { recursive: true, force: true });
    }
  }, 3_600_000);
});
