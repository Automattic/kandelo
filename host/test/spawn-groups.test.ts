/** The groups of a program that the owner of a computer starts. */
import { readFileSync } from "node:fs";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { output, REFUSED, STARTS } from "./support/spawn-groups";

let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL("./fixtures/spawn-groups.c", import.meta.url));
}, 120_000);
afterAll(() => fixture?.cleanup());

it("has the groups it is given and no others, and hands them down", async () => {
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/spawn-groups", readFileSync(fixture.programPath), 0o755);
  let out = "";
  const host = new NodeComputer({ onStdout: (_pid, data) => { out += new TextDecoder().decode(data); } });
  try {
    await host.start({ from: await image.saveImage() });
    for (const { options, has } of STARTS) {
      out = "";
      const { exit } = await host.spawn("/bin/spawn-groups", ["spawn-groups"], options);
      expect(await exit).toBe(0);
      expect(out).toBe(output(has));
    }
    for (const options of REFUSED) {
      await expect(host.spawn("/bin/spawn-groups", ["spawn-groups"], options), JSON.stringify(options))
        .rejects.toMatchObject({ errno: 22 });
    }
  } finally {
    await host.destroy();
  }
}, 60_000);
