import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HostFileOffset } from "../src/shared/types";

// Count the host's stat calls; everything else is the real `node:fs`.
const calls = vi.hoisted(() => ({ count: 0 }));
vi.mock("node:fs", async (importOriginal) => {
  const actual = await importOriginal<typeof import("node:fs")>();
  const lstatSync = ((...args: Parameters<typeof actual.lstatSync>) => {
    calls.count++;
    return actual.lstatSync(...args);
  }) as typeof actual.lstatSync;
  return { ...actual, lstatSync };
});

const {
  chmodSync, existsSync, linkSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readlinkSync, realpathSync,
  renameSync, rmSync, statSync, symlinkSync, utimesSync, writeFileSync,
} = await import("node:fs");
const { tmpdir } = await import("node:os");
const { join } = await import("node:path");
const { decodeName, encodeName, nativePath } = await import("../src/program/file-name");
const { AT_FLAGS, ERRNO, FILE_MODES, OPEN_FLAGS, PATHCONF_NAMES } = await import("../src/generated/abi");
const { directoryImports } = await import("../src/program/directory-imports");
const { HostDirectories, NodePlatformIO, windowsDriveMounts } = await import("../src/vfs/host-directories");
const { NodeTimeProvider } = await import("../src/vfs/time");
const { ST_NOSUID } = await import("../src/vfs/types");

const { O_APPEND, O_DIRECTORY, O_RDONLY, O_RDWR, O_WRONLY } = OPEN_FLAGS;
/** As the kernel creates a file. */
const CREATE = OPEN_FLAGS.O_CREAT | OPEN_FLAGS.O_EXCL;
const { AT_REMOVEDIR, AT_SYMLINK_NOFOLLOW } = AT_FLAGS;
const { S_IFMT, S_IFDIR, S_IFREG, S_IFLNK } = FILE_MODES;

let top: string;
let root: string;

beforeEach(() => {
  top = realpathSync(mkdtempSync(join(tmpdir(), "kandelo-host-directories-")));
  root = join(top, "root");
  mkdirSync(root);
});

afterEach(() => {
  rmSync(top, { recursive: true, force: true });
});

type Options = Omit<import("../src/vfs/host-directories").HostMount, "mountPoint" | "hostPath">;

/** One mount of `root`, and the handle of its root directory. */
function mounted(options: Options = {}) {
  const io = new HostDirectories([{ mountPoint: "/mnt", hostPath: root, ...options }], new NodeTimeProvider());
  const dir = io.foreignMountRoots()[0]!.handle;
  return { io, dir };
}

function text(io: InstanceType<typeof HostDirectories>, handle: number): string {
  const bytes = new Uint8Array(64);
  return new TextDecoder().decode(bytes.subarray(0, io.read(handle, bytes, 0, bytes.length)));
}

const encode = (value: string) => new TextEncoder().encode(value);

describe("names", () => {
  it("takes one plain name, and nothing else", () => {
    const { io, dir } = mounted();
    mkdirSync(join(root, "a"));
    for (const name of ["..", "", "a/b", "/a", "a/.."]) {
      expect(() => io.fstatat(dir, name, AT_SYMLINK_NOFOLLOW), name).toThrow("EINVAL");
      expect(() => io.openat(dir, name, O_RDONLY | O_DIRECTORY, 0), name).toThrow("EINVAL");
      expect(() => io.openat(dir, name, O_WRONLY | CREATE, 0o600), name).toThrow("EINVAL");
      expect(() => io.mkdirat(dir, name, 0o755), name).toThrow("EINVAL");
      expect(() => io.renameat(dir, "a", dir, name), name).toThrow("EINVAL");
    }
    writeFileSync(join(root, "..visible"), "visible");
    expect(io.fstatat(dir, "..visible", 0).size).toBe(7);
  });

  it("refuses handles of the wrong kind", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "file"), "");
    const file = io.openat(dir, "file", O_RDONLY, 0);
    expect(() => io.fstatat(file, "x", 0)).toThrow("ENOTDIR");
    expect(() => io.readdir(file)).toThrow("ENOTDIR");
    expect(() => io.read(dir, new Uint8Array(1), 0, 1)).toThrow("EBADF");
    io.close(file);
    expect(() => io.close(file)).toThrow("EBADF");
  });
});

