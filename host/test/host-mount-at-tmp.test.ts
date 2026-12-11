import { afterEach, describe, expect, it } from "vitest";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";

const hosts: NodeKernelHost[] = [];
const directories: string[] = [];
afterEach(async () => {
  for (const host of hosts.splice(0)) await host.destroy();
  for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true });
});

async function image(): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.mkdir("/bin", 0o755);
  for (const program of ["bash", "coreutils"]) {
    fs.writeFile(`/bin/${program}`, readFileSync(resolveBinary(`programs/wasm32/${program}/${program}.wasm`)), 0o755);
  }
  for (const name of ["cat", "mkfifo", "stat"]) fs.symlink("/bin/coreutils", `/bin/${name}`);
  fs.mkdir("/tmp", 0o1777);
  return fs.saveImage();
}

async function run(hostPath: string, script: string): Promise<string> {
  let out = "";
  const host = new NodeKernelHost({
    rootfsImage: await image(),
    extraMounts: [{ mountPoint: "/tmp", hostPath, uid: 1000, gid: 1000, exclusiveNativeWriters: true }],
    onStdout: (_pid, data) => { out += new TextDecoder().decode(data); },
  });
  hosts.push(host);
  await host.init();
  const { exit } = await host.spawnFromVfs("/bin/bash", ["bash", "-c", script], {
    uid: 1000, gid: 1000, env: ["PATH=/bin"],
  });
  expect(await exit).toBe(0);
  return out;
}

describe("a host directory mounted at /tmp", () => {
  it("serves /tmp in place of the kernel's tmpfs, special files included", async () => {
    const hostPath = mkdtempSync(join(tmpdir(), "kandelo-tmp-mount-"));
    directories.push(hostPath);
    chmodSync(hostPath, 0o1777);
    writeFileSync(join(hostPath, "from-host"), "native\n");

    const out = await run(hostPath, [
      "cat /tmp/from-host",
      "echo guest > /tmp/made && echo appended >> /tmp/made",
      "stat -c '%a %u:%g' /tmp",
      "mkfifo /tmp/fifo && stat -c %F /tmp/fifo",
      "{ echo through the fifo > /tmp/fifo & } && cat /tmp/fifo && wait",
      "cat /proc/mounts",
    ].join("\n"));

    const [fromHost, mode, fifoType, fifoData, ...mounts] = out.trimEnd().split("\n");
    expect(fromHost).toBe("native");
    expect(readFileSync(join(hostPath, "made"), "utf8")).toBe("guest\nappended\n");
    expect(mode).toBe("1777 1000:1000");
    expect(fifoType).toBe("fifo");
    expect(fifoData).toBe("through the fifo");
    // The kernel no longer mounts its tmpfs there; /run keeps its own.
    expect(mounts.filter((line) => line.split(" ")[1] === "/tmp")).toEqual([]);
    expect(mounts.some((line) => line.startsWith("tmpfs /run tmpfs "))).toBe(true);
  });
});
