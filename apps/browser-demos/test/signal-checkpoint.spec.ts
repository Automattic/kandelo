import { test, expect } from "../playwright-test";
import { readFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { basename, join, resolve } from "node:path";
import { build } from "esbuild";
import { resolveBinary } from "../../../host/src/binary-resolver";
import {
  signalCheckpointImage, signalCheckpointMarkers, signalCheckpointPrograms,
} from "../../../host/test/fixtures/signal-checkpoint-image";

const root = resolve(import.meta.dirname, "../../..");
let server: Server | undefined;
let base: string;

async function bundleBrowserHost() {
  const modules = [
    "browser-kernel-host", "browser-kernel-worker-entry", "worker-entry-browser",
    "program-policy-browser-worker", "linux/browser-worker", "kgpu/gpu-worker",
  ];
  return build({
    entryPoints: Object.fromEntries(modules.map((name) => [basename(name), join(root, `host/src/${name}.ts`)])),
    outdir: "signal-checkpoint-fixture", write: false, bundle: true, format: "esm", platform: "browser", target: "es2022",
    define: { "import.meta.env.BASE_URL": '"/"' },
    plugins: [{
      name: "fixture-asset-urls",
      setup(plugin) {
        plugin.onResolve({ filter: /\?worker&url$/ }, ({ path }) => ({
          path: basename(path.split("?")[0], ".ts") + ".js",
          namespace: "fixture-url",
        }));
        plugin.onResolve({ filter: /^@(?:kernel-wasm|rootfs-vfs)\?url$/ }, ({ path }) => ({
          path: path.startsWith("@kernel") ? "kernel.wasm" : "rootfs.vfs",
          namespace: "fixture-url",
        }));
        plugin.onLoad({ filter: /.*/, namespace: "fixture-url" }, ({ path }) => ({
          contents: `export default ${JSON.stringify("/" + path)};`,
        }));
      },
    }],
  });
}

test.beforeAll(async () => {
  test.setTimeout(300_000);
  const routes = new Map<string, Uint8Array>([
    ["/kernel.wasm", readFileSync(resolveBinary("kernel.wasm"))],
    ["/rootfs.vfs", await signalCheckpointImage()],
  ]);
  const bundle = await bundleBrowserHost();
  for (const file of bundle.outputFiles) routes.set("/" + basename(file.path), file.contents);
  server = createServer((request, response) => {
    response.setHeader("Cross-Origin-Opener-Policy", "same-origin");
    response.setHeader("Cross-Origin-Embedder-Policy", "require-corp");
    const path = request.url ?? "/";
    if (path === "/") {
      response.setHeader("Content-Type", "text/html");
      response.end("<!doctype html><title>Signal checkpoint test</title>");
      return;
    }
    const data = routes.get(path);
    if (data === undefined) {
      response.statusCode = 404;
      response.end();
      return;
    }
    response.setHeader("Content-Type", path.endsWith(".js") ? "text/javascript" : "application/octet-stream");
    response.end(data);
  });
  await new Promise<void>((done) => server!.listen(0, "127.0.0.1", done));
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("Signal checkpoint fixture requires a TCP address");
  base = `http://127.0.0.1:${address.port}/`;
});

test.afterAll(async () => {
  if (server) await new Promise<void>((done) => server!.close(() => done()));
});

for (const name of signalCheckpointPrograms) {
  test(`delivers signals in SDK-instrumented busy loops in ${name}`, async ({ page }) => {
    test.setTimeout(45_000);
    await page.goto(base);
    const result = await page.evaluate(async ({ base, name }) => {
      const { BrowserKernel } = await import(/* @vite-ignore */ base + "browser-kernel-host.js");
      const [kernelWasm, vfsImage] = await Promise.all(["kernel.wasm", "rootfs.vfs"].map(async (file) => {
        const response = await fetch(base + file);
        if (!response.ok) throw new Error(`Failed to load ${file}: ${response.status}`);
        return response.arrayBuffer();
      }));
      const decoder = new TextDecoder();
      let stdout = "", stderr = "";
      const diagnostics: unknown[] = [];
      const host = new BrowserKernel({
        maxMemoryPages: 2048,
        memoryGroups: { totalBytes: 3 * 2048 * 65536, maximumGroups: 3 },
        onStdout: (bytes: Uint8Array) => { stdout += decoder.decode(bytes); },
        onStderr: (bytes: Uint8Array) => { stderr += decoder.decode(bytes); },
        onHostDiagnostic: (event: unknown) => diagnostics.push(event),
      });
      try {
        await host.initFromOwnedImage({ kernelWasm, vfsImage });
        const memoryGroup = name === "grouped"
          ? { create: { memoryBytes: 2048 * 65536, maximumProcesses: 4, maximumTasks: 8 } }
          : undefined;
        const child = await host.spawnFromVfs(`/bin/${name}`, [name], { memoryGroup });
        const code = await child.exit;
        const pty = [];
        for (const mode of ["pty", "pty-default"]) {
          let terminal = "";
          const shell = await host.spawnFromVfs(`/bin/${name}`, [name, mode], {
            memoryGroup, pty: true,
          });
          await new Promise<void>((resolve) => {
            host.onPtyOutput(shell.pid, (bytes: Uint8Array) => {
              terminal += decoder.decode(bytes);
              if (terminal.includes("busy pty READY")) resolve();
            });
          });
          // Let the ready write return so SIGINT must reach the loop's poll.
          await new Promise((resolve) => setTimeout(resolve, 50));
          host.ptyWrite(shell.pid, Uint8Array.of(3));
          pty.push({ code: await shell.exit, terminal });
        }
        return { code, pty, stdout, stderr, diagnostics };
      } finally { await host.destroy(); }
    }, { base, name });
    expect(result.code, JSON.stringify(result)).toBe(0);
    const [caught, defaultAction] = result.pty;
    expect(caught.code, caught.terminal).toBe(0);
    expect(caught.terminal).toContain("busy pty SIGINT PASS");
    expect(defaultAction.code, defaultAction.terminal).toBe(128 + 2);
    expect(result.stderr).toBe("");
    expect(result.diagnostics).toEqual([]);
    for (const marker of signalCheckpointMarkers) expect(result.stdout).toContain(`${marker}\n`);
  });
}
