import { spawnSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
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
    ["app.mjs", `import { NodeKernelHost } from "wasm-posix-host"; import { use } from "./use.js"; import { readFileSync } from "node:fs";`],
    ["app.cjs", `const { NodeKernelHost } = require("wasm-posix-host"); const { use } = require("./use.js"); const { readFileSync } = require("node:fs");`],
  ] as const) {
    it(`runs a program with the kernel and the image that it carries (${file})`, () => {
      const stdout = run(file, `${imports}
        let output = "";
        const computer = new NodeKernelHost({ onStdout: (pid, bytes) => { output += Buffer.from(bytes); } });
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
      const found = path => { try { return import.meta.resolve("wasm-posix-host" + path) !== ""; } catch { return false; } };
      console.log(JSON.stringify(${JSON.stringify(paths)}.filter(found)));
    `);
    expect(JSON.parse(found)).toEqual(paths.slice(0, 5));
  });
});
