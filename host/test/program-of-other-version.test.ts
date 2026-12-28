/**
 * A program built for another program ABI does not start. `ENOEXEC` alone does
 * not tell a person why, so the kernel says it: on the terminal of the process
 * that tried, in the kernel log, and in the error of a page's own start.
 */
import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { ABI_VERSION, ERRNO } from "../src/generated/abi";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { programOfAbi } from "./support/program-of-abi";

const OTHER = ABI_VERSION - 1;
const MESSAGE = `/bin/old was built for another version of Kandelo (program ABI ${OTHER}, this one has `
  + `${ABI_VERSION}). Build it again, or install a current copy.`;

let starter: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  starter = compileSdkFixture(new URL("./fixtures/start-other-version.c", import.meta.url));
}, 120_000);
afterAll(() => starter?.cleanup());

async function machine(onOutput: (text: string) => void): Promise<NodeKernelHost> {
  const fs = KandeloImageFs.create();
  fs.mkdir("/bin", 0o755);
  fs.writeFile("/bin/start", readFileSync(starter.programPath), 0o755);
  fs.writeFile("/bin/old", programOfAbi(OTHER), 0o755);
  const output = (_pid: number, data: Uint8Array) => onOutput(new TextDecoder().decode(data));
  const host = new NodeKernelHost({
    rootfsImage: await fs.saveImage(), onPtyOutput: output, onStdout: output, onStderr: output,
  });
  await host.init();
  return host;
}

describe("a program built for another version", () => {
  it.each([
    ["on the terminal", true, `Kandelo: ${MESSAGE}\r\nspawn 1\r\nKandelo: ${MESSAGE}\r\nexec 1\r\n`],
    // What a script reads must stay what the program wrote.
    ["and not in the output of a process without one", false, "spawn 1\nexec 1\n"],
  ])("is named %s", async (_where, pty, expected) => {
    let out = "";
    const host = await machine((text) => { out += text; });
    try {
      const { exit } = await host.spawnFromVfs("/bin/start", ["start", "/bin/old"], { pty });
      expect(await exit, out).toBe(0);
      expect(out).toBe(expected);
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("is named in the error of a start from outside", async () => {
    const host = await machine(() => {});
    try {
      await expect(host.spawnFromVfs("/bin/old", ["old"], { pty: true }))
        // Not ENOEXEC, which any other program that cannot run gives.
        .rejects.toMatchObject({ message: expect.stringContaining(MESSAGE), errno: ERRNO.EPROTO });
    } finally {
      await host.destroy();
    }
  }, 60_000);
});
