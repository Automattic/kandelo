import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser's side of "requests to a server that answers many" in
// host/test/in-kernel-http.test.ts.
test("a page's requests to a server in the computer arrive whole", async ({ page, baseURL }) => {
  test.setTimeout(300_000);
  const compiled = compileSdkFixture(new URL("../../../host/test/fixtures/http-echo-server.c", import.meta.url));
  try {
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.writeFile("/bin/server", readFileSync(compiled.programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__requests_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
    await page.route("**/__requests_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
    const result = await page.evaluate(async (url) => {
      const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
      let listening!: () => void;
      const ready = new Promise<void>(resolve => { listening = resolve; });
      const kernel = new BrowserComputer({ maxProgramMemoryBytes: 128 * 1024 * 1024, onStdout: () => listening() }, { kernelMaxPages: 1024 });
      try {
        await internals(kernel).start({
          from: await (await fetch("/__requests_image")).arrayBuffer(),
          kernel: await (await fetch("/__requests_kernel")).arrayBuffer(),
          transferImage: true,
        });
        const child = await kernel.spawn("/bin/server", ["server", "8087"]);
        await ready;
        const send = (path: string, body: Uint8Array | null = null) => kernel.fetchInKernel(8087,
          { method: body ? "POST" : "GET", url: path, headers: { Host: "h" }, body }, { timeoutMs: 60_000 });
        const text = async (path: string) => new TextDecoder().decode((await send(path)).body);
        const body = Uint8Array.from({ length: 3_000_000 }, (_, at) => (at * 7 + (at >> 8)) & 0xff);
        const echo = await send("/echo", body);
        const first = Number(await text("/count"));
        const burst = await Promise.all(Array.from({ length: 64 }, () => text("/count")));
        const muted = (await send("/mute")).status;
        await send("/quit");
        return {
          headers: echo.headers,
          same: echo.body.length === body.length && echo.body.every((byte: number, at: number) => byte === body[at]),
          burst: burst.map(count => Number(count) - first).sort((a, b) => a - b),
          muted,
          exit: await child.exit,
        };
      } finally {
        await kernel.destroy();
      }
    }, new URL(`/@fs${module}`, baseURL).href);
    expect(result).toEqual({
      headers: { Vary: "a, b" }, same: true,
      burst: Array.from({ length: 64 }, (_, at) => at + 1), muted: 200, exit: 0,
    });
  } finally {
    compiled.cleanup();
  }
});
