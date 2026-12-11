// In-guest LDC and DUB in a browser: the same sequence as
// sdk/d/test/guest-dub.ts on Node, from the d-browser-bundle package's
// d.zip mounted at /usr as a lazy archive. The D toolchain is an optional
// package, so this spec runs only when given its inputs:
//
//   KANDELO_D_GUEST_KERNEL            kernel.wasm
//   KANDELO_D_GUEST_C_SDK             kandelo-sdk.zip (kandelo-sdk-browser-bundle)
//   KANDELO_D_GUEST_FORK_INSTRUMENT   wasm-fork-instrument.wasm
//   KANDELO_D_GUEST_BUNDLE            d.zip (d-browser-bundle)
//
// DUB fetches its dependency from code.dlang.org through the guest TLS
// bridge and the app's CORS proxy.
//
// With KANDELO_EXTENDED_SHELL=1 it runs the same steps on the standard shell
// image built with the D compiler (`./run.sh local-build
// --with-package-group compilers-extra`) instead, with the project added at
// /work and the image's lazy archives served from this worktree's packages.
// Only the kernel input is then needed (KANDELO_D_GUEST_KERNEL, or the
// worktree's kernel.wasm).
import { createReadStream, readFileSync, statSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { fileURLToPath } from "node:url";

import { expect, test, type Page } from "../playwright-test";
import { ABI_CONTRACT_SECTION, readWasmCustomSectionPayload } from "../../../host/src/constants";
import { tryResolveBinary } from "../../../host/src/binary-resolver";
import {
  extendedShellImage, imageLazyMembers, withGuestFiles,
} from "../../../host/test/fixtures/optional-shell-compilers";
import {
  buildDubGuestImage,
  DUB_GUEST_CWD,
  DUB_GUEST_ENV,
  DUB_GUEST_PROGRAMS,
  DUB_GUEST_STEPS,
} from "../../../sdk/d/test/guest-dub-image";

interface StepResult {
  exitCode?: number;
  error?: string;
  stdout: string;
  stderr: string;
}

declare global {
  interface Window {
    __runDubGuest: (request: {
      kernelUrl: string;
      vfsUrl: string;
      steps: string[][];
      programs: string[];
      cwd: string;
      env: string[];
      stepTimeoutMs: number;
      lazyUrlMap: Record<string, string>;
    }) => Promise<{ steps: StepResult[]; programs: Array<string | null> }>;
  }
}

const repo = fileURLToPath(new URL("../../..", import.meta.url));
const fullImage = process.env.KANDELO_EXTENDED_SHELL === "1";
const extended = fullImage ? extendedShellImage(repo) : null;
const inputs = {
  kernel: process.env.KANDELO_D_GUEST_KERNEL ?? (fullImage ? tryResolveBinary("kernel.wasm") ?? undefined : undefined),
  cSdk: process.env.KANDELO_D_GUEST_C_SDK,
  instrumenter: process.env.KANDELO_D_GUEST_FORK_INSTRUMENT,
  bundle: process.env.KANDELO_D_GUEST_BUNDLE,
};
test.skip(
  fullImage
    ? !inputs.kernel || extended?.optional.includes("d-browser-bundle") !== true
    : Object.values(inputs).some((value) => !value),
  fullImage
    ? "requires the shell built with the optional D compiler"
    : "set KANDELO_D_GUEST_{KERNEL,C_SDK,FORK_INSTRUMENT,BUNDLE} to run the optional D toolchain",
);

// Same-origin fixture routes stay authoritative; guest HTTPS goes through
// the explicit corsProxy below.
test.use({ serviceWorkers: "block" });

const bytes = (path: string) => Uint8Array.from(readFileSync(path));

async function routeBytes(page: Page, url: string, body: Uint8Array, contentType: string) {
  await page.route(url, (route) => route.fulfill({
    status: 200,
    body: Buffer.from(body),
    headers: {
      "access-control-allow-origin": "*",
      "content-length": String(body.byteLength),
      "content-type": contentType,
    },
  }));
}

test("LDC and DUB fetch, build, test and run a project in the guest", async ({ page, baseURL }) => {
  test.setTimeout(1_800_000);
  if (!baseURL) throw new Error("Playwright baseURL is required");
  const fixture = (name: string) => new URL(`__kandelo_d_fixture__/${name}`, baseURL).href;
  const kernel = bytes(inputs.kernel!);
  let image: Uint8Array;
  const members = new Map<string, string>();
  if (fullImage) {
    const project = fileURLToPath(new URL("../../../sdk/d/test/", import.meta.url));
    image = await withGuestFiles(bytes(extended!.path), [
      ...["dub.json", "source/answer.d", "source/app.d"].map((name) => ({
        path: `${DUB_GUEST_CWD}/${name}`, bytes: bytes(`${project}dub-project/${name}`),
      })),
      { path: `${DUB_GUEST_CWD}/quad_precision.d`, bytes: bytes(`${project}quad_precision.d`) },
    ]);
    for (const [uri, path] of imageLazyMembers(repo, image)) members.set(uri, path);
  } else {
    const bundle = bytes(inputs.bundle!);
    image = await buildDubGuestImage({
      cSdk: bytes(inputs.cSdk!),
      instrumenter: bytes(inputs.instrumenter!),
      d: { archive: bundle, url: fixture("d.zip") },
    });
    await routeBytes(page, fixture("d.zip"), bundle, "application/zip");
  }
  await routeBytes(page, fixture("kernel.wasm"), kernel, "application/wasm");
  // The image holds the whole guest C SDK (about 255 MB). A Playwright route
  // carries its body base64-encoded in one protocol message, which Chromium
  // does not survive at this size, so serve it from here instead.
  const memberPaths = new Map([...members.values()].map((path, index) => [`/member/${index}`, path]));
  const imageServer = createServer((request, response) => {
    const member = memberPaths.get(new URL(request.url ?? "/", "http://127.0.0.1").pathname);
    if (member !== undefined) {
      response.writeHead(200, {
        "access-control-allow-origin": "*",
        "cross-origin-resource-policy": "cross-origin",
        "content-length": String(statSync(member).size),
        "content-type": "application/octet-stream",
      });
      createReadStream(member).pipe(response);
      return;
    }
    response.writeHead(200, {
      "access-control-allow-origin": "*",
      "cross-origin-resource-policy": "cross-origin",
      "content-length": String(image.byteLength),
      "content-type": "application/octet-stream",
    });
    response.end(image);
  });
  await new Promise<void>((resolve, reject) => {
    imageServer.once("error", reject);
    imageServer.listen(0, "127.0.0.1", () => resolve());
  });
  imageServer.unref();
  const imageOrigin = `http://127.0.0.1:${(imageServer.address() as AddressInfo).port}`;
  const imageUrl = `${imageOrigin}/guest.vfs`;
  const lazyUrlMap = Object.fromEntries([...members.keys()].map((uri, index) => [uri, `${imageOrigin}/member/${index}`]));

  await page.goto(new URL("/pages/test-runner/?minimal=1", baseURL).href);
  await page.waitForFunction(() => (window as any).__testRunnerReady === true);
  const modulePath = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
  await page.evaluate(({ moduleUrl, proxyUrl }) => {
    window.__runDubGuest = async (request) => {
      const { BrowserKernel } = await import(moduleUrl);
      let stdout = "";
      let stderr = "";
      const kernel = new BrowserKernel({
        kernelOwnedFs: true,
        corsProxy: { url: proxyUrl, allowedRequestHeaderNames: [], allowAnonymousGetHeaderOmission: true },
        onStdout: (chunk: Uint8Array) => { stdout += new TextDecoder().decode(chunk); },
        onStderr: (chunk: Uint8Array) => { stderr += new TextDecoder().decode(chunk); },
      });
      const steps: StepResult[] = [];
      const programs: Array<string | null> = [];
      try {
        await kernel.initFromImage({
          kernelWasm: await (await fetch(request.kernelUrl)).arrayBuffer(),
          vfsImage: new Uint8Array(await (await fetch(request.vfsUrl)).arrayBuffer()),
          lazyUrlMap: request.lazyUrlMap,
        });
        for (const argv of request.steps) {
          stdout = "";
          stderr = "";
          const result: StepResult = { stdout: "", stderr: "" };
          let timer: ReturnType<typeof setTimeout> | undefined;
          try {
            const { exit } = await kernel.spawnFromVfs(argv[0], argv, { cwd: request.cwd, env: request.env });
            result.exitCode = await Promise.race([exit, new Promise<never>((_, reject) => {
              timer = setTimeout(() => reject(new Error(`${argv.join(" ")} timed out`)), request.stepTimeoutMs);
            })]);
          } catch (error) {
            result.error = String(error);
          } finally {
            clearTimeout(timer);
          }
          result.stdout = stdout;
          result.stderr = stderr;
          steps.push(result);
          if (result.exitCode !== 0) break;
        }
        for (const path of request.programs) {
          const program = await kernel.readFileFromVfs(path).catch(() => null);
          let binary = "";
          if (program) for (const byte of program) binary += String.fromCharCode(byte);
          programs.push(program ? btoa(binary) : null);
        }
        return { steps, programs };
      } finally {
        await kernel.destroy();
      }
    };
  }, {
    moduleUrl: new URL(`/@fs/${modulePath}`, baseURL).href,
    proxyUrl: new URL("/__kandelo_cors_proxy?url=", baseURL).href,
  });

  const result = await page.evaluate((request) => window.__runDubGuest(request), {
    kernelUrl: fixture("kernel.wasm"),
    vfsUrl: imageUrl,
    steps: DUB_GUEST_STEPS.map((step) => step.argv),
    programs: DUB_GUEST_PROGRAMS,
    cwd: DUB_GUEST_CWD,
    env: DUB_GUEST_ENV,
    stepTimeoutMs: 900_000,
    lazyUrlMap,
  }).finally(() => imageServer.close());

  DUB_GUEST_STEPS.forEach((step, index) => {
    const outcome = result.steps[index];
    const command = step.argv.join(" ");
    expect(outcome, `${command} did not run`).toBeDefined();
    const transcript = `${command}\n${outcome.error ?? ""}\n${outcome.stdout}\n${outcome.stderr}`;
    console.log(transcript);
    expect(outcome.exitCode, transcript).toBe(0);
    if (step.stdout) expect(outcome.stdout).toMatch(step.stdout);
  });
  const kernelAbi = readWasmCustomSectionPayload(kernel.buffer, ABI_CONTRACT_SECTION);
  expect(kernelAbi?.byteLength).toBe(32);
  result.programs.forEach((encoded, index) => {
    expect(encoded, `${DUB_GUEST_PROGRAMS[index]} is missing`).not.toBeNull();
    const program = Uint8Array.from(Buffer.from(encoded!, "base64"));
    expect(readWasmCustomSectionPayload(program.buffer, ABI_CONTRACT_SECTION), DUB_GUEST_PROGRAMS[index])
      .toEqual(kernelAbi);
  });
});