describe("symbolic links", () => {
  // The kernel follows them. One where it named something else appeared after
  // its lookup.
  it("never follows one", () => {
    const { io, dir } = mounted();
    mkdirSync(join(root, "real"));
    writeFileSync(join(root, "target"), "target");
    symlinkSync("real", join(root, "directory-link"));
    symlinkSync("target", join(root, "file-link"));

    expect(() => io.openat(dir, "directory-link", O_RDONLY | O_DIRECTORY, 0)).toThrow("ELOOP");
    expect(() => io.openat(dir, "file-link", O_RDONLY, 0)).toThrow("ELOOP");
    expect(() => io.fstatat(dir, "file-link", 0)).toThrow("ELOOP");
    expect(io.fstatat(dir, "file-link", AT_SYMLINK_NOFOLLOW).mode & S_IFMT).toBe(S_IFLNK);
    expect(io.readlinkat(dir, "file-link")).toBe("target");
    io.unlinkat(dir, "file-link", 0);
    expect(readFileSync(join(root, "target"), "utf8")).toBe("target");
  });

  it("creates nothing through a dangling one", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "source"), "source");
    symlinkSync("made", join(root, "link"));

    expect(() => io.openat(dir, "link", O_WRONLY | CREATE, 0o600)).toThrow("EEXIST");
    expect(() => io.mkdirat(dir, "link", 0o755)).toThrow("EEXIST");
    expect(() => io.linkat(dir, "source", dir, "link")).toThrow("EEXIST");
    expect(existsSync(join(root, "made"))).toBe(false);
  });

  it("stores a target as it was given", () => {
    const { io, dir } = mounted();
    io.symlinkat("/../../anything", dir, "link");
    expect(readlinkSync(join(root, "link"))).toBe("/../../anything");
  });
});

describe("directories another program replaces", () => {
  it("finds nothing below one that became a link out of the mount", () => {
    const { io, dir } = mounted();
    mkdirSync(join(root, "a/b"), { recursive: true });
    writeFileSync(join(root, "a/b/file"), "inside");
    mkdirSync(join(top, "outside/b"), { recursive: true });
    writeFileSync(join(top, "outside/b/file"), "outside");
    const a = io.openat(dir, "a", O_RDONLY | O_DIRECTORY, 0);
    const b = io.openat(a, "b", O_RDONLY | O_DIRECTORY, 0);
    expect(io.fstatat(b, "file", 0).size).toBe(6);

    renameSync(join(root, "a"), join(root, "a-old"));
    symlinkSync(join(top, "outside"), join(root, "a"));

    for (const lookup of [
      () => io.fstatat(b, "file", 0),
      () => io.openat(b, "file", O_RDONLY, 0),
      () => io.openat(b, "new", O_WRONLY | CREATE, 0o600),
      () => io.openat(a, "b", O_RDONLY | O_DIRECTORY, 0),
      () => io.unlinkat(b, "file", 0),
      () => io.lstatComponents(a, ["b", "file"]),
      () => io.readdir(b),
      () => io.fstat(b),
    ]) expect(lookup).toThrow("ENOENT");
    expect(existsSync(join(top, "outside/b/new"))).toBe(false);
    expect(readFileSync(join(top, "outside/b/file"), "utf8")).toBe("outside");
  });

  it("finds a new directory of the same name by looking again", () => {
    const { io, dir } = mounted();
    mkdirSync(join(root, "a"));
    const old = io.openat(dir, "a", O_RDONLY | O_DIRECTORY, 0);
    // Keep the old one, so that its number is not given to the new one.
    renameSync(join(root, "a"), join(root, "a-old"));
    mkdirSync(join(root, "a"));
    writeFileSync(join(root, "a/file"), "new");

    expect(() => io.fstatat(old, "file", 0)).toThrow("ENOENT");
    const again = io.openat(dir, "a", O_RDONLY | O_DIRECTORY, 0);
    expect(io.fstatat(again, "file", 0).size).toBe(3);
  });
});

