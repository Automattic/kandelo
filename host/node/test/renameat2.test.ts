import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => { program = compileSdkFixture(new URL("../../test/fixtures/renameat2.c", import.meta.url)); }, 60_000);
afterAll(() => program?.cleanup());

it("renames without replacing, in the root file system and in a host directory", async () => {
  const hostPath = mkdtempSync(join(tmpdir(), "kandelo-renameat2-"));
  const image = KandeloImageFs.create();
  for (const directory of ["/bin", "/mnt", "/work"]) image.mkdir(directory, 0o755);
  image.writeFile("/bin/program", readFileSync(program.programPath), 0o755);
  let output = "";
  const host = new NodeKernelHost({
    rootfsImage: await image.saveImage(),
    extraMounts: [{ mountPoint: "/mnt/work", hostPath }],
    onStdout: (_pid, bytes) => { output += new TextDecoder().decode(bytes); },
  });
  try {
    await host.init();
    for (const directory of ["/work", "/mnt/work"]) {
      output = "";
      const { exit } = await host.spawnFromVfs("/bin/program", ["program", directory], { uid: 0, gid: 0 });
      expect(await exit).toBe(0);
      expect(output, directory).toBe(
        "a b 1: File exists\na b 2: Invalid argument\na c 1: ok\n" +
        "missing b 1: No such file or directory\nc b 0: ok\na=-1 b=0 c=-1\n");
    }
  } finally {
    await host.destroy();
    rmSync(hostPath, { recursive: true, force: true });
  }
}, 60_000);
