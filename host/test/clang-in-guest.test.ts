import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

import {
  createSourceOnlyBinarySnapshotSession,
  tryResolveBinaries,
} from "../src/shared/binary-resolver";
import { NodeComputer, internals, type AllNodeOptions, type InternalNodeStartOptions } from "../src/owner/node/computer";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import type { LazyDownloadEvent } from "../src/vfs/lazy-download-event";
import { guestCompileCommand, guestCompilerCases } from "./fixtures/in-guest-compiler";

// The kernel, shell, SDK and utilities have distinct package closures.
// Resolve each complete closure under the normal policy; SourceOnly captures
// bind the complete product set to one published generation.
const utilityPaths = ["coreutils", "grep", "sed"].map((name) =>
  `programs/wasm32/${name}/${name}.wasm`);
const artifactNames = [
  "kernel.wasm",
  "programs/wasm32/shell.kandelo-disk",
  "programs/wasm32/kandelo-sdk.zip",
  ...utilityPaths,
];
const sourceOnly = process.env.KANDELO_RESOLUTION_POLICY === "source-only-v1";
const snapshotSession = sourceOnly ? createSourceOnlyBinarySnapshotSession() : null;
const artifacts = snapshotSession
  ? snapshotSession.snapshots(artifactNames, 512 * 1024 * 1024)
    .map((snapshot) => snapshot?.bytes ?? null)
  : tryResolveBinaries(artifactNames).map((path) =>
      path === null ? null : new Uint8Array(readFileSync(path)));
const available = artifacts.length === artifactNames.length && artifacts.every((bytes) => bytes !== null);
if (!available && (sourceOnly || process.env.KANDELO_REQUIRE_GUEST_COMPILER === "1")) {
  throw new Error("Build the current kernel and browser-main-shell product before compiler acceptance");
}

// The shell's lazy SDK archive records its package-mirror path, which the
// lazy-asset directory resolves to `<directory>assets/programs/wasm32/...`.
const lazyBase = "https://kandelo.invalid/";
const sdkUrl = `${lazyBase}assets/programs/wasm32/kandelo-sdk.zip`;

function arrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

type GuestRun = (command: string) => Promise<{ exitCode: number; stdout: string; stderr: string }>;
type CompilerCase = typeof guestCompilerCases[number];

async function withGuest(
  start: Omit<InternalNodeStartOptions, "kernel">,
  onLazyDownload: AllNodeOptions["onLazyDownload"],
  check: (host: NodeComputer, run: GuestRun) => Promise<void>,
): Promise<void> {
  let stdout = "";
  let stderr = "";
  const decoder = new TextDecoder();
  const host = new NodeComputer({
    onStdout: (_pid, bytes) => { stdout += decoder.decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += decoder.decode(bytes); },
  }, {
    onLazyDownload,
  });
  try {
    await internals(host).start({ ...start, kernel: arrayBuffer(artifacts[0]!) });
    await check(host, async (command) => {
      stdout = "";
      stderr = "";
      const { exit } = await host.spawn("/bin/bash", ["bash", "-lc", command], {
        env: ["PATH=/usr/bin:/bin", "HOME=/home/maker", "USER=maker", "TMPDIR=/tmp"],
        cwd: "/tmp",
        uid: 1000,
        gid: 1000,
        stdin: new Uint8Array(),
      });
      const exitCode = await exit;
      return { exitCode, stdout, stderr };
    });
  } finally {
    await host.destroy();
  }
}

async function checkCompilerVersions(run: GuestRun): Promise<void> {
  for (const compiler of ["clang", "clang++"]) {
    const path = `/usr/bin/${compiler}`;
    const result = await run(`set -eu\ntest -x ${path}\ntest "$(command -v ${compiler})" = ${path}\n${compiler} --version`);
    expect(result.exitCode, `${path}: ${result.stderr}\n${result.stdout}`).toBe(0);
    expect(result.stdout).toMatch(/(?:clang|LLVM) version (\d+\.\d(?:\.\d)?)/);
    console.info(`${path}: ${result.stdout.split("\n")[0]}`);
  }
}

async function compileAndRun(
  host: NodeComputer,
  run: GuestRun,
  sample: CompilerCase,
  compiler: Parameters<typeof guestCompileCommand>[1] = sample.compiler,
): Promise<Uint8Array> {
  const output = sample.name;
  const command = guestCompileCommand(sample, compiler, output);
  console.info(`Guest compiler acceptance: compiling ${sample.name} with ${compiler}`);
  const compiled = await run(`set -eu\n${command}`);
  expect(compiled.exitCode, `${command}\n${compiled.stderr}\n${compiled.stdout}`).toBe(0);
  const wasm = await host.readFileFromVfs(`/tmp/${output}`);
  expect(wasm?.subarray(0, 4)).toEqual(new Uint8Array([0, 97, 115, 109]));
  const executed = await run(`/tmp/${output}${sample.args}`);
  expect(executed.exitCode, `${output}: ${executed.stderr}\n${executed.stdout}`).toBe(sample.exitCode);
  expect(executed.stdout).toContain(sample.output);
  console.info(`Guest compiler acceptance: ${output} compiled and ran`);
  return wasm!;
}

