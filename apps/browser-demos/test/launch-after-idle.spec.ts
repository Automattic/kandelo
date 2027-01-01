import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// Starting a Worker takes several messages between Workers that have been
// idle. On WebKit an idle Worker that gets one message can stop looking at
// its messages for a second (WEBKIT-WORKER-OVERDUE-TIMER-STALL in
// tests/runtime-workarounds), which made every fork, exec, posix_spawn and
// pthread_create on an idle computer take one second longer
// (host/src/program/worker-event-loop-turns.ts). So did the first fork from a
// place the host had no code for yet.
//
// WHY 800 ms and the median of three: a stalled launch takes at least a
// second, others tens of milliseconds. The first launch can escape the stall,
// and a busy host system can slow one launch that much, but not two of three.
const STALL_FREE_MS = 800;

let fixture: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/launch-after-idle.c", import.meta.url),
    ["-pthread"], { forkInstrument: true });
});
test.afterAll(() => fixture?.cleanup());

/** Runs the fixture on a new computer. */
async function runProbe(
  page: Page, baseURL: string | undefined, argv: readonly string[], directSyscalls: boolean,
): Promise<{ stdout: string; stderr: string; status: number }> {
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/probe", readFileSync(fixture.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__idle_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__idle_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  return page.evaluate(async ({ url, argv, directSyscalls }) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ url);
    const output = { stdout: "", stderr: "" };
    const kernel = new BrowserComputer({
      onStdout: (_pid: number, data: Uint8Array) => { output.stdout += new TextDecoder().decode(data); },
      onStderr: (_pid: number, data: Uint8Array) => { output.stderr += new TextDecoder().decode(data); },
    }, {
      directSyscalls,
    });
    try {
      await kernel.start({
        from: new Uint8Array(await (await fetch("/__idle_image")).arrayBuffer()),
        kernel: await (await fetch("/__idle_kernel")).arrayBuffer(),
      });
      const child = await kernel.spawn("/bin/probe", ["probe", ...argv], { uid: 1000, gid: 1000 });
      const status = await child.exit;
      return { ...output, status };
    } finally {
      await kernel.destroy();
    }
  }, { url: new URL(`/@fs${module}`, baseURL).href, argv, directSyscalls });
}

// The turns that prevent the stall can start it themselves, and did in the
// second that began 1.75 s after a Worker had loaded: in 10 of 16 new computers
// the first fork took as long as was left of it, 317 to 1,030 ms, and 48 to 72 in
// the others. So this looks for more than one, which a busy host system can cause.
test("a new computer starts its first Worker promptly", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const times: number[] = [];
  for (const idleMs of [1400, 1500, 1600, 1700, 1800, 1900]) {
    const result = await runProbe(page, baseURL, ["first", String(idleMs)], true);
    expect(result.status, JSON.stringify(result)).toBe(0);
    times.push(Number(result.stdout));
  }
  console.log(`[launch-after-idle] ${test.info().project.name} first ${times.join(" ")}`);
  expect(times.filter(time => time >= 300).length, `first fork (ms): ${times.join(" ")}`).toBeLessThanOrEqual(1);
});

for (const directSyscalls of [true, false]) {
  test(`an idle computer starts Workers promptly with direct syscalls ${directSyscalls ? "on" : "off"}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const result = await runProbe(page, baseURL, [], directSyscalls);
    expect(result.status, JSON.stringify(result)).toBe(0);
    expect(result.stderr).toBe("");
    const lines = result.stdout.trim().split("\n").map(line => line.split(" "));
    expect(lines.map(([operation]) => operation), result.stdout).toEqual(["fork", "places", "exec", "spawn", "thread"]);
    console.log(`[launch-after-idle] ${test.info().project.name} direct=${directSyscalls ? "on" : "off"} `
      + result.stdout.trim().replaceAll("\n", "; "));
    for (const [operation, ...times] of lines) {
      expect(times, result.stdout).toHaveLength(3);
      // Of the forks from new places, only the first has been seen to stall.
      const judged = operation === "places" ? 2 : 1;
      expect(times.map(Number).sort((a, b) => a - b)[judged], `${operation} (ms): ${times.join(" ")}`).toBeLessThan(STALL_FREE_MS);
    }
  });
}
