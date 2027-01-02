import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir, totalmem } from "node:os";
import { extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { build, type Plugin } from "vite";
import { expect, test } from "../playwright-test";
import { browserRepositoryAliases } from "../browser-module-contract.mjs";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// A shell script starts hundreds of programs, two or three alive at a time.
// JavaScriptCore charges each process memory's whole 1 GiB maximum against a
// pool about as large as the host system's physical memory, and gives it back
// only when every Worker that held the memory has ended. If ended processes'
// Workers stay alive, fork fails with "Out of memory" after a few dozen
// programs (host/src/program/keep-reachable.ts describes how that happened). A
// program with a shared library is a case of its own: what its Worker keeps
// of the library kept the program too, twice
// (host/src/program/wasm-module-reflection.ts).
//
// WHY a production build and not the suite's development server: that failure
// was made by the bundler, which removed an object the Workers needed. Later
// it moved a function into its caller, whose scope then stayed. Code served
// unbundled never showed either.
const repository = resolve(import.meta.dirname, "../../..");
const page = resolve(import.meta.dirname, "fixtures/bundled-kernel.html");

/** Each round uses two process memories, the fork child's and exec's: at
 * least four times what a pool of this computer's size holds. */
const ROUNDS = Math.max(100, Math.ceil((2 * totalmem()) / 2 ** 30));

/** The page passes the kernel and image itself, so the defaults are absent. */
const withoutDefaultArtifacts: Plugin = {
  name: "without-default-artifacts",
  enforce: "pre",
  resolveId: (id) => /^@(kernel-wasm|rootfs-vfs)/.test(id) ? "\0absent-artifact" : null,
  load: (id) => id === "\0absent-artifact" ? "export default ''" : null,
};

const contentTypes: Record<string, string> = {
  ".html": "text/html", ".js": "text/javascript", ".wasm": "application/wasm",
};

const source = new URL("../../../host/test/fixtures/process-churn.c", import.meta.url);
const fixtures: ReturnType<typeof compileSdkFixture>[] = [];
let scratch: string | undefined;
let server: Server;
test.use({ serviceWorkers: "block" });
test.beforeAll(async () => {
  test.setTimeout(600_000);
  scratch = mkdtempSync(join(tmpdir(), "kandelo-churn-"));
  const library = join(scratch, "libchurn.so");
  execFileSync(join(repository, "sdk/bin/wasm32-kandelo-cc"), ["-shared", "-fPIC", "-O2", "-Wl,-soname,libchurn.so",
    fileURLToPath(new URL("churn-library.c", source)), "-o", `${library}.linked`], { stdio: "pipe" });
  execFileSync("bash", [join(repository, "scripts/run-wasm-fork-instrument.sh"), `${library}.linked`,
    "--entry", "env.fork", "-o", library], { stdio: "pipe" });
  fixtures.push(compileSdkFixture(source, [], { forkInstrument: true }));
  fixtures.push(compileSdkFixture(source,
    ["-DCHURN_LIBRARY", "-fkandelo-shared-libraries", `-L${scratch}`, "-lchurn"], { forkInstrument: true }));
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.mkdir("/usr", 0o755);
  image.mkdir("/usr/lib", 0o755);
  image.writeFile("/bin/churn", readFileSync(fixtures[0]!.programPath), 0o755);
  image.writeFile("/bin/churn-library", readFileSync(fixtures[1]!.programPath), 0o755);
  image.writeFile("/usr/lib/libchurn.so", readFileSync(library), 0o755);
  const files = new Map<string, Uint8Array>([
    ["/kernel.wasm", readFileSync(resolveBinary("kernel.wasm"))],
    ["/image", await image.saveImage()],
  ]);
  // As the app is built (vite.config.ts): terser, and each Worker in one file.
  // Unlike the app, terser may move functions into their callers here. Others
  // bundle the host package with its defaults, and it must hold there too.
  const built = await build({
    configFile: false,
    logLevel: "error",
    root: resolve(import.meta.dirname, "fixtures"),
    plugins: [withoutDefaultArtifacts],
    resolve: { alias: browserRepositoryAliases(repository) },
    build: { write: false, target: "esnext", minify: "terser", rollupOptions: { input: page } },
    worker: {
      format: "es",
      plugins: () => [withoutDefaultArtifacts],
      rollupOptions: { output: { inlineDynamicImports: true } },
    },
  });
  if (Array.isArray(built) || !("output" in built)) throw new Error("expected one build output");
  for (const file of built.output) {
    files.set(`/${file.fileName}`, Buffer.from(file.type === "chunk" ? file.code : file.source));
  }
  server = createServer((request, response) => {
    const path = new URL(request.url ?? "/", "http://127.0.0.1").pathname;
    const body = files.get(path);
    if (body === undefined) { response.writeHead(404).end(); return; }
    response.writeHead(200, {
      "Content-Type": contentTypes[extname(path)] ?? "application/octet-stream",
      "Cross-Origin-Opener-Policy": "same-origin",
      "Cross-Origin-Embedder-Policy": "require-corp",
    }).end(body);
  });
  await new Promise<void>((listening) => server.listen(0, "127.0.0.1", listening));
});
test.afterAll(async () => {
  for (const fixture of fixtures) fixture.cleanup();
  if (scratch) rmSync(scratch, { recursive: true, force: true });
  server?.closeAllConnections();
  await new Promise<void>((closed) => server ? server.close(() => closed()) : closed());
});

// The few rounds say within seconds what the many show in the end: whether each
// Worker ends.
for (const [rounds, often] of [[3, "a few times"], [ROUNDS, "again and again without limit"]] as const)
for (const program of ["churn", "churn-library"]) for (const directSyscalls of [true, false]) {
  test(`a bundled page starts ${program} ${often}, direct syscalls ${directSyscalls ? "on" : "off"}`, async ({ page }) => {
    test.setTimeout(300_000);
    await page.goto(`http://127.0.0.1:${(server.address() as AddressInfo).port}/bundled-kernel.html`);
    const result = await page.evaluate(async ({ program, rounds, directSyscalls }) => {
      const bytes = async (path: string) => (await fetch(path)).arrayBuffer();
      return await window.runBundledKernel({
        kernelWasm: await bytes("/kernel.wasm"),
        vfsImage: new Uint8Array(await bytes("/image")),
        directSyscalls,
        argv: [program, String(rounds)],
      });
    }, { program, rounds, directSyscalls });
    expect(result, JSON.stringify(result)).toEqual({ status: 0, workersEnded: true, stdout: `launched ${rounds}\n`, stderr: "" });
  });
}
