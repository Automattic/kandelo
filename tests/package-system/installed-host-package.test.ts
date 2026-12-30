import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { installPackedHost, RESULT_OF_USE } from "./packed-host";

// apps/browser-demos/test/installed-host-package.spec.ts does the same in a page.
describe("installed host package", () => {
  let installed: ReturnType<typeof installPackedHost>;
  beforeAll(() => { installed = installPackedHost(); }, 120_000);
  afterAll(() => installed?.remove());

  const run = (file: string, script: string) => {
    writeFileSync(join(installed.consumer, file), script);
    const { status, stdout, stderr } = spawnSync(process.execPath, [file], {
      cwd: installed.consumer, encoding: "utf8", timeout: 60_000,
      // Nothing of a source checkout may be needed.
      env: { ...process.env, WASM_POSIX_XTASK_BIN: "/must/not/run/xtask" },
    });
    expect(status, stdout + stderr).toBe(0);
    return stdout;
  };

  for (const [file, imports] of [
    ["app.mjs", `import { NodeComputer } from "@kandelo/host"; import { use } from "./use.js"; import { readFileSync } from "node:fs";`],
    ["app.cjs", `const { NodeComputer } = require("@kandelo/host"); const { use } = require("./use.js"); const { readFileSync } = require("node:fs");`],
  ] as const) {
    it(`runs a program with the kernel and the image that it carries (${file})`, () => {
      const stdout = run(file, `${imports}
        let output = "";
        const computer = new NodeComputer({ onStdout: (pid, bytes) => { output += Buffer.from(bytes); } });
        use(computer, new Uint8Array(readFileSync("greeting.wasm")))
          .then(result => console.log(JSON.stringify({ ...result, output })));
      `);
      expect(JSON.parse(stdout)).toEqual({ ...RESULT_OF_USE, output: "greeted\n" });
    }, 90_000);
  }

  it("does not give what is internal", () => {
    const paths = ["", "/browser", "/kernel.wasm", "/rootfs.kandelo-disk", "/package.json", "/vfs", "/networking",
      "/framebuffer", "/wasm", "/wasm/kernel.wasm", "/dist/index.js", "/src/internals.ts"];
    const found = run("paths.mjs", `
      const found = path => { try { return import.meta.resolve("@kandelo/host" + path) !== ""; } catch { return false; } };
      console.log(JSON.stringify(${JSON.stringify(paths)}.filter(found)));
    `);
    expect(JSON.parse(found)).toEqual(paths.slice(0, 5));
  });

  it("has each file that its browser code names by address", () => {
    const dist = join(installed.consumer, "node_modules/@kandelo/host/dist");
    const isNamed = /new URL\("([^"]+)", import\.meta\.url\)/g;
    // Also what the Workers name that `browser.js` starts, and so on.
    const files = new Set([join(dist, "browser.js")]), missing: string[] = [];
    for (const file of files) {
      for (const [, path] of readFileSync(file, "utf8").matchAll(isNamed)) {
        const named = join(dirname(file), path!);
        if (!existsSync(named)) missing.push(`${relative(dist, file)} names ${path}`);
        else if (named.endsWith(".js")) files.add(named);
      }
    }
    expect(missing).toEqual([]);
    expect([...files].map((file) => relative(dist, file)).sort()).toEqual([
      "audio/pcm-audio-worklet.js", "browser.js", "kernel/browser/kernel-worker.js",
      "linux/browser-worker.js", "program/browser/program-worker.js",
    ]);
  });
});
