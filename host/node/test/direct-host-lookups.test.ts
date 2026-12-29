import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ABI_SYSCALLS } from "../../src/generated/abi";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

// A process Worker looks names up in host directories itself
// (host/node/src/direct/host-lookup-imports.ts). The probe prints what every
// lookup says, which must be what the kernel Worker says on the channel, and
// the kernel's counters show which path answered.
const source = new URL("../../test/fixtures/direct-host-lookups.c", import.meta.url);
let probe: ReturnType<typeof compileSdkFixture>;
let image: Uint8Array;

beforeAll(async () => {
  probe = compileSdkFixture(source);
  const fs = KandeloImageFs.create();
  for (const directory of ["/bin", "/etc", "/mnt"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/bin/probe", readFileSync(probe.programPath), 0o755);
  fs.writeFile("/etc/probe-file", new TextEncoder().encode("in the image"), 0o644);
  fs.symlink("/mnt/work/one/two", "/to-host");
  image = await fs.saveImage();
}, 120_000);

afterAll(() => probe?.cleanup());

async function run(directSyscalls: boolean, ...args: string[]) {
  const hostPath = mkdtempSync(join(tmpdir(), "kandelo-host-lookups-"));
  mkdirSync(join(hostPath, "one/two/three"), { recursive: true });
  writeFileSync(join(hostPath, "one/two/three/file"), "hello");
  symlinkSync("one/two", join(hostPath, "inside"));
  symlinkSync("/etc", join(hostPath, "outside"));
  symlinkSync("nowhere", join(hostPath, "dangling"));
  symlinkSync("loop", join(hostPath, "loop"));
  let output = "";
  const host = new NodeKernelHost({
    rootfsImage: image,
    directSyscalls,
    extraMounts: [{ mountPoint: "/mnt/work", hostPath, uid: 1000, gid: 1000 }],
    onStdout: (_pid, bytes) => { output += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { output += new TextDecoder().decode(bytes); },
  });
  try {
    await host.init();
    const { exit } = await host.spawnFromVfs("/bin/probe", ["probe", "/mnt/work", ...args], { uid: 0, gid: 0 });
    const status = await exit;
    return { status, output, counts: await host.getDirectSyscallCounts() };
  } finally {
    await host.destroy();
    rmSync(hostPath, { recursive: true, force: true });
  }
}

it("answers host lookups in the program's thread as the channel does", async () => {
  const [direct, channel] = await Promise.all([run(true), run(false)]);
  expect(channel.status, channel.output).toBe(0);
  expect(channel.output).toContain("lstat one/two/three/file: 100644 1000:1000 5 ino!=0");
  expect(channel.output).toContain("list /mnt: entries, work 1 times");
  expect(direct.output).toBe(channel.output);
  expect(direct.status).toBe(0);
  const count = (name: "Stat" | "Lstat" | "Access" | "Open" | "Openat" | "Fstatat" | "Getcwd"
    | "Chdir" | "Fchdir" | "Readlink" | "Readlinkat" | "Realpath") =>
    direct.counts?.find(({ nr }) => nr === ABI_SYSCALLS[name]) ?? { direct: 0, fallback: 0 };
  const context = JSON.stringify(direct.counts);
  for (const name of ["Stat", "Lstat", "Access", "Fstatat", "Getcwd", "Chdir", "Fchdir", "Readlink", "Readlinkat", "Realpath"] as const) {
    expect(count(name).fallback, `${name}: ${context}`).toBe(0);
    expect(count(name).direct, `${name}: ${context}`).toBeGreaterThan(0);
  }
  expect(count("Lstat").direct + count("Stat").direct + count("Fstatat").direct, context).toBeGreaterThanOrEqual(40);
  // An open of a host file makes a descriptor only the kernel Worker can
  // hold; one that finds nothing ends in the program's thread.
  const opens = count("Open").fallback + count("Openat").fallback;
  expect(opens, context).toBeGreaterThanOrEqual(3);
  expect(opens, context).toBeLessThanOrEqual(8);
}, 120_000);
