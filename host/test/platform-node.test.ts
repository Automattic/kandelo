import { linkSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { OPEN_FLAGS } from "../src/generated/abi";
import { NodePlatformIO, windowsDriveMounts } from "../src/vfs/host-fs";
import { ST_NOSUID } from "../src/vfs/types";

describe("windowsDriveMounts", () => {
  it("mounts each drive that exists under both cases of its letter", () => {
    const mounts = windowsDriveMounts((root) => root === "C:/" || root === "E:/");
    expect(mounts.map((mount) => mount.mountPoint)).toEqual(["/C", "/c", "/E", "/e"]);
    expect(mounts.every((mount) => mount.nosuid)).toBe(true);
    expect(mounts[0]!.backend).toBe(mounts[1]!.backend);
    expect(mounts[2]!.backend).not.toBe(mounts[0]!.backend);
  });
});

describe("NodePlatformIO", () => {
  it("serves the host's root as one nosuid mount", () => {
    const io = new NodePlatformIO();
    const [root, ...others] = io.foreignMountRoots();
    expect(root!.prefix).toBe("/");
    if (process.platform !== "win32") expect(others).toEqual([]);
    expect(io.fstatfs(root!.handle).flags & ST_NOSUID).toBe(ST_NOSUID);
  });

  it("keeps hard links one file, also after the opened name is gone", () => {
    const dir = mkdtempSync(join(tmpdir(), "kandelo-file-identity-"));
    try {
      const [original, alias, other] = ["original", "alias", "other"].map((name) => join(dir, name)) as
        [string, string, string];
      writeFileSync(original, "one");
      linkSync(original, alias);
      writeFileSync(other, "two");

      const io = new NodePlatformIO();
      const identity = (path: string) => {
        const { dev, ino } = io.stat(path);
        return io.fileIdentity(path, BigInt(dev), BigInt(ino));
      };
      expect(identity(alias)).toBe(identity(original));
      expect(identity(other)).not.toBe(identity(original));

      const handle = io.open(original, OPEN_FLAGS.O_RDWR, 0);
      const { dev, ino } = io.fstat(handle);
      const opened = () => io.fileHandleIdentity(handle, BigInt(dev), BigInt(ino));
      const before = opened();
      expect(before).toBe(identity(original));
      io.unlink(original);
      expect(opened()).toBe(before);
      io.close(handle);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
