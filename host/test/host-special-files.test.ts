import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// scripts/test-wasmtime-smoke.sh runs the same program.
let probe: ReturnType<typeof compileSdkFixture>;
let image: Uint8Array;

beforeAll(async () => {
  probe = compileSdkFixture(new URL("./fixtures/host-special-files.c", import.meta.url));
  const fs = KandeloImageFs.create();
  for (const directory of ["/bin", "/mnt", "/tmp"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/bin/probe", readFileSync(probe.programPath), 0o755);
  image = await fs.saveImage();
}, 120_000);

afterAll(() => probe?.cleanup());

// The program's own Worker opens host files, and so does the kernel's.
it.each([true, false])("a named pipe or socket of the host is refused (calls in the program's Worker: %s)", async (directSyscalls) => {
  const hostPath = mkdtempSync(join(tmpdir(), "special-"));
  execFileSync("mkfifo", [join(hostPath, "pipe")]);
  const server = createServer();
  await new Promise<void>((resolve) => server.listen(join(hostPath, "socket"), resolve));
  let output = "";
  const collect = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
  const host = new NodeComputer({
    extraMounts: [{ mountPoint: "/mnt/host", hostPath }], onStdout: collect, onStderr: collect,
  }, { directSyscalls });
  try {
    await host.start({ from: image });
    const { exit } = await host.spawn("/bin/probe", ["probe", "/mnt/host"], { uid: 0, gid: 0 });
    expect(await exit, output).toBe(0);
    expect(output).toBe("refused\n");
  } finally {
    await host.destroy();
    server.close();
    rmSync(hostPath, { recursive: true, force: true });
  }
}, 60_000);
