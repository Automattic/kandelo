import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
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
  const modulePath = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  await page.goto("/trap-signal-test.html");

  const result = await page.evaluate(async ({ modulePath, image, program }) => {
    const { BrowserComputer, internals }: typeof import("../../../host/src/owner/browser/computer") =
      await import(/* @vite-ignore */ modulePath);
    let stdout = "";
    let stderr = "";
    const host = new BrowserComputer({
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    });
    const run = async (bytes: number, ...from: string[]) => {
      stdout = "";
      stderr = "";
      let pid: number | undefined;
      const exitCode = await host.spawn(new Uint8Array(program).buffer,
        ["host-tcp-service-client", "192.0.2.1", "7022", String(bytes), ...from], {
          uid: 1000, gid: 1001, stdin: "open",
        }).then(({ pid: started, exit }) => { pid = started; return exit; });
      return { exitCode, stdout, stderr, pid };
    };

    try {
      await host.start({ from: new Uint8Array(image) });
      const refused = await run(0);
      let echo: Promise<void> | undefined;
      const peers: Array<{ pid: number; uid: number; gid: number }> = [];
      const service = await internals(host).serveHostTcp("192.0.2.1", 7022, (connection) => {
        peers.push(connection.peer);
        const upper = new TransformStream<Uint8Array, Uint8Array>({
          transform: (chunk, controller) => controller.enqueue(chunk.map((byte) =>
            byte >= 97 && byte <= 122 ? byte - 32 : byte)),
        });
        echo = connection.readable.pipeThrough(upper).pipeTo(connection.writable);
      });
      const connected = await run(300_000);
      await echo;
      const own = await run(1, "from", "10.0.2.15");
      await echo;
      service.close();
      await service.closed;
      return { refused, connected, own, peers };
    } finally {
      await host.destroy();
    }
  }, { modulePath: `/@fs/${modulePath}`, image: Array.from(vfsImage), program: Array.from(program) });

  expect(result.refused).toMatchObject({ exitCode: 0, stdout: "connect: Connection refused (111)\n", stderr: "" });
  expect(result.connected.exitCode, result.connected.stderr).toBe(0);
  expect(result.connected.stderr).toBe("");
  expect(result.connected.pid).toBeGreaterThan(0);
  expect(result.peers).toEqual([result.connected, result.own].map(({ pid }) => ({ pid, uid: 1000, gid: 1001 })));
  expect(result.own).toMatchObject({ exitCode: 0, stdout: expect.stringContaining("local 10.0.2.15:"), stderr: "" });
  expect(result.connected.stdout).toContain("local 192.0.2.2");
  expect(result.connected.stdout).toMatch(/sent 300000 received 300000 sum \d+ upper-cased/);
});

test("the page connects to a server in the computer", async ({ page, baseURL }) => {
  const server = compileSdkFixture(new URL("../../../host/test/fixtures/host-tcp-echo.c", import.meta.url));
  try {
    const fs = KandeloImageFs.create();
    fs.mkdir("/bin", 0o755);
    fs.writeFile("/bin/echo-server", readFileSync(server.programPath), 0o755);
    const image = await fs.saveImage();
    await page.route("**/__echo_image", (route) => route.fulfill({ body: Buffer.from(image) }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const modulePath = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));

    const result = await page.evaluate(async (url) => {
      const { BrowserComputer }: typeof import("../../../host/src/owner/browser/computer") =
        await import(/* @vite-ignore */ url);
      const host = new BrowserComputer();
      try {
        await host.start({ from: new Uint8Array(await (await fetch("/__echo_image")).arrayBuffer()) });
        const refused = await host.connectToGuest(7100).then(() => "connected", (error: Error) => error.message);
        const listening = host.whenListening(7100);
        const program = await host.spawn("/bin/echo-server", ["echo-server", "7100"]);
        await listening;

        const data = new Uint8Array(1_000_000).map((_, at) => (at * 7) & 255);
        const connection = await host.connectToGuest(7100);
        const answer = new Response(connection.readable).arrayBuffer();
        const writer = connection.writable.getWriter();
        await writer.write(data);
        // The server sees the end, answers what is left and closes.
        await writer.close();
        const answered = new Uint8Array(await answer);
        const same = answered.length === data.length && answered.every((byte, at) => byte === data[at]);

        // The server exits with 0 only if it sees the reset.
        (await host.connectToGuest(7100)).abort();
        return { refused, same, exit: await program.exit };
      } finally {
        await host.destroy();
      }
    }, new URL(`/@fs${modulePath}`, baseURL).href);

    expect(result.refused).toContain("No program listens on port 7100");
    expect(result).toMatchObject({ same: true, exit: 0 });
  } finally {
    server.cleanup();
  }
});
