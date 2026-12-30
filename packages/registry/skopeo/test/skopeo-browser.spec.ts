import { createServer, type Server } from "node:http";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, test } from "../../../../apps/browser-demos/playwright-test";
import { resolveBinary } from "../../../../host/src/shared/binary-resolver";
import {
  LOCAL_STEPS,
  REGISTRY_STEPS,
  SKOPEO_ENV,
  SKOPEO_PATH,
  type StepResult,
  copiedFiles,
  createSkopeoImage,
  localProblems,
  probeImage,
  registryProblems,
  registryResponse,
} from "./skopeo-image";

// The browser half of skopeo.test.ts: the same image and local scenario on
// BrowserComputer, plus a pull from an anonymous registry through the
// browser's DNS, TLS and fetch bridges. A public registry cannot be used
// here: registries require a bearer token even for anonymous pulls, and the
// browser CORS proxy relays neither Authorization nor WWW-Authenticate.

const probe = probeImage();
let server: Server;
let origin: string;

test.beforeAll(async () => {
  const assets = new Map<string, Uint8Array>([
    ["/image.vfs", await createSkopeoImage(probe)],
    ["/kernel.wasm", new Uint8Array(readFileSync(resolveBinary("kernel.wasm")))],
  ]);
  // One server serves the large fixtures (a Playwright route carries its body
  // in one protocol message) and acts as the guest's CORS proxy. As a proxy
  // it is the registry itself: it answers each proxied target from the probe
  // image rather than forwarding it.
  server = createServer((request, response) => {
    const allowOrigin = request.headers.origin ?? "*";
    const cors = {
      "Access-Control-Allow-Origin": allowOrigin,
      "Cross-Origin-Resource-Policy": "cross-origin",
      Vary: "Origin",
    };
    if (request.method === "OPTIONS") {
      response.writeHead(204, {
        ...cors,
        "Access-Control-Allow-Methods": "GET, HEAD",
        "Access-Control-Allow-Headers": request.headers["access-control-request-headers"] ?? "",
      });
      response.end();
      return;
    }
    const url = request.url ?? "/";
    if (url.startsWith("/proxy/?")) {
      const answer = registryResponse(probe, new URL(url.slice("/proxy/?".length)));
      response.writeHead(answer.status, {
        ...cors,
        "Content-Type": answer.contentType,
        "Content-Length": String(answer.body.byteLength),
      });
      response.end(request.method === "HEAD" ? undefined : answer.body);
      return;
    }
    const bytes = assets.get(url);
    if (bytes === undefined) {
      response.writeHead(404, cors);
      response.end();
      return;
    }
    response.writeHead(200, {
      ...cors,
      "Content-Type": "application/octet-stream",
      "Content-Length": String(bytes.byteLength),
    });
    response.end(bytes);
  });
  await new Promise<void>((done, fail) => {
    server.once("error", fail);
    server.listen(0, "127.0.0.1", () => { server.off("error", fail); done(); });
  });
  const address = server.address();
  if (address === null || typeof address === "string") throw new Error("Missing fixture server address");
  origin = `http://127.0.0.1:${address.port}`;
});

test.afterAll(async () => {
  if (server) {
    await new Promise<void>((done, fail) => {
      server.close((error) => error ? fail(error) : done());
      server.closeAllConnections();
    });
  }
});

interface Session {
  steps: StepResult[];
  files: Record<string, Uint8Array | null>;
}

async function runSession(
  page: import("@playwright/test").Page,
  steps: string[][],
  files: string[],
): Promise<Session> {
  await page.goto("/trap-signal-test.html");
  const module = resolve(import.meta.dirname, "../../../../host/src/owner/browser/computer.ts");
  const result = await page.evaluate(async ({ moduleUrl, origin, program, env, steps, files }) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ moduleUrl);
    const [kernelWasm, image] = await Promise.all(
      ["/kernel.wasm", "/image.vfs"].map(async (path) => {
        const response = await fetch(origin + path);
        if (!response.ok) throw new Error(`Fixture fetch failed: ${path}`);
        return response.arrayBuffer();
      }),
    );
    const decoder = new TextDecoder();
    let stdout = "";
    let stderr = "";
    const host = new BrowserComputer({
      corsProxy: {
        url: `${origin}/proxy/?`,
        allowedRequestHeaderNames: ["accept"],
        allowAnonymousGetHeaderOmission: true,
      },
      onStdout: (_pid: number, bytes: Uint8Array) => { stdout += decoder.decode(bytes); },
      onStderr: (_pid: number, bytes: Uint8Array) => { stderr += decoder.decode(bytes); },
    });
    try {
      await host.start({ from: new Uint8Array(image), kernel: kernelWasm });
      const results = [];
      for (const argv of steps) {
        stdout = "";
        stderr = "";
        const process = await host.spawn(program, argv, { env });
        results.push({ argv, status: await process.exit, stdout, stderr });
      }
      const read: Record<string, number[] | null> = {};
      for (const path of files) {
        const bytes = await host.readFileFromVfs(path);
        read[path] = bytes === null ? null : Array.from(bytes);
      }
      return { steps: results, files: read };
    } finally {
      await host.destroy();
    }
  }, { moduleUrl: `/@fs/${module}`, origin, program: SKOPEO_PATH, env: SKOPEO_ENV, steps, files });
  return {
    steps: result.steps,
    files: Object.fromEntries(Object.entries(result.files).map(
      ([path, bytes]) => [path, bytes === null ? null : Uint8Array.from(bytes)],
    )),
  };
}

test("skopeo inspects and copies an OCI layout in the guest filesystem", async ({ page }) => {
  test.setTimeout(240_000);
  const { steps, files } = await runSession(page, LOCAL_STEPS, copiedFiles(probe));
  expect(localProblems(probe, steps, files)).toEqual([]);
});

test("skopeo pulls from an anonymous registry over the browser's HTTPS bridge", async ({ page }) => {
  test.setTimeout(240_000);
  const { steps } = await runSession(page, REGISTRY_STEPS, []);
  expect(registryProblems(probe, steps)).toEqual([]);
});