async function checkCompilerCase(host: NodeComputer, run: GuestRun, sample: CompilerCase): Promise<void> {
  const original = await compileAndRun(host, run, sample);
  if ("alias" in sample) {
    // Keep both paths identical so the byte comparison isolates the driver name.
    const alias = await compileAndRun(host, run, sample, sample.alias);
    expect(Buffer.from(alias).equals(original), `${sample.alias} and ${sample.compiler} output`).toBe(true);
  }
}

// strip removes symbols and debugging data, not what the loader needs to find
// a program's libraries and to run it. nm lists what the library offers, as on
// ELF systems also after strip.
async function checkStrippedProgram(run: GuestRun): Promise<void> {
  const result = await run([
    "set -eu", "mkdir /tmp/strip-test", "cd /tmp/strip-test",
    `printf 'int greetings = 1; const char *greeting(void) { return "stripped program OK"; }\\n' > greet.c`,
    `printf '#include <stdio.h>\\nconst char *greeting(void);\\nint main(void) { puts(greeting()); return 0; }\\n' > use.c`,
    "cc -g -fPIC -shared -o libgreet.so greet.c",
    "cc -g use.c -L. -lgreet -Wl,-rpath,/tmp/strip-test -o use",
    "strip use", "./use", "strip libgreet.so", "./use",
    "nm -D -j libgreet.so",
  ].join("\n"));
  expect(result.exitCode, `${result.stderr}\n${result.stdout}`).toBe(0);
  expect(result.stdout).toBe("stripped program OK\nstripped program OK\ngreeting\ngreetings\n");
}

describe.skipIf(!available)("base shell in-guest compiler", () => {
  it("fetches one deferred SDK archive on first use, then compiles and runs C and C++", async () => {
    const [, shell, sdk, ...utilities] = artifacts as Uint8Array[];
    const image = KandeloImageFs.create();
    image.loadImage(shell!);
    for (const path of [
      "/usr/bin/cc", "/usr/bin/c++", "/usr/bin/clang", "/usr/bin/clang++", "/usr/lib/llvm/bin/clang",
      "/usr/lib/llvm/bin/wasm-ld", "/usr/lib/llvm/bin/llvm-ar",
      "/usr/lib/llvm/bin/llvm-ranlib", "/usr/lib/llvm/bin/llvm-nm",
      "/usr/lib/libc.a",
      "/usr/include/c++/v1/vector",
    ]) {
      expect(image.isPathDeferred(path), `${path} must be a lazy reference in shell.kandelo-disk`).toBe(true);
    }

    const downloads: LazyDownloadEvent[] = [];
    const sdkDownloads = () => downloads.filter((event) => event.url === sdkUrl);
    const checkSdkDownload = () => {
      expect(sdkDownloads().map((event) => event.status).filter((status) => status !== "progress"))
        .toEqual(["started", "complete"]);
    };
    await withGuest({
      from: shell!,
      lazyFiles: {
        urlBase: lazyBase,
        assetDirectory: lazyBase,
        closedAssets: [{
          url: sdkUrl,
          bytes: sdk!,
        }, ...utilities.map((bytes, index) => ({
          url: `${lazyBase}assets/${utilityPaths[index]}`,
          bytes,
        }))],
      },
    }, (event) => { downloads.push(event); }, async (host, run) => {
      expect(await run("printf 'shell startup OK\\n'")).toMatchObject({
        exitCode: 0, stdout: "shell startup OK\n",
      });
      expect(sdkDownloads()).toEqual([]);
      await checkCompilerVersions(run);
      checkSdkDownload();

      for (const sample of guestCompilerCases) {
        await checkCompilerCase(host, run, sample);
        checkSdkDownload();
      }
    });
  // Each link runs the build machine's SDK jobs inside Kandelo: about eight
  // clang processes (traces, the glue compile, the link) at several seconds
  // of startup each, about 70 s per program on a busy host system.
  }, 1_800_000);
});

describe.skipIf(artifacts[0] === null)("resident build image in-guest compiler", () => {
  it("runs clang and clang++ with the same results as cc and c++", async () => {
    const imagePath = "programs/wasm32/kandelo-build-image.kandelo-disk";
    const [rootfsImage] = snapshotSession
      ? snapshotSession.snapshots([imagePath], 512 * 1024 * 1024).map((snapshot) => snapshot?.bytes)
      : tryResolveBinaries([imagePath]).map((path) => path === null ? null : new Uint8Array(readFileSync(path)));
    if (!rootfsImage) throw new Error("Build kandelo-build-image before compiler acceptance");

    const downloads: LazyDownloadEvent[] = [];
    await withGuest({ from: rootfsImage }, (event) => { downloads.push(event); }, async (host, run) => {
      await checkCompilerVersions(run);
      for (const sample of guestCompilerCases.filter((sample) => "alias" in sample)) {
        await checkCompilerCase(host, run, sample);
      }
      await checkStrippedProgram(run);
    });
    expect(downloads).toEqual([]);
  }, 900_000);
});
