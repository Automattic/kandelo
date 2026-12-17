import { createReadStream, readFileSync, statSync } from "node:fs";
import { createServer } from "node:http";
import { fileURLToPath } from "node:url";
import { expect } from "@playwright/test";
import { opfsTest as test } from "./support/opfs-page";
import { tryResolveBinaries } from "../../../host/src/binary-resolver";
import {
  createSwiftCompilerImage, swiftCompileArgv, swiftCompilerEnv, swiftLinkArgv,
} from "../../../host/test/fixtures/swift-compiler";
import {
  extendedShellImage, imageLazyMembers, withGuestFiles,
} from "../../../host/test/fixtures/optional-shell-compilers";

// The guest Swift toolchain is the optional swift-browser-bundle package
// (swift.zip); the Kandelo C/C++ SDK archive and the guest wasm-fork-instrument
// come from their packages.
const [kernelPath] = tryResolveBinaries(["kernel.wasm"]);
const inputs = {
  kernel: kernelPath,
  sdk: process.env.KANDELO_SDK_ZIP,
  instrumenter: process.env.KANDELO_GUEST_FORK_INSTRUMENT,
  swift: process.env.KANDELO_SWIFT_BUNDLE,
};
// KANDELO_EXTENDED_SHELL=1 runs the same steps on the standard shell image
// built with the compiler (`./run.sh local-build --with-package-group
// compilers-extra`), its lazy archives served from this worktree's packages.
const repo = fileURLToPath(new URL("../../..", import.meta.url));
const fullImage = process.env.KANDELO_EXTENDED_SHELL === "1";
const extended = fullImage ? extendedShellImage(repo) : null;
const available = fullImage
  ? kernelPath !== undefined && extended?.optional.includes("swift-browser-bundle") === true
  : Object.values(inputs).every(Boolean);

