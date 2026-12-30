import { createReadStream, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { extname, join, normalize } from "node:path";
import { build } from "vite";

import { installPackedHost, RESULT_OF_USE } from "../../../tests/package-system/packed-host";
import { expect, test } from "../playwright-test";

const html = (script: string) =>
  `<!doctype html><title>A page</title><link rel="icon" href="data:,"><script type="module">${script}</script>`;
/** What the page does, with the addresses of the package and of a program. */
const run = (host: string) => `
  import { BrowserComputer } from "${host}";
  import { use } from "./use.js";
  let output = "";
  const computer = new BrowserComputer({ onStdout: (_pid, bytes) => { output += new TextDecoder().decode(bytes); } });
  const program = await (await fetch(new URL("./greeting.wasm", import.meta.url))).arrayBuffer();
  window.result = use(computer, program).then((result) => ({ ...result, output }), (error) => String(error));
  window.running = true;
`;

// tests/package-system/installed-host-package.test.ts does the same on Node.js.
for (const [how, prepare] of [
  ["without a bundler", async (directory: string) => {
    writeFileSync(join(directory, "index.html"), html(run("./node_modules/@kandelo/host/dist/browser.js")));
    return directory;
  }],
  ["that Vite has built", async (directory: string) => {
    writeFileSync(join(directory, "main.js"), run("@kandelo/host"));
    writeFileSync(join(directory, "index.html"), html('import "./main.js";'));
    await build({ root: directory, configFile: false, logLevel: "error", build: { target: "esnext" } });
    return join(directory, "dist");
  }],
] as const) {
  test(`a page ${how} runs a program with the installed package`, async ({ page }) => {
    test.setTimeout(180_000);
    const installed = installPackedHost();
    const server = createServer();
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    try {
      const root = await prepare(installed.consumer);
      const types: Record<string, string> = { ".html": "text/html", ".js": "text/javascript", ".wasm": "application/wasm" };
      server.on("request", (request, response) => {
        const path = normalize(new URL(request.url!, "http://localhost").pathname);
        const name = path === "/" ? "/index.html" : path, file = createReadStream(join(root, name));
        file.on("error", () => { errors.push(`no ${name}`); response.writeHead(404).end(); });
        file.on("open", () => {
          response.writeHead(200, {
            "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp",
            "Content-Type": types[extname(name)] ?? "application/octet-stream",
          });
          file.pipe(response);
        });
      });
      await new Promise<void>(listening => server.listen(0, "127.0.0.1", listening));
      await page.goto(`http://127.0.0.1:${(server.address() as AddressInfo).port}/`);
      await page.waitForFunction(() => "running" in window);
      const result = await page.evaluate(() => (window as unknown as { result: Promise<unknown> }).result);
      expect(errors).toEqual([]);
      expect(result).toEqual({ ...RESULT_OF_USE, output: "greeted\n" });
    } finally {
      server.closeAllConnections();
      await new Promise(closed => server.close(closed));
      installed.remove();
    }
  });
}
