import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { buildProgramsFixture, requireBuiltFixtures } from "./support/program-fixtures";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

test.use({ serviceWorkers: "block" });

test("browser guests reach a registered host TCP service and get ECONNREFUSED without it", async ({
  page,
  browserName,
}) => {
  test.skip(browserName === "webkit", "Vite dev module workers are blocked by WebKit COEP");
  const fixture = buildProgramsFixture("test-fixtures/wasm32/host-tcp-service-client.wasm");
  requireBuiltFixtures([fixture]);
  const program = readFileSync(fixture);
  const fs = KandeloImageFs.create();
  for (const dir of ["/etc", "/tmp", "/root"]) fs.mkdir(dir, 0o755);
  const vfsImage = await fs.saveImage();
  const modulePath = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
  await page.goto("/trap-signal-test.html");

  const result = await page.evaluate(async ({ modulePath, image, program }) => {
    const { BrowserKernel }: typeof import("../../../host/src/browser-kernel-host") =
      await import(/* @vite-ignore */ modulePath);
    let stdout = "";
    let stderr = "";
    const host = new BrowserKernel({
      kernelOwnedFs: true,
      onStdout: (bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (bytes) => { stderr += new TextDecoder().decode(bytes); },
    });
    const run = async (bytes: number) => {
      stdout = "";
      stderr = "";
      let pid: number | undefined;
      const exitCode = await host.spawn(new Uint8Array(program).buffer,
        ["host-tcp-service-client", "192.0.2.1", "7022", String(bytes)], {
          uid: 1000, gid: 1001, onStarted: (started) => { pid = started; },
        });
      return { exitCode, stdout, stderr, pid };
    };

    try {
      await host.initFromImage({ vfsImage: new Uint8Array(image) });
      const refused = await run(0);
      let echo: Promise<void> | undefined;
      const peers: Array<{ pid: number; uid: number; gid: number }> = [];
      const service = await host.serveHostTcp("192.0.2.1", 7022, (connection) => {
        peers.push(connection.peer);
        const upper = new TransformStream<Uint8Array, Uint8Array>({
          transform: (chunk, controller) => controller.enqueue(chunk.map((byte) =>
            byte >= 97 && byte <= 122 ? byte - 32 : byte)),
        });
        echo = connection.readable.pipeThrough(upper).pipeTo(connection.writable);
      });
      const connected = await run(300_000);
      await echo;
      service.close();
      await service.closed;
      return { refused, connected, peers };
    } finally {
      await host.destroy();
    }
  }, { modulePath: `/@fs/${modulePath}`, image: Array.from(vfsImage), program: Array.from(program) });

  expect(result.refused).toMatchObject({ exitCode: 0, stdout: "connect: Connection refused (111)\n", stderr: "" });
  expect(result.connected.exitCode, result.connected.stderr).toBe(0);
  expect(result.connected.stderr).toBe("");
  expect(result.connected.pid).toBeGreaterThan(0);
  expect(result.peers).toEqual([{ pid: result.connected.pid, uid: 1000, gid: 1001 }]);
  expect(result.connected.stdout).toContain("local 192.0.2.2");
  expect(result.connected.stdout).toMatch(/sent 300000 received 300000 sum \d+ upper-cased/);
});
