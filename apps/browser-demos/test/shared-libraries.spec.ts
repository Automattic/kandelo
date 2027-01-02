import { expect, test } from "../playwright-test";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { sharedMemoryProgramPath } from "../../../host/src/program/shared-memory-program";
import { buildImage } from "../../../host/test/support/shared-library-computer";
import type { WasmModuleCacheStats } from "../../../host/src/kernel/wasm-module-cache";

// Programs linked against the same libraries share one compiled copy of each
// (host/src/kernel/shared-libraries.ts). host/test/shared-libraries.test.ts has the
// Node half and the failures.

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const out = mkdtempSync(join(repoRoot, ".scratch/shared-libraries-"));

test.beforeAll(() => {
  test.setTimeout(300_000);
  execFileSync("bash", [join(repoRoot, "host/test/fixtures/shared-libraries/build.sh"), out], {
    cwd: repoRoot, stdio: "pipe",
  });
});
test.afterAll(() => rmSync(out, { recursive: true, force: true }));

type TestRunnerWindow = Window & {
  __testRunnerReady?: boolean;
  __runTest(wasm: ArrayBuffer, argv: string[], timeoutMs: number, options: object): Promise<{
    exitCode: number; stdout: string; stderr: string; hostDiagnostics: unknown[];
    wasmModuleCacheStats?: WasmModuleCacheStats;
  }>;
};

test("programs linked against shared libraries share them", async ({ page }) => {
  await page.goto("/pages/test-runner/");
  await page.waitForFunction(() => (window as unknown as TestRunnerWindow).__testRunnerReady === true);
  const bytes = (name: string) => [...readFileSync(join(out, name))];
  const result = await page.evaluate(({ program, dataFiles }) =>
    (window as unknown as TestRunnerWindow).__runTest(
      new Uint8Array(program).buffer, ["program-a"], 60_000, { dataFiles, wasmModuleCacheStats: true },
    ), {
    program: bytes("program-a.wasm"),
    dataFiles: [
      { path: "/bin/program-b", data: bytes("program-b.wasm") },
      { path: "/usr/lib/libbase.so.1", data: bytes("libbase.so.1") },
      { path: "/usr/lib/libtop.so.1", data: bytes("libtop.so.1") },
    ],
  });
  expect(result).toMatchObject({ exitCode: 0, stderr: "", hostDiagnostics: [] });
  expect(result.stdout).toContain("program-b from-a: counter=5 calls=0 hook=-4 compute=30 events=base,top\n");
  expect(result.stdout).toContain("program-a passed\n");
  expect(result.wasmModuleCacheStats!.libraries).toEqual({ compiles: 2, live: 2 });
});

test("programs in a memory group share them", async ({ page }) => {
  test.setTimeout(120_000);
  const files: Record<string, string> = {};
  for (const [path, name] of [
    ["/bin/program-a", "program-a.wasm"], ["/bin/program-b", "program-b.wasm"],
    ["/usr/lib/libbase.so.1", "libbase.so.1"], ["/usr/lib/libtop.so.1", "libtop.so.1"],
  ] as const) {
    files[path] = join(out, name);
    const digest = createHash("sha256").update(readFileSync(files[path])).digest("hex");
    files[sharedMemoryProgramPath(digest)] = join(out, "grouped", name);
  }
  writeFileSync(join(out, "group.image"), await buildImage(files));
  writeFileSync(join(out, "kernel.wasm"), readFileSync(resolveBinary("kernel.wasm")));
  writeFileSync(join(out, "index.html"), "<!doctype html><title>Shared libraries in a memory group</title>");
  await page.goto(`/@fs${out}/index.html`);
  const result = await page.evaluate(async ({ root, out }) => {
    const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
    const [kernelWasm, vfsImage] = await Promise.all(["kernel.wasm", "group.image"]
      .map((name) => fetch(`/@fs${out}/${name}`).then((response) => response.arrayBuffer())));
    let output = "";
    const diagnostics: unknown[] = [];
    const append = (bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
    const host = new BrowserComputer({
      onStdout: (_pid: number, data: Uint8Array) => append(data), onStderr: (_pid: number, data: Uint8Array) => append(data), onHostDiagnostic: (event: unknown) => diagnostics.push(event),
    });
    try {
      await internals(host).start({ from: vfsImage, kernel: kernelWasm, transferImage: true });
      const codes: number[] = [];
      for (const name of ["program-a", "program-b"]) {
        const { exit } = await internals(host).spawn(`/bin/${name}`, [name], {
          memoryGroup: { create: { name: "test", memoryBytes: 4096 * 65536 }, joinExisting: true },
        });
        codes.push(await exit);
      }
      return { codes, output, diagnostics, libraries: (await internals(host).getWasmModuleCacheStats()).libraries };
    } finally { await host.destroy(); }
  }, { root: repoRoot, out });
  expect(result, JSON.stringify(result)).toMatchObject({
    codes: [0, 0], diagnostics: [], libraries: { compiles: 2, live: 2 },
  });
  expect(result.output).toContain("program-a passed\n");
});
