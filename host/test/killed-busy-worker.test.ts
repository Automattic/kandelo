/**
 * Retiring a thread that makes no further system call, on Node: the same
 * programs as apps/browser-demos/test/killed-busy-worker.spec.ts. Node stops
 * a terminated Worker's Wasm loop itself, so its programs get no retirement
 * checks; this covers the kernel worker's side, which both hosts share.
 */
import { afterAll, beforeAll, expect, it, vi } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { readFileSync } from "node:fs";
import { resolveBinary } from "../src/shared/binary-resolver";
import { internals, NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

type Fixture = ReturnType<typeof compileSdkFixture>;
const source = new URL("./fixtures/killed-busy-worker.c", import.meta.url);
const built: Record<"threads" | "forks" | "loads" | "linked" | "shared" | "library", Fixture> = {} as never;

beforeAll(() => {
  built.threads = compileSdkFixture(source, ["-pthread"]);
  built.forks = compileSdkFixture(source, ["-DFORKS"], { forkInstrument: true });
  built.loads = compileSdkFixture(source, ["-DLOADS", "-ldl", "-Wl,--no-kandelo-fork-for-plugins"], {
    forkInstrument: true,
  });
  built.library = compileSdkFixture(source, ["-DLIBRARY", "-shared", "-fPIC"]);
  built.shared = compileSdkFixture(source, [
    "-DLIBRARY", "-shared", "-fkandelo-shared-libraries", "-Wl,-soname,libcompute.so",
  ], { forkInstrument: true, forkInstrumentArgs: ["--entry", "env.fork"] });
  built.linked = compileSdkFixture(source, ["-DLINKED", built.shared.programPath], { forkInstrument: true });
}, 600_000);
afterAll(() => { for (const fixture of Object.values(built)) fixture.cleanup(); });

/** Run `use` on a computer that has `program` as /bin/probe, and destroy it. */
async function onComputer(program: keyof typeof built, use: (host: NodeComputer, retired: readonly string[]) => Promise<number>) {
  const fs = KandeloImageFs.create();
  let image: Uint8Array;
  try {
    for (const path of ["/bin", "/lib", "/tmp"]) fs.mkdir(path, path === "/tmp" ? 0o1777 : 0o755);
    fs.writeFile("/bin/probe", new Uint8Array(readFileSync(built[program].programPath)), 0o755);
    fs.writeFile("/lib/libcompute.so", new Uint8Array(readFileSync(built[program === "linked" ? "shared" : "library"].programPath)), 0o755);
    image = await fs.saveImage();
  } finally {
    fs.reset();
  }
  // Destroying the computer adds to the diagnostics if anything is still in use.
  const retired: string[] = [];
  const seen = { status: -1, stdout: "", stderr: "", diagnostics: [] as string[] };
  const host = new NodeComputer({
    onStdout: (_pid, data) => { seen.stdout += new TextDecoder().decode(data); },
    onStderr: (_pid, data) => { seen.stderr += new TextDecoder().decode(data); },
    onHostDiagnostic: ({ message }) => { seen.diagnostics.push(message); },
  }, {
    onProcessGenerationEvent: (event) => { if (event.kind === "retired") retired.push(event.leaseDisposition); },
  });
  try {
    await host.start({
      from: image,
      kernel: Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer,
    });
    seen.status = await use(host, retired);
    // An image can be saved once nothing of any program is left.
    await vi.waitFor(() => internals(host).exportRootfsImage(), { timeout: 20_000, interval: 50 });
  } finally {
    await host.destroy();
  }
  return seen;
}

it.each([
  ["loop", "threads"], ["recursion", "threads"], ["thread-loop", "threads"], ["wait", "threads"],
  ["fork", "forks"], ["side-module", "loads"], ["shared-library", "linked"],
  ["exec", "threads"], ["exec-killed", "threads"], ["thread-exec", "threads"], ["thread-exit", "threads"],
] as const)("a retired busy thread does not hold up its process: %s", async (mode, program) => {
  expect(await onComputer(program, async (host, retired) => {
    const status = await (await host.spawn("/bin/probe", ["probe", mode])).exit;
    // Node says when a terminated Worker has ended, so this host never has to
    // explain one that did not leave by itself ("no-more-calls" in a browser).
    if (mode === "loop" || mode === "recursion" || mode === "thread-loop") {
      await vi.waitFor(() => expect(retired).toEqual(["quiescent", "quiescent"]), { timeout: 20_000, interval: 20 });
    }
    return status;
  })).toEqual({ status: 0, stdout: "gone\n", stderr: "", diagnostics: [] });
}, 60_000);

it("a program that the embedder ends while exec waits for a busy thread leaves nothing", async () => {
  const seen = await onComputer("threads", async (host) => {
    const { pid, exit } = await host.spawn("/bin/probe", ["probe", "child", "exec"]);
    // The kernel has the new command line since it committed the exec.
    await vi.waitFor(async () => {
      const program = (await internals(host).enumProcs()).find((process) => process.pid === pid);
      expect(program?.cmdline).toBe("probe child replaced");
    }, { timeout: 30_000, interval: 5 });
    const start = performance.now();
    await internals(host).terminateProcess(pid, 137);
    // Not after the 5 seconds that exec gives the old program's threads.
    expect(performance.now() - start).toBeLessThan(4_000);
    return exit;
  });
  expect(seen).toEqual({ status: 137, stdout: "r", stderr: "", diagnostics: [] });
}, 60_000);
