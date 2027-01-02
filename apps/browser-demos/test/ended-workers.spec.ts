import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { expect, test, type Page } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { sharedMemoryProgramPath } from "../../../host/src/program/shared-memory-program";
import { WORKER_EXISTS_LOCK } from "../../../host/src/supervisor/life-lock";
import {
  buildContinuationLibraryFixture, CONTINUATION_LIBRARIES, CONTINUATION_LIBRARY_CASES,
} from "../../../host/test/continuation-library-fixture";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { groupedProgram, groupedProgramFiles } from "../../../host/test/support/grouped-program-files";
import { buildImage } from "../../../host/test/support/shared-library-computer";

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
// In WebKit a Worker ends only once each of its Wasm instances was collected.
// One reference too many in the host's code, and the Worker stays with the
// memory of its process. No program notices, until WebKit refuses memory after
// about thirty programs. So this runs one program of each kind that keeps
// instances in its own way, and waits until no Worker is left. If one stays,
// the test runs out of time in that wait: look for what still refers to an
// instance of a program of the kind it names.
//
// Other engines let the host end a Worker at any time.
test.skip(({ browserName }) => browserName !== "webkit", "only JavaScriptCore makes a Worker wait for its instances");

const root = resolve(import.meta.dirname, "../../..");
const GROUPED = ["fork", "pthread", "pthread-fork"];
interface Run { path: string; argv: string[]; grouped?: true; prints: string }

/** One of the programs that open libraries, and suspend and resume fibers in them. */
const fibers = (program: string) => ({ mode, stdout }: { mode?: string; stdout: string }): Run =>
  ({ path: `/bin/${program}`, argv: ["fibers", ...CONTINUATION_LIBRARIES, ...(mode ? [mode] : [])], prints: stdout });
// It starts program-b, which is linked in the same way.
const linked: Run = { path: "/bin/program-a", argv: ["program-a"], prints: "program-a passed\n" };

const KINDS: Record<string, Run[]> = {
  "linked against libraries": [linked],
  "with opened libraries, fibers and threads": CONTINUATION_LIBRARY_CASES.filter(({ forks }) => !forks).map(fibers("fibers")),
  "that also fork and vfork": CONTINUATION_LIBRARY_CASES.map(fibers("forking-fibers")),
  "in a memory group": [
    { ...linked, grouped: true },
    ...GROUPED.map((name): Run => {
      const { args = [], prints } = groupedProgram(name);
      return { path: `/bin/grouped-${name}`, argv: [name, ...args], grouped: true, prints: prints.at(-1)! };
    }),
  ],
};

let directory: string;
const cleanups: (() => void)[] = [];

test.beforeAll(async () => {
  test.setTimeout(900_000);
  mkdirSync(join(root, ".scratch"), { recursive: true });
  directory = mkdtempSync(join(root, ".scratch/ended-workers-"));
  cleanups.push(() => rmSync(directory, { recursive: true, force: true }));
  const sleeper = compileSdkFixture(new URL("../../../host/test/fixtures/in-thread-teardown.c", import.meta.url), ["-pthread"]);
  cleanups.push(sleeper.cleanup);
  const continuation = buildContinuationLibraryFixture();
  cleanups.push(continuation.cleanup);
  const grouped = groupedProgramFiles();
  cleanups.push(grouped.cleanup);
  execFileSync("bash", [join(root, "host/test/fixtures/shared-libraries/build.sh"), directory], { cwd: root, stdio: "pipe" });

  const files: Record<string, string | Uint8Array> = {
    "/bin/sleeper": sleeper.programPath,
    "/bin/fibers": continuation.programPath,
    "/bin/forking-fibers": continuation.forkingPath,
    ...Object.fromEntries(continuation.libraries),
  };
  for (const name of GROUPED) files[`/bin/grouped-${name}`] = grouped.build(groupedProgram(name)).groupedBytes;
  for (const [path, name] of [
    ["/bin/program-a", "program-a.wasm"], ["/bin/program-b", "program-b.wasm"],
    ["/usr/lib/libbase.so.1", "libbase.so.1"], ["/usr/lib/libtop.so.1", "libtop.so.1"],
  ] as const) {
    files[path] = join(directory, name);
    files[sharedMemoryProgramPath(createHash("sha256").update(readFileSync(files[path])).digest("hex"))] =
      join(directory, "grouped", name);
  }
  writeFileSync(join(directory, "disk.image"), await buildImage(files));
  writeFileSync(join(directory, "kernel.wasm"), readFileSync(resolveBinary("kernel.wasm")));
  writeFileSync(join(directory, "index.html"), "<!doctype html><title>Ended Workers</title>");
});
test.afterAll(() => { for (const cleanup of cleanups.reverse()) cleanup(); });