test("guest Swift compiler compiles, links and runs a POSIX program", async ({ page, baseURL }) => {
  test.skip(!available, fullImage
    ? "requires the shell built with the optional Swift compiler"
    : "Set KANDELO_SWIFT_BUNDLE, KANDELO_SDK_ZIP and KANDELO_GUEST_FORK_INSTRUMENT");
  test.setTimeout(1_800_000);
  page.on("console", message => console.log(`[swift browser ${message.type()}] ${message.text()}`));
  page.on("pageerror", error => console.error(`[swift browser pageerror] ${error.message}`));
  page.on("crash", () => console.error("[swift browser] page crashed"));
  const read = (path: string) => Uint8Array.from(readFileSync(path));
  let image: Uint8Array;
  let assets: Array<{ url: string; bytes: Uint8Array }> = [];
  // Full-image mode: each kandelo-lazy reference is read from its published
  // package member when the guest asks for it.
  const members = new Map<string, string>();
  if (fullImage) {
    image = await withGuestFiles(read(extended!.path), [{
      path: "/home/maker/posix.swift", bytes: read(fileURLToPath(new URL("../../../sdk/swift/test/posix.swift", import.meta.url))),
      uid: 1000, gid: 1000,
    }]);
    for (const [uri, path] of imageLazyMembers(repo, image)) members.set(uri, path);
  } else {
    ({ image, assets } = await createSwiftCompilerImage(read(inputs.swift!), read(inputs.sdk!),
      read(inputs.instrumenter!)));
  }
  const memberPaths = new Map([...members].map(([uri], index) => [`/member/${index}`, members.get(uri)!]));
  // Large toolchain downloads take the real HTTP path, as in a deployed image.
  const payloads = new Map<string, Uint8Array>([
    ["/kernel.wasm", read(inputs.kernel!)], ["/image.vfs", image],
    ...assets.map(asset => [new URL(asset.url).pathname, asset.bytes] as [string, Uint8Array]),
  ]);
  const server = createServer((request, response) => {
    const pathname = new URL(request.url ?? "/", "http://127.0.0.1").pathname;
    const member = memberPaths.get(pathname);
    if (member !== undefined && request.method !== "OPTIONS") {
      response.setHeader("Access-Control-Allow-Origin", "*");
      response.setHeader("Cross-Origin-Resource-Policy", "cross-origin");
      response.writeHead(200, { "Content-Type": "application/octet-stream", "Content-Length": statSync(member).size });
      if (request.method === "HEAD") response.end();
      else createReadStream(member).pipe(response);
      return;
    }
    const bytes = payloads.get(pathname);
    response.setHeader("Access-Control-Allow-Origin", "*");
    response.setHeader("Access-Control-Allow-Headers", "Range");
    response.setHeader("Access-Control-Allow-Methods", "GET, HEAD, OPTIONS");
    response.setHeader("Cross-Origin-Resource-Policy", "cross-origin");
    if (request.method === "OPTIONS") { response.writeHead(204); response.end(); return; }
    if (bytes === undefined) { response.writeHead(404); response.end(); return; }
    response.writeHead(200, { "Content-Type": "application/octet-stream", "Content-Length": bytes.byteLength });
    response.end(request.method === "HEAD" ? undefined : bytes);
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => { server.off("error", reject); resolve(); });
  });
  try {
    const address = server.address();
    if (address === null || typeof address === "string") throw new Error("Swift asset server has no TCP address");
    const origin = `http://127.0.0.1:${address.port}`;
    const lazyUrlMap = Object.fromEntries([
      ...assets.map(asset => [asset.url, origin + new URL(asset.url).pathname]),
      ...[...members.keys()].map((uri, index) => [uri, `${origin}/member/${index}`]),
    ]);
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const modulePath = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
    const commands: Array<[string, string[]]> = [
      ["/usr/bin/swift-frontend", ["swift-frontend", "--version"]],
      ["/usr/bin/swift-frontend", swiftCompileArgv("posix.swift", "posix.o", "posix")],
      ["/usr/bin/wasm32posix-cc", swiftLinkArgv(["posix.o"], "posix.wasm")],
      ["/home/maker/posix.wasm", ["posix"]],
    ];
    const results = await page.evaluate(async ({ moduleUrl, kernelUrl, imageUrl, lazyUrlMap, commands, env, persistent }) => {
      const { BrowserKernel } = await import(moduleUrl);
      const host = new BrowserKernel({ kernelOwnedFs: true, maxTotalProcessMemoryBytes: 8 * 1024 ** 3 });
      const results: Array<{ exitCode: number; stdout: string; stderr: string; seconds: number }> = [];
      let sequence = 0;
      async function run(path: string, argv: string[]) {
        console.info("[swift acceptance] starting", argv.join(" "));
        const started = performance.now();
        let stdout = "", stderr = "";
        const id = `swift-browser-${++sequence}`;
        const { exit } = await host.spawnFromVfs(path, argv, {
          uid: 1000, gid: 1000, cwd: "/home/maker", env, ownedJob: { id, timeoutMs: 900_000 },
        });
        void exit.catch(() => {});
        let cursor = 0;
        const deadline = Date.now() + 930_000;
        const decoders = { stdout: new TextDecoder(), stderr: new TextDecoder() };
        for (;;) {
          const job = await host.readOwnedJob(id, cursor, 65536);
          if (job.expired) throw new Error("Swift guest output expired");
          for (const chunk of job.chunks) {
            const text = decoders[chunk.stream as "stdout" | "stderr"].decode(chunk.bytes, { stream: true });
            if (chunk.stream === "stdout") stdout += text;
            else stderr += text;
          }
          cursor = job.next;
          if (job.terminationObserved && !job.hasMore) {
            await host.releaseOwnedJob(id);
            stdout += decoders.stdout.decode(); stderr += decoders.stderr.decode();
            const seconds = (performance.now() - started) / 1000;
            results.push({ exitCode: job.exitCode, stdout, stderr, seconds });
            console.info("[swift acceptance] completed", job.exitCode, seconds.toFixed(1), stdout, stderr);
            if (job.exitCode !== 0) throw new Error(JSON.stringify(results));
            return;
          }
          if (Date.now() >= deadline) throw new Error("Swift guest command did not retire");
          if (!job.hasMore) await new Promise(resolve => setTimeout(resolve, 20));
        }
      }
      const name = `swift-${crypto.randomUUID()}`;
      try {
        // Toolchain files belong on disk: an ephemeral rootfs keeps every
        // hydrated archive member in the kernel's linear memory.
        await host.initFromImage({
          kernelWasm: await (await fetch(kernelUrl)).arrayBuffer(),
          vfsImage: new Uint8Array(await (await fetch(imageUrl)).arrayBuffer()), lazyUrlMap,
          ...(persistent ? { experimentalResizablePersistenceName: name, persistentComputerName: name } : {}),
        });
        for (const [path, argv] of commands) await run(path, argv);
        return results;
      } finally { await host.destroy(); }
    }, { moduleUrl: new URL(`/@fs/${modulePath}`, baseURL).href, kernelUrl: origin + "/kernel.wasm",
      imageUrl: origin + "/image.vfs", lazyUrlMap, commands, env: swiftCompilerEnv,
      persistent: process.env.KANDELO_SWIFT_EPHEMERAL !== "1" });
    expect(results[0]!.stdout).toContain("Target: wasm32-unknown-kandelo-musl");
    expect(results[3]).toMatchObject({ exitCode: 0 });
    expect(results[3]!.stdout).toContain("Swift ARC and POSIX pipe passed");
  } finally {
    await new Promise<void>((resolve, reject) => {
      server.close(error => error ? reject(error) : resolve());
      server.closeAllConnections();
    });
  }
});
