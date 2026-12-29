/**
 * Retiring a thread that makes no further system call, on Node: the same
 * programs as apps/browser-demos/test/killed-busy-worker.spec.ts. Node stops
 * a terminated Worker's Wasm loop itself, so its programs get no retirement
 * checks; this covers the kernel worker's side, which both hosts share.
 */
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { readFileSync } from "node:fs";
import { resolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

type Fixture = ReturnType<typeof compileSdkFixture>;
const source = new URL("../../test/fixtures/killed-busy-worker.c", import.meta.url);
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

it.each([
  ["loop", "threads"], ["recursion", "threads"], ["thread-loop", "threads"], ["wait", "threads"],
  ["fork", "forks"], ["side-module", "loads"], ["shared-library", "linked"],
  ["exec", "threads"], ["thread-exec", "threads"], ["thread-exit", "threads"],
] as const)("a retired busy thread does not hold up its process: %s", async (mode, program) => {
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
  let stdout = "";
  let stderr = "";
  const host = new NodeKernelHost({
    rootfsImage: image,
    onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
    onStderr: (_pid, data) => { stderr += new TextDecoder().decode(data); },
  });
  try {
    await host.init(Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer);
    const { exit } = await host.spawnFromVfs("/bin/probe", ["probe", mode]);
    const status = await exit;
    expect({ status, stdout, stderr }).toEqual({ status: 0, stdout: "gone\n", stderr: "" });
  } finally {
    await host.destroy();
  }
}, 60_000);
