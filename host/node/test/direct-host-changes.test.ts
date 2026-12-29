import { chmodSync, lstatSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ABI_SYSCALLS } from "../../src/generated/abi";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

// A process Worker changes names and attributes in host directories itself
// (host/node/src/direct/host-lookup-imports.ts). The probe prints what every call
// says and leaves, which must be what the kernel Worker does on the channel,
// and the kernel's counters show which path answered.
const source = new URL("../../test/fixtures/direct-host-changes.c", import.meta.url);
let probe: ReturnType<typeof compileSdkFixture>;
let image: Uint8Array;

beforeAll(async () => {
  probe = compileSdkFixture(source, ["-pthread"], { forkInstrument: true });
  const fs = KandeloImageFs.create();
  for (const directory of ["/bin", "/mnt", "/srv", "/tmp"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/bin/probe", readFileSync(probe.programPath), 0o755);
  image = await fs.saveImage();
}, 120_000);

afterAll(() => probe?.cleanup());

/** Every entry below `root`: its kind and native mode, and its bytes or target. */
function tree(root: string): string[] {
  return readdirSync(root, { recursive: true, withFileTypes: true }).map((entry) => {
    const path = join(entry.parentPath, entry.name);
    const what = entry.isDirectory() ? "directory"
      : entry.isSymbolicLink() ? `-> ${readlinkSync(path)}`
      : JSON.stringify(readFileSync(path, "latin1"));
    return `${relative(root, path)} ${(lstatSync(path).mode & 0o7777).toString(8)} ${what}`;
  }).sort();
}

async function run(directSyscalls: boolean, nativePermissions: boolean, ...args: string[]) {
  const hostPath = mkdtempSync(join(tmpdir(), "kandelo-host-changes-"));
  chmodSync(hostPath, 0o755); // so that the probe's other user reaches it
  let output = "";
  const collect = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
  const host = new NodeKernelHost({
    rootfsImage: image,
    directSyscalls,
    extraMounts: [{ mountPoint: "/mnt/work", hostPath, uid: 1000, gid: 1000, nativePermissions }],
    onStdout: collect,
    onStderr: collect,
  });
  try {
    await host.init();
    const { exit } = await host.spawnFromVfs("/bin/probe", ["probe", "/mnt/work", ...args], { uid: 0, gid: 0 });
    const status = await exit;
    return { status, output, counts: await host.getDirectSyscallCounts(), tree: tree(hostPath) };
  } finally {
    await host.destroy();
    rmSync(hostPath, { recursive: true, force: true });
  }
}

it.each([false, true])("changes host directories as the channel does (native permissions: %s)", async (native) => {
  const [direct, channel] = await Promise.all([run(true, native), run(false, native)]);
  expect(channel.status, channel.output).toBe(0);
  expect(channel.output).toContain("private: 100751 12:34");
  expect(channel.output).toContain("sticky/mine: 40700 2000:2000");
  expect(direct.output).toBe(channel.output);
  expect(direct.status).toBe(0);
  expect(direct.tree).toEqual(channel.tree);
  const context = JSON.stringify(direct.counts);
  for (const name of [
    "Mkdir", "Mkdirat", "Rmdir", "Unlink", "Unlinkat", "Rename", "Renameat", "Link", "Linkat", "Symlink", "Symlinkat",
    "Chmod", "Fchmod", "Fchmodat", "Chown", "Fchown", "Lchown", "Fchownat", "Utimensat", "Ftruncate",
  ] as const) {
    const count = direct.counts?.find(({ nr }) => nr === ABI_SYSCALLS[name])?.direct ?? 0;
    expect(count, `${name}: ${context}`).toBeGreaterThan(0);
  }
}, 120_000);
