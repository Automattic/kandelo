import { afterEach, describe, expect, it, vi } from "vitest";
import { join } from "node:path";
import { tmpdir } from "node:os";

import type { GuestTreeReader } from "../src/vfs/guest-tree-projection";
import type { VfsDirEntrySnapshot } from "../src/vfs/vfs";

/** How much one native write takes; everything else is the real `node:fs`. */
const native = vi.hoisted(() => ({ writes: Infinity }));
vi.mock("node:fs", async (importOriginal) => {
  const actual = await importOriginal<typeof import("node:fs")>();
  const writeSync = (fd: number, bytes: Uint8Array, offset = 0) =>
    actual.writeSync(fd, bytes, offset, Math.min(native.writes, bytes.byteLength - offset));
  return { ...actual, writeSync };
});
const {
  chmodSync, existsSync, lstatSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, rmSync, statSync, writeFileSync,
} = await import("node:fs");
const { projectGuestTree } = await import("../src/vfs/guest-tree-projection");

type Node =
  | { kind: "dir"; mode: number; uid?: number; gid?: number; children: Record<string, Node> }
  | { kind: "file"; mode: number; uid?: number; gid?: number; bytes: Uint8Array }
  | { kind: "link"; target: string; uid?: number; gid?: number }
  | { kind: "fifo"; mode: number };

const dir = (mode: number, children: Record<string, Node>, owner: { uid?: number; gid?: number } = {}): Node =>
  ({ kind: "dir", mode, children, ...owner });
const file = (mode: number, text: string | Uint8Array, owner: { uid?: number; gid?: number } = {}): Node =>
  ({ kind: "file", mode, bytes: typeof text === "string" ? new TextEncoder().encode(text) : text, ...owner });
const link = (target: string): Node => ({ kind: "link", target });

/** An in-memory guest filesystem; entries are owned by 1000:1000 unless stated. */
class FakeGuest implements GuestTreeReader {
  readonly reads: number[] = [];
  constructor(private readonly root: Node) {}

  private find(path: string): Node | undefined {
    let node: Node | undefined = this.root;
    for (const part of path.split("/").filter((p) => p !== "")) {
      node = node?.kind === "dir" ? node.children[part] : undefined;
    }
    return node;
  }

  async readDirFromVfs(path: string): Promise<VfsDirEntrySnapshot[] | null> {
    const node = this.find(path);
    if (node?.kind !== "dir") return null;
    return Object.entries(node.children).map(([name, child]) => {
      const owner = {
        uid: "uid" in child ? child.uid ?? 1000 : 1000, gid: "gid" in child ? child.gid ?? 1000 : 1000, changed: false,
      };
      switch (child.kind) {
        case "dir": return { name, mode: 0o040000 | child.mode, size: 0, ...owner };
        case "file": return { name, mode: 0o100000 | child.mode, size: child.bytes.byteLength, ...owner };
        case "link": return { name, mode: 0o120777, size: child.target.length, target: child.target, ...owner };
        case "fifo": return { name, mode: 0o010000 | child.mode, size: 0, ...owner };
      }
    });
  }

  async readFileRangeFromVfs(path: string, offset: number, length: number): Promise<Uint8Array | null> {
    const node = this.find(path);
    if (node?.kind !== "file") return null;
    this.reads.push(length);
    return node.bytes.slice(offset, offset + length);
  }
}

const OWNER = { uid: 1000, gid: 1000 };
const directories: string[] = [];
afterEach(() => {
  for (const directory of directories.splice(0)) {
    makeWritable(directory);
    rmSync(directory, { recursive: true, force: true });
  }
});
function makeWritable(path: string): void {
  if (!lstatSync(path).isDirectory()) return;
  chmodSync(path, 0o700);
  for (const name of readdirSync(path)) makeWritable(join(path, name));
}
function parent(): string {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-projection-"));
  directories.push(directory);
  return directory;
}

