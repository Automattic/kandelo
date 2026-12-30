import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { expect, test } from "../../../apps/browser-demos/playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import type { HostDiagnostic } from "../../../host/src/shared/host-diagnostic";
import { NodeComputer, internals } from "../../../host/src/owner/node/computer";
import { ZIG_BUNDLE_ADDRESS } from "./bundle-address";

const image = process.env.KANDELO_ZIG_GUEST_IMAGE;
if (!image) throw new Error("Set KANDELO_ZIG_GUEST_IMAGE to the prepared guest Zig smoke image");
// Set when the image mounts the zig-browser-bundle package's zig.zip at /usr.
const bundle = process.env.KANDELO_ZIG_GUEST_BUNDLE;
const zigPath = bundle ? "/usr/bin/zig" : "/zig-tools/bin/zig";
const kernel = resolveBinary("kernel.wasm");
const shell = "/bin/bash";
const cwd = "/guest-zig-smoke";
const env = ["PATH=/zig-tools/bin:/usr/bin:/bin", "HOME=/tmp"];
const argv = [shell, "-ec", [
  "command -v zig",
  "zig version",
  "bash check-cache.sh",
  "zig build-exe main.zig -femit-bin=main.wasm",
  "./main.wasm",
  "zig build -j1",
  "./zig-out/bin/guest-zig-smoke.wasm",
].join("\n")];

async function check(result: {
  exitCode: number;
  stdout: string;
  stderr: string;
  diagnostics: HostDiagnostic[];
}) {
  const output = result.stdout + result.stderr;
  await test.info().attach("guest output", { body: output, contentType: "text/plain" });
  await test.info().attach("host diagnostics", {
    body: JSON.stringify(result.diagnostics),
    contentType: "application/json",
  });
  expect(result.exitCode, output).toBe(0);
  expect(result.stdout.trim().split("\n")).toEqual([
    zigPath,
    "0.17.1",
    "SDK identity invalidated cached Zig objects and archives",
    "zig build inside Kandelo passed",
    "zig build inside Kandelo passed",
  ]);
}

test("Node compiles and runs Zig inside Kandelo", async () => {
  test.setTimeout(900_000);
  let stdout = "";
  let stderr = "";
  const diagnostics: HostDiagnostic[] = [];
  const lazyBase = "https://kandelo.invalid/";
  const bundleBytes = bundle ? new Uint8Array(await readFile(bundle)) : undefined;
  const host = new NodeComputer({
    onStdout: (_pid, data) => { stdout += Buffer.from(data).toString(); },
    onStderr: (_pid, data) => { stderr += Buffer.from(data).toString(); },
    onHostDiagnostic: diagnostic => diagnostics.push(diagnostic),
  });
  try {
    const bytes = await readFile(kernel);
    await internals(host).start({
      from: await readFile(image),
      kernel: new Uint8Array(bytes).buffer,
      lazyFiles: bundleBytes && {
        assetDirectory: lazyBase,
        closedAssets: [{ url: `${lazyBase}assets/programs/wasm32/zig.zip`, bytes: bundleBytes }],
      },
    });
    const { exit } = await host.spawn(shell, argv, { cwd, env });
    await check({ exitCode: await exit, stdout, stderr, diagnostics });
  } finally {
    await host.destroy();
  }
});

test("browser compiles and runs Zig inside Kandelo", async ({ page }) => {
  test.setTimeout(900_000);
  await page.route("**/__guest-zig-smoke", route => route.fulfill({
    contentType: "text/html",
    headers: { "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp" },
    body: "<!doctype html><title>Kandelo Zig guest compiler smoke test</title>",
  }));
  // The dev server serves resolver-managed binaries only through approved
  // imports, so the test serves the resolved kernel itself.
  const kernelBytes = await readFile(kernel);
  await page.route("**/__guest-zig-kernel.wasm", route => route.fulfill({
    contentType: "application/wasm",
    body: kernelBytes,
  }));
  await page.goto("/__guest-zig-smoke");
  const result = await page.evaluate(async ({ cwd, env, argv, runtimeUrl, imageUrl, kernelUrl, lazyUrlMap }) => {
    const { BrowserComputer, internals } = await import(runtimeUrl) as typeof import("../../../host/src/owner/browser/computer");
    const decoder = new TextDecoder();
    let stdout = "";
    let stderr = "";
    const diagnostics: HostDiagnostic[] = [];
    const host = new BrowserComputer({
      onStdout: (_pid, data) => { stdout += decoder.decode(data); },
      onStderr: (_pid, data) => { stderr += decoder.decode(data); },
      onHostDiagnostic: diagnostic => diagnostics.push(diagnostic),
    });
    async function fetchFixture(url: string) {
      const response = await fetch(url);
      if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
      return response.arrayBuffer();
    }
    try {
      const [kernelWasm, fileSystem] = await Promise.all([fetchFixture(kernelUrl), fetchFixture(imageUrl)]);
      await internals(host).start({
        from: new Uint8Array(fileSystem),
        kernel: kernelWasm,
        lazyFiles: { urlMap: lazyUrlMap },
      });
      const { exit } = await host.spawn(argv[0], argv, { cwd, env });
      return { exitCode: await exit, stdout, stderr, diagnostics };
    } finally {
      await host.destroy();
    }
  }, {
    cwd, env, argv,
    runtimeUrl: `/@fs${resolve(import.meta.dirname, "../../../host/src/owner/browser/computer.ts")}`,
    imageUrl: `/@fs${resolve(image)}`,
    kernelUrl: "/__guest-zig-kernel.wasm",
    lazyUrlMap: bundle ? { [ZIG_BUNDLE_ADDRESS]: `/@fs${resolve(bundle)}` } : undefined,
  });
  await check(result);
});