describe("lstatComponents", () => {
  const kinds = (walk: { stats: { mode: number }[] }) => walk.stats.map((stat) => stat.mode & S_IFMT);

  beforeEach(() => {
    mkdirSync(join(root, "a/b/real"), { recursive: true });
    writeFileSync(join(root, "a/b/real/file"), "x");
    symlinkSync("real", join(root, "a/b/link"));
  });

  it("looks up a run of names in one call, stopping where a lookup of each would", () => {
    const { io, dir } = mounted();
    // Every name, ending at a file; the anchor holds the file.
    const full = io.lstatComponents(dir, ["a", "b", "real", "file"]);
    expect(kinds(full)).toEqual([S_IFDIR, S_IFDIR, S_IFDIR, S_IFREG]);
    expect(full.stopped).toBeUndefined();
    expect(io.fstatat(full.anchor, "file", 0).size).toBe(1);
    io.close(full.anchor);

    const link = io.lstatComponents(dir, ["a", "b", "link", "file"]);
    expect(kinds(link)).toEqual([S_IFDIR, S_IFDIR, S_IFLNK]);
    expect(io.readlinkat(link.anchor, "link")).toBe("real");
    io.close(link.anchor);

    const missing = io.lstatComponents(dir, ["a", "gone", "file"]);
    expect(kinds(missing)).toEqual([S_IFDIR]);
    expect(String(missing.stopped)).toContain("ENOENT");
    expect(missing.anchor).toBe(-1);

    for (const name of ["..", ".", "", "a/b"]) {
      expect(() => io.lstatComponents(dir, ["a", name]), name).toThrow("EINVAL");
    }
  });

  it("costs one native lookup per name", () => {
    const { io, dir } = mounted();
    const count = (operation: () => unknown) => {
      calls.count = 0;
      operation();
      return calls.count;
    };
    let anchor = -1;
    expect(count(() => { anchor = io.lstatComponents(dir, ["a", "b", "real", "file"]).anchor; })).toBe(4);
    // One more says that the directory is still the one that was opened.
    expect(count(() => io.fstatat(anchor, "file", 0))).toBe(2);
    const a = io.openat(dir, "a", O_RDONLY | O_DIRECTORY, 0);
    expect(count(() => io.openat(a, "b", O_RDONLY | O_DIRECTORY, 0))).toBe(1);
  });
});

describe("files", () => {
  it("reads and writes at the position it is given", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "file"), "abcdef");
    const handle = io.openat(dir, "file", O_RDWR, 0);
    expect(io.write(handle, encode("Z"), 1n, 1)).toBe(1);
    expect(text(io, handle)).toBe("aZcdef");

    const byte = new Uint8Array(1);
    const beyond = (1n << 53n) + 1n;
    const last = (1n << 63n) - 1n;
    expect(io.read(handle, byte, beyond, 1)).toBe(0);
    expect(io.read(handle, new Uint8Array(0), last, 0)).toBe(0);
    const refused: [HostFileOffset, RegExp][] = [[last, /EOVERFLOW/], [last + 1n, /EOVERFLOW/], [-1n, /EINVAL/]];
    for (const [position, error] of refused) expect(() => io.read(handle, byte, position, 1)).toThrow(error);
    // Node cannot write at a position no double holds.
    expect(() => io.write(handle, byte, beyond - 1n, 1)).toThrow(/EOVERFLOW/);
    expect(text(io, handle)).toBe("aZcdef");
  });

  it("keeps an open file through rename and unlink", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "file"), "abcdef");
    const handle = io.openat(dir, "file", O_RDWR, 0);
    const { dev, ino } = io.fstat(handle);
    io.renameat(dir, "file", dir, "renamed");
    writeFileSync(join(root, "file"), "replacement");
    io.write(handle, encode("X"), 2, 1);
    expect(readFileSync(join(root, "renamed"), "utf8")).toBe("abXdef");
    io.unlinkat(dir, "renamed", 0);
    expect(io.fstat(handle)).toMatchObject({ size: 6, dev, ino });
    expect(io.fpathconf(handle, PATHCONF_NAMES.TIMESTAMP_RESOLUTION)).toBe(1_000_000);
    expect(readFileSync(join(root, "file"), "utf8")).toBe("replacement");
  });

  it("appends after what another program appended", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "log"), "a");
    const handle = io.openat(dir, "log", O_WRONLY | O_APPEND, 0);
    io.append(handle, encode("b"), 1);
    writeFileSync(join(root, "log"), "c", { flag: "a" });
    io.append(handle, encode("d"), 1);
    // A write at a position stays there on the same handle.
    io.write(handle, encode("A"), 0, 1);
    expect(readFileSync(join(root, "log"), "utf8")).toBe("Abcd");
  });

  it("names a file by what the native system reports, so hard links are one file", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "original"), "one");
    linkSync(join(root, "original"), join(root, "alias"));
    writeFileSync(join(root, "other"), "two");
    const { dev, ino } = io.fstatat(dir, "original", 0);
    expect(io.fstatat(dir, "other", 0)).not.toMatchObject({ dev, ino });
    expect(io.fstatat(dir, "alias", 0)).toMatchObject({ dev, ino, nlink: 2 });
  });
});

