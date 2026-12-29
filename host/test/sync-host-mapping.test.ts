import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A program's changes to a mapped file of a host directory are in the file
// when it has synchronized it, while it still has the file mapped.
let probe: ReturnType<typeof compileSdkFixture>;
let image: Uint8Array;

beforeAll(async () => {
  probe = compileSdkFixture(new URL("./fixtures/sync-host-mapping.c", import.meta.url), []);
  const fs = KandeloImageFs.create();
  for (const directory of ["/bin", "/mnt"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/bin/probe", readFileSync(probe.programPath), 0o755);
  image = await fs.saveImage();
}, 120_000);

afterAll(() => probe?.cleanup());

it.each(["fsync", "range"])("%s writes the changes made through a mapping", async (how) => {
  const hostPath = mkdtempSync(join(tmpdir(), "kandelo-sync-mapping-"));
  writeFileSync(join(hostPath, "file"), "first");
  let output = "";
  let done = () => {};
  const synchronized = new Promise<void>((resolve) => { done = resolve; });
  const show = (_pid: number, bytes: Uint8Array) => {
    output += new TextDecoder().decode(bytes);
    if (output.includes("done\n")) done();
  };
  const host = new NodeKernelHost({
    rootfsImage: image,
    extraMounts: [{ mountPoint: "/mnt/work", hostPath, uid: 0, gid: 0 }],
    onStdout: show,
    onStderr: show,
  });
  try {
    await host.init();
    const { exit } = await host.spawnFromVfs("/bin/probe", ["probe", how, "/mnt/work/file"], { uid: 0, gid: 0 });
    // It either gets there or ends with its reason in the output.
    await Promise.race([synchronized, exit]);
    expect(output).toBe("done\n");
    expect(readFileSync(join(hostPath, "file"), "utf8")).toBe("after");
  } finally {
    await host.destroy();
    rmSync(hostPath, { recursive: true, force: true });
  }
}, 60_000);
