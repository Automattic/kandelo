/**
 * Workers that a browser refuses late or takes an error from, and a computer
 * that is destroyed while it starts. The Worker supervisor makes a program's
 * Workers, so the tests change `Worker` there, in the script that it runs.
 *
 * WHY TypeScript: only a browser test can do this to a page's Workers.
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "../playwright-test";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";

const inRepository = (path: string) => fileURLToPath(new URL(`../../../${path}`, import.meta.url));
const PROGRAM_WORKER = /\/program\/browser\/program-worker\.ts/;
/** The tests speak to the Workers on this channel. */
const CHANNEL = "worker-refusals-test";

/** Code for the supervisor: without spares, and with `take` for each Worker that a program gets. */
// Vite serves the page a small module from the same file, which has its address.
const inSupervisor = (take: string) => `if (typeof WorkerGlobalScope !== "undefined") {
  const Engine = self.Worker, tests = new BroadcastChannel("${CHANNEL}");
  let on = false;
  tests.onmessage = ({ data }) => { on = data === "on"; tests.postMessage("done"); };
  self.Worker = class extends Engine {
    constructor(url, options) {
      const { stack } = new Error(), spare = !stack.includes("createWorker") || stack.includes("scheduleRefill");
      if (spare) throw new Error("no spare Workers");
      ${take}
    }
  };
}
`;
/** Its script is not there, as without a network. */
const NO_SCRIPT = inSupervisor("super(on ? new URL(\"/there-is-no-such-worker.js\", self.location.href) : url, options);");
/** Something in it throws once its program runs, and nothing catches that. */
const STRAY_ERROR = inSupervisor("super(url, on ? { ...options, name: \"stray\" } : options);") + `
if (typeof WorkerGlobalScope !== "undefined" && self.name === "stray") {
  const post = self.postMessage.bind(self);
  self.postMessage = (message, transfer) => {
    post(message, transfer ?? []);
    if (message?.type === "kandelo_life_lock_held") reportError(new Error("a stray error"));
  };
}
`;

let image: number[];
test.beforeAll(async () => {
  test.setTimeout(300_000);
  const { programPath, cleanup } = compileSdkFixture(
    new URL("../../../host/test/fixtures/ends-at-each-step.c", import.meta.url), ["-pthread"], { forkInstrument: true });
  const fs = KandeloImageFs.create(new Uint8Array(readFileSync(inRepository("local-binaries/kandelo_image_module32.wasm"))));
  for (const directory of ["/bin", "/tmp"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/bin/probe", readFileSync(programPath), 0o755);
  cleanup();
  image = Array.from(await fs.saveImage());
});

async function open(page: Page, baseURL: string, script?: RegExp, code?: string): Promise<string> {
  let changed = 0;
  if (script !== undefined) {
    await page.context().route(script, async (route) => {
      const response = await route.fetch();
      changed++;
      await route.fulfill({ response, body: code + await response.text() });
    });
  }
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  if (script !== undefined) await expect.poll(() => changed).toBeGreaterThan(0);
  return new URL(`/@fs${inRepository("host/src/owner/browser/computer.ts")}`, baseURL).href;
}

/** What the probe says for each way to start something, first with `code` at work and then without. */
async function tryEach(page: Page, baseURL: string, code: string): Promise<{ on: Record<string, string>; off: Record<string, string> }> {
  const moduleUrl = await open(page, baseURL, PROGRAM_WORKER, code);
  return page.evaluate(async ({ moduleUrl, image, CHANNEL }) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ moduleUrl);
    const text = new TextDecoder();
    let output = "", heard = (): void => {};
    const computer = new BrowserComputer({
      onStdout: (_pid: number, bytes: Uint8Array) => { output += text.decode(bytes); heard(); },
    });
    const tests = new BroadcastChannel(CHANNEL);
    const set = (state: string) => new Promise<void>((resolve) => {
      tests.onmessage = () => resolve();
      tests.postMessage(state);
    });
    const each = async (state: string) => {
      const said: Record<string, string> = {};
      for (const how of ["fork", "vfork", "spawn", "exec", "thread"]) {
        output = "";
        const ready = new Promise<void>((resolve) => { heard = () => { if (output.includes("ready\n")) resolve(); }; });
        await set("off");
        const { pid, exit } = await computer.spawn("/bin/probe", ["/bin/probe", how], { stdin: "open" });
        await ready;
        await set(state);
        computer.appendStdinData(pid, new TextEncoder().encode("\n"));
        said[how] = `${await exit} ${output.replace("ready\n", "").trim()}`.trim();
      }
      return said;
    };
    try {
      await computer.start({ from: new Uint8Array(image) });
      return { on: await each("on"), off: await each("off") };
    } finally {
      tests.close();
      await computer.destroy();
    }
  }, { moduleUrl, image, CHANNEL });
}

const RIGHT = { fork: "0 exit 7", vfork: "0 exit 7", spawn: "0 exit 7", exec: "7", thread: "0 joined" };
const REFUSED = "0 Resource temporarily unavailable";

test("a Worker whose script does not load was refused", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  expect(await tryEach(page, baseURL!, NO_SCRIPT)).toEqual({
    on: { fork: REFUSED, vfork: REFUSED, spawn: "0 signal 9", exec: "137", thread: REFUSED }, off: RIGHT,
  });
});

test("an uncaught error in a program's Worker ends that program and not the computer", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  expect(await tryEach(page, baseURL!, STRAY_ERROR)).toEqual({
    on: { fork: "0 signal 11", vfork: "0 signal 11", spawn: "0 signal 11", exec: "139", thread: REFUSED }, off: RIGHT,
  });
});

test("a computer that is destroyed while it starts leaves nothing, and starts later", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const moduleUrl = await open(page, baseURL!);
  // The kernel does not come before the test lets it.
  let asked!: () => void, release!: () => void;
  const waits = new Promise<void>((resolve) => { asked = resolve; });
  const released = new Promise<void>((resolve) => { release = resolve; });
  await page.route(/kernel\.wasm/, async (route) => {
    asked();
    await released;
    await route.continue();
  });
  // Handles outlive one evaluation.
  const state = await page.evaluateHandle(async ({ moduleUrl, image }) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ moduleUrl);
    const made = { workers: 0 };
    const Engine = self.Worker;
    self.Worker = class extends Engine {
      constructor(...how: ConstructorParameters<typeof Worker>) { super(...how); made.workers++; }
    };
    const start = () => {
      const computer = new BrowserComputer();
      const started = computer.start({ from: new Uint8Array(image), savedComputer: { name: "destroyed-while-it-starts" } });
      return { computer, outcome: started.then(() => "started", (error: Error) => error.message) };
    };
    const inOneTurn = start();
    await inOneTurn.computer.destroy();
    return { made, start, inOneTurn, during: start() };
  }, { moduleUrl, image });
  await waits;
  expect(await state.evaluate(async ({ made, inOneTurn, during }) => {
    await during.computer.destroy();
    return { outcomes: [await inOneTurn.outcome, await during.outcome], workers: made.workers };
  })).toEqual({ outcomes: ["kernel host destroyed", "kernel host destroyed"], workers: 0 });
  release();
  // The lock of the saved computer is free again.
  expect(await state.evaluate(async ({ start }) => {
    const { computer, outcome } = start();
    const started = await outcome;
    const status = await (await computer.spawn("/bin/probe", ["/bin/probe", "child"])).exit;
    await computer.destroy();
    return { started, status };
  })).toEqual({ started: "started", status: 7 });
});