describe("directories", () => {
  it("lists entries with the numbers a lookup reports", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "file"), "");
    mkdirSync(join(root, "sub"));
    symlinkSync("file", join(root, "link"));
    const handle = io.openat(dir, ".", O_RDONLY | O_DIRECTORY, 0);
    const found = new Map<string, bigint>();
    for (let entry = io.readdir(handle); entry !== null; entry = io.readdir(handle)) found.set(entry.name, entry.ino);
    io.close(handle);
    expect([...found.keys()].sort()).toEqual(["file", "link", "sub"]);
    // A shell's glob skips an entry whose number is zero.
    for (const [name, ino] of found) {
      expect(ino, name).toBe(BigInt(io.fstatat(dir, name, AT_SYMLINK_NOFOLLOW).ino));
      expect(ino, name).not.toBe(0n);
    }
  });

  it("makes, flushes and removes one", () => {
    const { io, dir } = mounted();
    io.mkdirat(dir, "sub", 0o755);
    const handle = io.openat(dir, "sub", O_RDONLY | O_DIRECTORY, 0);
    expect(() => io.fsync(handle)).not.toThrow();
    io.close(handle);
    expect(() => io.unlinkat(dir, "sub", 0)).toThrow();
    io.unlinkat(dir, "sub", AT_REMOVEDIR);
    expect(existsSync(join(root, "sub"))).toBe(false);
  });
});

describe("mounts", () => {
  it("publishes each with a root handle and what guests see on it", () => {
    mkdirSync(join(top, "other"));
    const rootAttributes = { mode: 0o1777, uid: 1, gid: 2 };
    const io = new HostDirectories(
      [
        { mountPoint: "/mnt", hostPath: root, rootAttributes },
        { mountPoint: "/other", hostPath: join(top, "other"), nosuid: true },
      ],
      new NodeTimeProvider(),
    );
    const [first, second] = io.foreignMountRoots();
    expect(first).toMatchObject({ prefix: "/mnt", attributes: rootAttributes });
    expect(second).toMatchObject({ prefix: "/other", attributes: undefined });
    io.close(io.openat(second!.handle, "made", O_WRONLY | CREATE, 0o600));
    expect(existsSync(join(top, "other/made"))).toBe(true);
    const file = io.openat(second!.handle, "made", O_RDONLY, 0);
    expect(io.fstatfs(first!.handle).flags & ST_NOSUID).toBe(0);
    expect(io.fstatfs(second!.handle).flags & ST_NOSUID).toBe(ST_NOSUID);
    expect(io.fstatfs(file).flags & ST_NOSUID).toBe(ST_NOSUID);
  });

  it("reports the mount's owner, never the one on the host", () => {
    writeFileSync(join(root, "file"), "");
    const { io, dir } = mounted();
    expect(io.fstat(dir)).toMatchObject({ uid: 0, gid: 0 });
    expect(io.fstatat(dir, "file", 0)).toMatchObject({ uid: 0, gid: 0 });
    expect(io.fstat(io.openat(dir, "file", O_RDONLY, 0))).toMatchObject({ uid: 0, gid: 0 });
    const owned = mounted({ uid: 1000, gid: 1001 });
    expect(owned.io.fstatat(owned.dir, "file", 0)).toMatchObject({ uid: 1000, gid: 1001 });
  });

  it("serves the host's whole file system without set-ID", () => {
    const io = new NodePlatformIO();
    const [everything, ...others] = io.foreignMountRoots();
    expect(everything!.prefix).toBe("/");
    if (process.platform !== "win32") expect(others).toEqual([]);
    expect(io.fstatfs(everything!.handle).flags & ST_NOSUID).toBe(ST_NOSUID);
  });

  it("mounts each Windows drive under both cases of its letter", () => {
    const drives = windowsDriveMounts((path) => path === "C:/" || path === "E:/");
    expect(drives.map(({ mountPoint, hostPath }) => [mountPoint, hostPath])).toEqual([
      ["/C", "C:/"], ["/c", "C:/"], ["/E", "E:/"], ["/e", "E:/"],
    ]);
    expect(drives.every((mount) => mount.nosuid)).toBe(true);
  });
});

