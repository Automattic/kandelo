/**
 * The four engines the shared-library measurements run on, behind one
 * interface. WHY TypeScript: it drives the Node host API and Playwright.
 */
import { execFileSync, spawn } from "node:child_process";
import { createServer, type Server } from "node:http";
import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { TimedRun } from "./machine";

const here = fileURLToPath(new URL(".", import.meta.url));
export const root = resolve(here, "../..");
export type EngineName = "node" | "chromium" | "firefox" | "webkit";

export interface Engine {
  /** `gpu` starts every program in the memory group that has the GPU. A
   * browser then needs kandelo_gpu_executor32.wasm beside the images. */
  boot(image: string, gpu?: boolean): Promise<void>;
  run(argv: string[]): Promise<TimedRun>;
  hold(path: string): Promise<void>;
  stats(): Promise<any>;
  /** Guest memory of the group that `gpu` started, in bytes. */
  groupMemory(): Promise<number>;
  errors(): Promise<string>;
  /** Physical memory of every process of the engine, in bytes. */
  footprint(): Promise<number>;
  close(): Promise<void>;
}

function footprintOf(pids: number[]): number {
  let total = 0;
  for (const pid of pids) {
    try {
      const text = execFileSync("/usr/bin/footprint", ["-p", String(pid), "--noCategories"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
      const match = /phys_footprint: ([\d.]+) (KB|MB|GB|B)/.exec(text) ?? /Footprint: ([\d.]+) (KB|MB|GB|B)/.exec(text);
      if (match) total += Number(match[1]) * { B: 1, KB: 1024, MB: 1024 ** 2, GB: 1024 ** 3 }[match[2] as "B"]!;
    } catch { /* the process ended */ }
  }
  return total;
}

function processes(): { pid: number; parent: number; command: string }[] {
  return execFileSync("/bin/ps", ["-axo", "pid=,ppid=,command="], { encoding: "utf8", maxBuffer: 1 << 26 })
    .split("\n").map((line) => /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line)).filter((m) => m !== null)
    .map((m) => ({ pid: Number(m![1]), parent: Number(m![2]), command: m![3]! }));
}

export const settle = (ms: number) => new Promise((done) => setTimeout(done, ms));

async function nodeEngine(): Promise<Engine> {
  const child = spawn(process.execPath, ["--expose-gc", "--import", "tsx", join(here, "node-machine.ts")],
    { cwd: join(root, "host"), stdio: ["ignore", "inherit", "inherit", "ipc"] });
  let next = 0;
  const waiting = new Map<number, { done(value: any): void; fail(error: Error): void }>();
  child.on("message", ({ id, value, error }: any) => {
    const entry = waiting.get(id)!;
    waiting.delete(id);
    if (error) entry.fail(new Error(error)); else entry.done(value);
  });
  child.on("exit", (code) => { for (const { fail } of waiting.values()) fail(new Error(`node ended (${code})`)); });
  const call = (name: string, ...args: unknown[]) => new Promise<any>((done, fail) => {
    waiting.set(++next, { done, fail });
    child.send({ id: next, name, args });
  });
  return {
    boot: (image, gpu = false) => call("boot", image, gpu),
    run: (argv) => call("run", argv),
    hold: (path) => call("hold", path),
    stats: () => call("stats"),
    groupMemory: () => call("groupMemory"),
    errors: () => call("errors"),
    footprint: async () => footprintOf([child.pid!]),
    close: async () => { child.kill("SIGKILL"); },
  };
}

function serve(directories: string[]): Promise<{ server: Server; url: string }> {
  const types: Record<string, string> = { html: "text/html", js: "text/javascript", wasm: "application/wasm" };
  const server = createServer((request, response) => {
    const name = decodeURIComponent(new URL(request.url!, "http://x").pathname);
    const file = directories.map((directory) => join(directory, name === "/" ? "index.html" : name)).find(existsSync);
    response.setHeader("Cross-Origin-Opener-Policy", "same-origin");
    response.setHeader("Cross-Origin-Embedder-Policy", "require-corp");
    response.setHeader("Cross-Origin-Resource-Policy", "cross-origin");
    if (!file) { response.statusCode = 404; response.end(); return; }
    response.setHeader("Content-Type", types[file.split(".").pop()!] ?? "application/octet-stream");
    response.end(readFileSync(file));
  });
  return new Promise((done) => server.listen(0, "127.0.0.1", () =>
    done({ server, url: `http://127.0.0.1:${(server.address() as any).port}/` })));
}

async function browserEngine(name: "chromium" | "firefox" | "webkit", images: string): Promise<Engine> {
  const playwright = createRequire(join(root, "apps/browser-demos/package.json"))("@playwright/test");
  const { server, url } = await serve([process.env.KANDELO_SHLIB_BENCH_DIST!, images]);
  const before = new Set(processes().map(({ pid }) => pid));
  const running = await playwright[name].launchServer({ headless: true });
  const browser = await playwright[name].connect(running.wsEndpoint());
  const page = await (await browser.newContext()).newPage();
  page.on("pageerror", (error: Error) => console.error("page error:", error.message));
  page.on("crash", () => console.error("page crashed"));
  await page.goto(url);
  await page.waitForFunction(() => document.title === "ready");
  // Other Playwright browsers may run on this machine. Chromium and Firefox
  // keep their processes below the one started here. WebKit's belong to
  // launchd, so take those that appeared while this page opened.
  const appeared = new Set(processes()
    .filter(({ pid, command }) => !before.has(pid) && command.includes("ms-playwright/webkit"))
    .map(({ pid }) => pid));
  const own = (): number[] => {
    const all = processes();
    if (name === "webkit") return all.filter(({ pid }) => appeared.has(pid)).map(({ pid }) => pid);
    const found = new Set([running.process().pid as number]);
    for (let size = 0; size !== found.size;) {
      size = found.size;
      for (const { pid, parent } of all) if (found.has(parent)) found.add(pid);
    }
    return [...found];
  };
  const call = (method: string, ...args: unknown[]) =>
    page.evaluate(([method, args]: any) => (window as any).bench[method](...args), [method, args]);
  return {
    boot: (image, gpu = false) => call("boot", `/${image.slice(images.length + 1)}`, gpu),
    run: (argv) => call("run", argv),
    hold: (path) => call("hold", path),
    stats: () => call("stats"),
    groupMemory: () => call("groupMemory"),
    errors: () => call("errors"),
    footprint: async () => footprintOf(own()),
    close: async () => { await browser.close(); await running.close(); server.close(); },
  };
}

/** Start one engine process. `images` is the directory its images lie in. */
export function startEngine(name: EngineName, images: string): Promise<Engine> {
  return name === "node" ? nodeEngine() : browserEngine(name, resolve(images));
}