type Host = typeof import("../../../host/src/owner/browser/computer");
/** `boot` leaves these in the page. */
type ComputerWindow = Window & { computer: InstanceType<Host["BrowserComputer"]>; internals: Host["internals"]; output: string };

/** Start a computer that keeps running between the calls of a test. */
async function boot(page: Page): Promise<void> {
  await page.goto(`/@fs${directory}/index.html`);
  await page.evaluate(async ({ root, directory }) => {
    const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
    const [kernelWasm, vfsImage] = await Promise.all(["kernel.wasm", "disk.image"]
      .map((name) => fetch(`/@fs${directory}/${name}`).then((response) => response.arrayBuffer())));
    const page = window as unknown as ComputerWindow;
    Object.assign(page, { output: "", internals });
    const append = (bytes: Uint8Array) => { page.output += new TextDecoder().decode(bytes); };
    page.computer = new BrowserComputer({ onStdout: (_pid: number, data: Uint8Array) => append(data), onStderr: (_pid: number, data: Uint8Array) => append(data) });
    await internals(page.computer).start({ from: vfsImage, kernel: kernelWasm, transferImage: true });
  }, { root, directory });
}

/** Resolves once no Worker of a program is left: only then does the engine
 * grant the lock that each of them shares to one alone. */
async function everyWorkerEnded(page: Page, of: string): Promise<void> {
  await test.step(`wait until the Workers of ${of} have ended`, () =>
    page.evaluate((lock) => navigator.locks.request(lock, () => {}), WORKER_EXISTS_LOCK));
}

for (const [kind, runs] of Object.entries(KINDS)) {
  test(`the Workers of programs ${kind} end`, async ({ page }) => {
    test.setTimeout(180_000);
    await boot(page);
    for (const { path, argv, grouped, prints } of runs) {
      const result = await page.evaluate(async ({ path, argv, grouped }) => {
        const page = window as unknown as ComputerWindow;
        page.output = "";
        const { exit } = await page.internals(page.computer).spawn(path, argv, grouped
          ? { memoryGroup: { create: { name: "test", memoryBytes: 4096 * 65536 }, joinExisting: true } } : {});
        return { status: await exit, output: page.output };
      }, { path, argv, grouped });
      expect(result, argv.join(" ")).toMatchObject({ status: 0, output: expect.stringContaining(prints) });
      await everyWorkerEnded(page, argv.join(" "));
    }
    await page.evaluate(() => (window as unknown as ComputerWindow).computer.destroy());
  });
}

test("the Workers of a program that the host ends while it sleeps end", async ({ page }) => {
  test.setTimeout(120_000);
  await boot(page);
  const held = await page.evaluate(async (lock) => {
    const page = window as unknown as ComputerWindow;
    const { pid } = await page.computer.spawn("/bin/sleeper", ["sleeper", "threads"]);
    while (!page.output.includes("asleep")) await new Promise((resolve) => setTimeout(resolve, 5));
    const held = ((await navigator.locks.query()).held ?? []).filter(({ name }) => name === lock).length;
    await page.internals(page.computer).terminateProcess(pid);
    return held;
  }, WORKER_EXISTS_LOCK);
  // The main thread and eight others. This also shows that the wait below, and
  // the one of the other tests, waits for something.
  expect(held).toBe(9);
  await everyWorkerEnded(page, "the sleeping program");
  await page.evaluate(() => (window as unknown as ComputerWindow).computer.destroy());
});
