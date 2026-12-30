/**
 * A program built for another version of Kandelo, or that asks for what this one
 * cannot give, does not start. `ENOEXEC` alone does not tell a person why, so the
 * kernel says it: on the terminal of the process that tried, in the kernel log,
 * and in the error of a page's own start.
 */
import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { ABI_VERSION, ERRNO } from "../src/generated/abi";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { programOfAbi } from "./support/program-of-abi";

const OTHER = ABI_VERSION - 1;
const OWN_CONTRACT = Buffer.from(
  readFileSync(new URL("../../libc/glue/kandelo-abi-contract.txt", import.meta.url), "utf8").trim(), "hex");
const AGAIN = "Build it again, or install a current copy.";
const CASES: Record<string, { program: Uint8Array; message: string }> = {
  "another ABI": {
    program: programOfAbi(OTHER),
    message: `/bin/old was built for another version of Kandelo (program ABI ${OTHER}, this one has `
      + `${ABI_VERSION}). ${AGAIN}`,
  },
  "another ABI contract": {
    program: programOfAbi(ABI_VERSION, { contract: 2 }),
    message: "/bin/old was built for another version of Kandelo (its program ABI has the same number but not "
      + `the same contents). ${AGAIN}`,
  },
  "no ABI contract": {
    program: programOfAbi(ABI_VERSION),
    message: "/bin/old has no digest of the program ABI it was built for (section kandelo.abi.contract). "
      + "Was it stripped? Build it again with Kandelo's SDK, and keep that section.",
  },
  "an import that nobody provides": {
    program: programOfAbi(ABI_VERSION, { imports: ["re_search", "bad\x1b[2J"], contract: OWN_CONTRACT }),
    message: `/bin/old needs env.re_search, env.bad?[2J, which this version of Kandelo does not provide. ${AGAIN}`,
  },
  "a memory that the kernel cannot reach": {
    program: programOfAbi(ABI_VERSION, { imports: ["proc_exit"], module: "wasi_snapshot_preview1", memory: true, contract: OWN_CONTRACT }),
    message: "/bin/old is a WASI program whose memory the kernel cannot reach. "
      + "Build it again with --import-memory and --shared-memory.",
  },
};

let starter: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  starter = compileSdkFixture(new URL("./fixtures/start-other-version.c", import.meta.url));
}, 120_000);
afterAll(() => starter?.cleanup());

async function computer(program: Uint8Array, onOutput: (text: string) => void): Promise<NodeComputer> {
  const fs = KandeloImageFs.create();
  fs.mkdir("/bin", 0o755);
  fs.writeFile("/bin/start", readFileSync(starter.programPath), 0o755);
  fs.writeFile("/bin/old", program, 0o755);
  const output = (_pid: number, data: Uint8Array) => onOutput(new TextDecoder().decode(data));
  const host = new NodeComputer({ onStdout: output, onStderr: output,
  }, { onPtyOutput: output });
  await host.start({ from: await fs.saveImage() });
  return host;
}

describe.each(Object.entries(CASES))("a program with %s", (_name, { program, message }) => {
  it.each([
    ["on the terminal", true, `Kandelo: ${message}\r\nspawn 1\r\nKandelo: ${message}\r\nexec 1\r\n`],
    // What a script reads must stay what the program wrote.
    ["and not in the output of a process without one", false, "spawn 1\nexec 1\n"],
  ])("is named %s", async (_where, pty, expected) => {
    let out = "";
    const host = await computer(program, (text) => { out += text; });
    try {
      const { exit } = await host.spawn("/bin/start", ["start", "/bin/old"], { pty });
      expect(await exit, out).toBe(0);
      expect(out).toBe(expected);
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("is named in the error of a start from outside", async () => {
    const host = await computer(program, () => {});
    try {
      await expect(host.spawn("/bin/old", ["old"], { pty: true }))
        // Not ENOEXEC, which any other program that cannot run gives.
        .rejects.toMatchObject({ message: expect.stringContaining(message), errno: ERRNO.EPROTO });
      // Bytes are judged by the same rules as a file.
      await expect(host.spawn(program.slice().buffer, ["old"]).then(({ exit }) => exit))
        .rejects.toMatchObject({ message: expect.stringContaining(message.replace("/bin/old", "old")), errno: ERRNO.EPROTO });
    } finally {
      await host.destroy();
    }
  }, 60_000);
});
