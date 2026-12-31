import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeKernelHost } from "../src/node-kernel-host";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const source = new URL("./fixtures/read-only-mount.c", import.meta.url);
let probe: ReturnType<typeof compileSdkFixture>;
let image: Uint8Array;

beforeAll(async () => {
  probe = compileSdkFixture(source);
  const fs = KandeloImageFs.create();
  for (const directory of ["/bin", "/mnt", "/tmp"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/bin/probe", readFileSync(probe.programPath), 0o755);
  image = await fs.saveImage();
}, 120_000);

afterAll(() => probe?.cleanup());

const REFUSED = [
  "open to write", "open to empty", "open to create", "truncate", "mkdir", "rmdir", "unlink", "rename", "link",
  "symlink", "mkfifo", "chmod", "chown", "utimensat", "access to write", "fchmod", "fchown", "futimens",
];

// The program's own Worker opens host files and changes host directories, and
// so does the kernel's.
it.each([true, false])("a read-only mount cannot be changed (calls in the program's Worker: %s)", async (directSyscalls) => {
  const hostPath = mkdtempSync(join(tmpdir(), "kandelo-read-only-"));
  writeFileSync(join(hostPath, "file"), "keep");
  mkdirSync(join(hostPath, "directory"));
  const before = statSync(join(hostPath, "file"));
  let output = "";
  const collect = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
  const host = new NodeKernelHost({
    rootfsImage: image,
    directSyscalls,
    extraMounts: [{ mountPoint: "/mnt/fixed", hostPath, readonly: true }],
    onStdout: collect,
    onStderr: collect,
  });
  try {
    await host.init();
    const { exit } = await host.spawnFromVfs("/bin/probe", ["probe", "/mnt/fixed"], { uid: 0, gid: 0 });
    expect(await exit, output).toBe(0);
    const said = new Map(output.trimEnd().split("\n").map((line) => line.split(": ") as [string, string]));
    for (const call of REFUSED) expect(said.get(call), call).toBe("Read-only file system");
    expect(said.get("mkdir of a directory")).toBe("File exists");
    expect(said.get("shared mapping to write")).toBe("Permission denied");
    for (const call of ["open to read", "access to read", "read", "fstatvfs"]) expect(said.get(call), call).toBe("done");
    expect(output).toContain("contents keep, read-only 1\n");
    expect(readdirSync(hostPath).sort()).toEqual(["directory", "file"]);
    expect(readFileSync(join(hostPath, "file"), "utf8")).toBe("keep");
    const after = statSync(join(hostPath, "file"));
    expect([after.mode, after.mtimeMs]).toEqual([before.mode, before.mtimeMs]);
  } finally {
    await host.destroy();
    rmSync(hostPath, { recursive: true, force: true });
  }
}, 120_000);