describe("times", () => {
  it("sets both, before the epoch too", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "file"), "");
    io.utimensatAt(dir, "file", 10, 0, 30, 0);
    expect(io.fstatat(dir, "file", 0)).toMatchObject({ atimeMs: 10_000, mtimeMs: 30_000 });
    io.utimensatAt(dir, "file", -1, 250_000_000, -2, 500_000_000);
    expect(io.fstatat(dir, "file", 0)).toMatchObject({ atimeMs: -750, mtimeMs: -1500 });
  });

  it("changes a symbolic link, not its target", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "target"), "");
    symlinkSync("target", join(root, "link"));
    utimesSync(join(root, "target"), 10, 20);
    io.utimensatAt(dir, "link", 30, 250_000_000, 40, 750_000_000);
    expect(lstatSync(join(root, "link")).mtimeMs).toBe(40_750);
    expect(statSync(join(root, "target")).mtimeMs).toBe(20_000);
  });
});

describe("names as bytes", () => {
  /** What the kernel asks and hears: `ask` puts names in its memory. */
  function kernel({ io, dir }: ReturnType<typeof mounted>) {
    let given: Uint8Array[] = [], got: Uint8Array | undefined;
    const imports = directoryImports<number>({
      read: (which) => given[which], write: (_to, bytes) => { got = bytes.slice(); return true; },
    }, io);
    return {
      make: (name: Uint8Array) => { given = [name]; return imports.host_mkdirat(BigInt(dir), 0, name.length, 0o755); },
      link(target: Uint8Array, name: Uint8Array) {
        given = [target, name];
        return imports.host_symlinkat(0, target.length, BigInt(dir), 1, name.length);
      },
      readLink(name: Uint8Array) {
        given = [name];
        expect(imports.host_readlinkat(BigInt(dir), 0, name.length, 0, 4096)).toBeGreaterThanOrEqual(0);
        return got!;
      },
      /** Every name of the directory. Each can be opened again. */
      names() {
        const listing = io.openat(dir, ".", O_RDONLY | O_DIRECTORY, 0), names: string[] = [];
        for (let entry; (entry = io.readdir(listing)) !== null;) {
          expect(BigInt(entry.ino)).toBe(BigInt(io.fstatat(dir, entry.name, AT_SYMLINK_NOFOLLOW).ino));
          names.push(Buffer.from(encodeName(entry.name)).toString("hex"));
        }
        io.close(listing);
        return names.sort();
      },
    };
  }
  const bytes = (...values: number[]) => Uint8Array.from(values);

  it.each([
    ["ASCII", encode("name")],
    ["more than ASCII", encode("n\u00e4me \u{1f600} \ufffd")],
    ["a byte order mark", encode("\ufeffname")],
    ["a lone byte", bytes(0x61, 0xff, 0x62)],
    ["another lone byte", bytes(0x61, 0xfe, 0x62)],
    ["a sequence that ends too early", bytes(0xe2, 0x82, 0x61, 0xf0, 0x9f)],
    ["a sequence that is too long", bytes(0xc0, 0xaf, 0xe0, 0x80, 0x80)],
    ["a surrogate in UTF-8", bytes(0xed, 0xb3, 0xbf)],
    ["Latin-1 between UTF-8", bytes(0xe4, ...encode("\u00e4"), 0xe4)],
  ])("come back as they were: %s", (_what, name) => {
    const text = decodeName(name);
    expect(encodeName(text)).toEqual(name);
    // Text stays text, and what is none does not look like it.
    const valid = Buffer.from(name.buffer).toString() === text;
    expect(typeof nativePath(text)).toBe(valid ? "string" : "object");
  });

  it("keeps a name's first character when it is a byte order mark", () => {
    const { make, names } = kernel(mounted());
    for (const name of ["\ufeffname", "name"]) expect(make(encode(name))).toBe(0);
    expect(names()).toEqual([encode("name"), encode("\ufeffname")].map((name) => Buffer.from(name).toString("hex")).sort());
  });

  // macOS and the BSDs take any bytes here too, whatever they do with names.
  it.skipIf(process.platform === "win32")("keeps any bytes that a symbolic link has", () => {
    const { link, readLink } = kernel(mounted());
    const target = bytes(0x2f, 0x61, 0xff, 0x2f, 0xfe);
    expect(link(target, encode("link"))).toBe(0);
    expect(new Uint8Array(readlinkSync(join(root, "link"), "buffer"))).toEqual(target);
    expect(readLink(encode("link"))).toEqual(target);
  });

  it("uses names that are not UTF-8, or hears that the file system takes none", ({ skip }) => {
    const { make, names } = kernel(mounted());
    const [one, two] = [bytes(0x61, 0xff), bytes(0x61, 0xfe)];
    const first = make(one);
    if (first !== 0) {
      expect(first).toBe(-ERRNO.EILSEQ);
      skip("this file system takes only UTF-8 names, as APFS does");
    }
    expect(make(two)).toBe(0);
    expect(names()).toEqual(["61fe", "61ff"]);
  });
});

