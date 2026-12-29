import { afterEach, describe, expect, it } from "vitest";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";

const hosts: NodeKernelHost[] = [];
const directories: string[] = [];
afterEach(async () => {
  for (const host of hosts.splice(0)) await host.destroy();
  for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true });
});

/** An image with a shell and a /srv tree owned by 1000:1000. */
async function image(srvOwner = 1000): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.mkdir("/bin", 0o755);
  for (const program of ["bash", "coreutils"]) {
    fs.writeFile(`/bin/${program}`, readFileSync(resolveBinary(`programs/wasm32/${program}/${program}.wasm`)), 0o755);
  }
  fs.symlink("/bin/coreutils", "/bin/cat");
  fs.mkdir("/srv", 0o755, srvOwner, srvOwner);
  fs.mkdir("/srv/site", 0o750, 1000, 1000);
  fs.writeFile("/srv/site/index.html", new TextEncoder().encode("from the image\n"), 0o640);
  fs.chown("/srv/site/index.html", 1000, 1000);
  fs.symlink("site/index.html", "/srv/current", 1000, 1000);
  return fs.saveImage();
}

function parent(): string {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-seed-mount-"));
  directories.push(directory);
  return directory;
}

async function boot(rootfsImage: Uint8Array, hostPath: string, onStdout?: (data: Uint8Array) => void): Promise<NodeKernelHost> {
  const host = new NodeKernelHost({
    rootfsImage,
    extraMounts: [{ mountPoint: "/srv", hostPath, uid: 1000, gid: 1000, seedFromImage: true }],
    onStdout: (_pid, data) => onStdout?.(data),
  });
  hosts.push(host);
  await host.init();
  return host;
}

describe("extraMounts seedFromImage", () => {
  it("serves the image's tree from a new host directory", async () => {
    const hostPath = join(parent(), "srv");
    let out = "";
    const host = await boot(await image(), hostPath, (data) => { out += new TextDecoder().decode(data); });

    expect(readFileSync(join(hostPath, "site/index.html"), "utf8")).toBe("from the image\n");
    expect(statSync(join(hostPath, "site")).mode & 0o7777).toBe(0o750);
    expect(readlinkSync(join(hostPath, "current"))).toBe("site/index.html");

    const { exit } = await host.spawnFromVfs("/bin/bash", ["bash", "-c", "cat /srv/current && echo guest > /srv/site/made"], {
      uid: 1000, gid: 1000, env: ["PATH=/bin"],
    });
    expect(await exit).toBe(0);
    expect(out).toBe("from the image\n");
    expect(readFileSync(join(hostPath, "site/made"), "utf8")).toBe("guest\n");
  });

  it("mounts an existing host directory as it is", async () => {
    const hostPath = join(parent(), "srv");
    mkdirSync(hostPath);
    writeFileSync(join(hostPath, "kept"), "already here");
    await boot(await image(), hostPath);
    expect(readdirSync(hostPath)).toEqual(["kept"]);
  });

  it("refuses a tree the mount would present with a different owner, creating nothing", async () => {
    const where = parent();
    await expect(boot(await image(0), join(where, "srv"))).rejects.toThrow(/\/srv: it is owned by 0:0/);
    expect(readdirSync(where)).toEqual([]);
    expect(existsSync(join(where, "srv"))).toBe(false);
  });
});
