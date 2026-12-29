import { fstatSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ABI_SYSCALLS } from "../../src/generated/abi";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

// A process Worker opens, reads, writes and closes files in host directories
// itself (host/node/src/direct/host-lookup-imports.ts). The probe prints what
// every call says, which must be what the kernel Worker says on the channel,
// and the kernel's counters show which path answered.
const source = new URL("../../test/fixtures/direct-host-files.c", import.meta.url);
let probe: ReturnType<typeof compileSdkFixture>;
let image: Uint8Array;

beforeAll(async () => {
  probe = compileSdkFixture(source, ["-pthread"], { forkInstrument: true });
  const fs = KandeloImageFs.create();
  for (const directory of ["/bin", "/mnt"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/bin/probe", readFileSync(probe.programPath), 0o755);
  image = await fs.saveImage();
}, 120_000);

afterAll(() => probe?.cleanup());

/** This process's descriptors of the files in `paths`. */
function descriptorsOf(...paths: string[]): number[] {
  const wanted = new Set(paths.map((path) => statSync(path).ino));
  return Array.from({ length: 4096 }, (_, fd) => fd).filter((fd) => {
    try {
      return wanted.has(fstatSync(fd).ino);
    } catch {
      return false;
    }
  });
}

async function run(directSyscalls: boolean, ...args: string[]) {
  const hostPath = mkdtempSync(join(tmpdir(), "kandelo-host-files-"));
  const paths = [join(hostPath, "text"), join(hostPath, "big")];
  writeFileSync(paths[0]!, "hello, file\n");
  writeFileSync(paths[1]!, Uint8Array.from({ length: 300_000 }, (_, i) => (i * 7) ^ (i >> 8)));
  let output = "";
  let opened = () => {};
  const left = new Promise<void>((resolve) => { opened = resolve; });
  const host = new NodeKernelHost({
    rootfsImage: image,
    directSyscalls,
    extraMounts: [{ mountPoint: "/mnt/work", hostPath, uid: 1000, gid: 1000 }],
    onStdout: (_pid, bytes) => {
      output += new TextDecoder().decode(bytes);
      if (output.includes("opened\n")) opened();
    },
    onStderr: (_pid, bytes) => { output += new TextDecoder().decode(bytes); },
  });
  const forever = args[0] === "leave";
  let held: number[] = [];
  try {
    await host.init();
    const { exit } = await host.spawnFromVfs("/bin/probe", ["probe", "/mnt/work", ...args], { uid: 0, gid: 0 });
    if (forever) await left;
    const status = forever ? undefined : await exit;
    held = descriptorsOf(...paths);
    return { status, output, held, counts: await host.getDirectSyscallCounts(), files: paths.map((path) => readFileSync(path)) };
  } finally {
    await host.destroy();
    // Whatever the program left open, nothing outlives the machine.
    expect(descriptorsOf(...paths), "descriptors left open").toEqual([]);
    rmSync(hostPath, { recursive: true, force: true });
  }
}

it("uses host files in the program's thread as the channel does", async () => {
  const [direct, channel] = await Promise.all([run(true), run(false)]);
  expect(channel.status, channel.output).toBe(0);
  expect(channel.output).toContain("opened: 100644 1000:1000 12 at 0");
  expect(direct.output).toBe(channel.output);
  expect(direct.status).toBe(0);
  expect(direct.files).toEqual(channel.files);
  // The exit closed what the program had left open.
  expect(direct.held).toEqual([]);
  const count = (name: "Open" | "Openat" | "Read" | "Pread" | "Pwrite" | "Write" | "Writev" | "Readv" | "Fstat" | "Close") =>
    direct.counts?.find(({ nr }) => nr === ABI_SYSCALLS[name]) ?? { direct: 0, fallback: 0 };
  const context = JSON.stringify(direct.counts);
  for (const name of ["Read", "Pread", "Pwrite", "Write", "Writev", "Readv", "Fstat", "Close"] as const) {
    expect(count(name).direct, `${name}: ${context}`).toBeGreaterThan(0);
  }
  expect(count("Open").direct + count("Openat").direct, context).toBeGreaterThanOrEqual(10);
}, 120_000);

it("closes the files of a program that the machine's end stopped", async () => {
  const { held } = await run(true, "leave");
  expect(held.length).toBeGreaterThanOrEqual(1);
}, 120_000);