describe("projectGuestTree", () => {
  it("copies directories, files and symbolic links with their permission bits", async () => {
    const big = new Uint8Array(2.5 * 1024 * 1024);
    for (let i = 0; i < big.length; i++) big[i] = i % 251;
    const guest = new FakeGuest(dir(0o755, {
      usr: dir(0o755, {
        local: dir(0o775, {
          bin: dir(0o755, { brew: link("../Homebrew/bin/brew") }),
          Homebrew: dir(0o755, { bin: dir(0o755, { brew: file(0o755, "#!/bin/bash\n") }) }),
          locked: dir(0o500, { readme: file(0o444, "read only") }),
          shared: dir(0o1777, {}),
          big: file(0o640, big),
          absolute: link("/etc/hosts"),
        }),
      }),
    }));
    const target = join(parent(), "usr-local");
    const counts = await projectGuestTree(guest, "/usr/local", target, OWNER);

    expect(counts).toEqual({ directories: 5, files: 3, symlinks: 2, bytes: big.byteLength + 21 });
    expect(statSync(target).mode & 0o7777).toBe(0o775);
    expect(readlinkSync(join(target, "bin/brew"))).toBe("../Homebrew/bin/brew");
    expect(readFileSync(join(target, "bin/brew"), "utf8")).toBe("#!/bin/bash\n");
    expect(readlinkSync(join(target, "absolute"))).toBe("/etc/hosts");
    expect(statSync(join(target, "Homebrew/bin/brew")).mode & 0o7777).toBe(0o755);
    expect(statSync(join(target, "locked")).mode & 0o7777).toBe(0o500);
    expect(statSync(join(target, "locked/readme")).mode & 0o7777).toBe(0o444);
    expect(statSync(join(target, "shared")).mode & 0o7777).toBe(0o1777);
    expect(new Uint8Array(readFileSync(join(target, "big")))).toEqual(big);
    expect(Math.max(...guest.reads)).toBe(1024 * 1024);
    // Nothing is left beside the destination.
    expect(readdirSync(join(target, ".."))).toEqual(["usr-local"]);
  });

  it("copies a whole file when the system takes less than it is given", async () => {
    const text = "0123456789".repeat(1000);
    const guest = new FakeGuest(dir(0o755, { tree: dir(0o755, { file: file(0o644, text) }) }));
    const target = join(parent(), "tree");
    native.writes = 777;
    try {
      await projectGuestTree(guest, "/tree", target, OWNER);
    } finally {
      native.writes = Infinity;
    }
    expect(readFileSync(join(target, "file"), "utf8")).toBe(text);
  });

  it("refuses entries the mount would present differently, leaving nothing behind", async () => {
    const cases: Array<[Record<string, Node>, RegExp]> = [
      [{ etc: dir(0o755, {}, { uid: 0, gid: 0 }) }, /owned by 0:0, but the mount presents every entry as owned by 1000:1000/],
      [{ sudo: file(0o4755, "x") }, /set-user-ID or set-group-ID/],
      [{ dir: dir(0o2775, {}) }, /set-user-ID or set-group-ID/],
      [{ pipe: { kind: "fifo", mode: 0o644 } }, /only directories, files and symbolic links/],
    ];
    for (const [children, message] of cases) {
      const guest = new FakeGuest(dir(0o755, { tree: dir(0o755, { ok: file(0o644, "fine"), locked: dir(0o500, {}), ...children }) }));
      const where = parent();
      await expect(projectGuestTree(guest, "/tree", join(where, "tree"), OWNER)).rejects.toThrow(message);
      expect(readdirSync(where)).toEqual([]);
    }
  });

  it("refuses a tree that is not a directory, or the root", async () => {
    const guest = new FakeGuest(dir(0o755, { file: file(0o644, "x") }));
    await expect(projectGuestTree(guest, "/file", join(parent(), "x"), OWNER)).rejects.toThrow(/not a directory/);
    await expect(projectGuestTree(guest, "/missing", join(parent(), "x"), OWNER)).rejects.toThrow(/not a directory/);
    await expect(projectGuestTree(guest, "/", join(parent(), "x"), OWNER)).rejects.toThrow(/other than \//);
  });

  it("names a case collision rather than merging two entries", async () => {
    const guest = new FakeGuest(dir(0o755, { tree: dir(0o755, { Name: file(0o644, "a"), name: file(0o644, "b") }) }));
    const where = parent();
    writeFileSync(join(where, "Probe"), "");
    const caseInsensitive = existsSync(join(where, "probe"));
    rmSync(join(where, "Probe"));
    const target = join(where, "tree");
    if (caseInsensitive) {
      await expect(projectGuestTree(guest, "/tree", target, OWNER)).rejects.toThrow(/case-sensitive/);
      expect(readdirSync(where)).toEqual([]);
    } else {
      await projectGuestTree(guest, "/tree", target, OWNER);
      expect(readFileSync(join(target, "Name"), "utf8")).toBe("a");
      expect(readFileSync(join(target, "name"), "utf8")).toBe("b");
    }
  });

  it("refuses a file that changes size while it is copied", async () => {
    const guest = new FakeGuest(dir(0o755, { tree: dir(0o755, { f: file(0o644, "abc") }) }));
    const shrinking: GuestTreeReader = {
      readDirFromVfs: async (path) => (await guest.readDirFromVfs(path))!.map((e) => e.name === "f" ? { ...e, size: 10 } : e),
      readFileRangeFromVfs: (path, offset, length) => guest.readFileRangeFromVfs(path, offset, length),
    };
    const where = parent();
    await expect(projectGuestTree(shrinking, "/tree", join(where, "tree"), OWNER)).rejects.toThrow(/changed while it was projected/);
    expect(readdirSync(where)).toEqual([]);
  });
});