describe.skipIf(process.platform === "win32")("modes", () => {
  const native = (name: string) => statSync(join(root, name), { bigint: true });
  const permissions = (name: string) => Number(native(name).mode) & 0o7777;

  // A guest's chmod or chown lives in the kernel, but its time must come from
  // the clock that stamps the file's other times, as on macOS, Linux and the
  // BSDs. The kernel's own clock can land before the mtime of a file created
  // just before, and gnulib's test-stat-time failed on that.
  it("stamps a status change natively and changes nothing else", () => {
    const { io, dir } = mounted();
    io.close(io.openat(dir, "file", O_WRONLY | CREATE, 0o644));
    io.close(io.openat(dir, "later", O_WRONLY | CREATE, 0o644));
    const mode = permissions("file");

    expect(io.fchmodat(dir, "file", 0o400)).toBe(true);
    const first = native("file").ctimeNs;
    expect(first).toBeGreaterThanOrEqual(native("later").mtimeNs);
    const handle = io.openat(dir, "file", O_WRONLY, 0);
    expect(io.fchmod(handle, 0o600)).toBe(true);
    expect(native("file").ctimeNs).toBeGreaterThan(first);
    expect(permissions("file")).toBe(mode);
  });

  it("sets the times of an open file that was renamed", () => {
    const { io, dir } = mounted();
    const handle = io.openat(dir, "before", O_WRONLY | CREATE, 0o644);
    io.renameat(dir, "before", dir, "after");
    writeFileSync(join(root, "before"), "another file");
    io.futimens(handle, -5, 0, 1000, 500_000_000);
    expect(native("after").atimeMs).toBe(-5000n);
    expect(native("after").mtimeMs).toBe(1_000_500n);
    expect(native("before").mtimeMs).not.toBe(1_000_500n);
    io.futimens(dir, 7, 0, 8, 0);
    expect(native(".").mtimeMs).toBe(8000n);
  });

  it("says when it could not, so that the kernel stamps the change", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "setuid"), "");
    chmodSync(join(root, "setuid"), 0o4700);
    // Changing it natively could clear the bit.
    expect(io.fchmodat(dir, "setuid", 0o755)).toBe(false);
    expect(permissions("setuid")).toBe(0o4700);
  });

  it("can still use a directory that the guest closed to everybody", () => {
    const { io, dir } = mounted();
    for (const [name, mode] of [["closed", 0o000], ["readable", 0o444], ["sticky", 0o1777]] as const) {
      io.mkdirat(dir, name, mode);
      // The kernel keeps the guest's mode. Natively its owner has access.
      expect(permissions(name) & 0o7700, name).toBe(0o700);
      writeFileSync(join(root, name, "file"), "x");
    }
  });

  it("leaves native modes alone by default", () => {
    const { io, dir } = mounted();
    writeFileSync(join(root, "existing"), "x", { mode: 0o600 });
    io.close(io.openat(dir, "tool", O_WRONLY | CREATE, 0o755));
    io.fchmodat(dir, "existing", 0o755);
    expect(permissions("tool")).toBe(0o600);
    expect(permissions("existing")).toBe(0o600);
  });

  it("keeps the guest's permissions natively where the mount asks for it", () => {
    const { io, dir } = mounted({ nativePermissions: true });
    writeFileSync(join(root, "existing"), "x", { mode: 0o600 });
    io.close(io.openat(dir, "tool", O_WRONLY | CREATE, 0o755));
    io.close(io.openat(dir, "readonly", O_WRONLY | CREATE, 0o444));
    io.close(io.openat(dir, "setuid", O_WRONLY | CREATE, 0o4755));
    io.mkdirat(dir, "lib", 0o755);
    io.mkdirat(dir, "closed", 0o000);
    io.fchmodat(dir, "existing", 0o755);
    const handle = io.openat(dir, "tool", O_WRONLY, 0);
    io.fchmod(handle, 0o775);

    expect(permissions("tool")).toBe(0o775);
    expect(permissions("existing")).toBe(0o755);
    expect(permissions("lib")).toBe(0o755);
    // The host can still open what the guest made, and set-ID bits stay in it.
    expect(permissions("readonly")).toBe(0o644);
    expect(permissions("setuid")).toBe(0o755);
    expect(permissions("closed")).toBe(0o700);
  });
});
