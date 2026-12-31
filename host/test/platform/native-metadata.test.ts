import { afterEach, describe, it, expect } from "vitest";
import {
  chmodSync,
  lstatSync,
  mkdtempSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  nativeStat,
  stampNativeStatusChange,
  synthesizePosixMode,
} from "../../src/platform/native-metadata";

const S_IFDIR = 0o040000;
const S_IFREG = 0o100000;
const S_IFLNK = 0o120000;
const roots: string[] = [];

afterEach(() => {
  while (roots.length > 0) {
    rmSync(roots.pop()!, { recursive: true, force: true });
  }
});

function tempRoot(): string {
  const root = mkdtempSync(join(tmpdir(), "kandelo-native-metadata-"));
  roots.push(root);
  return root;
}

const posixHost = process.platform !== "win32";

// A guest chmod or chown changes a file's ctime. macOS, Linux and the BSDs
// stamp every timestamp from one clock, so a ctime is never earlier than the
// mtime of a file created before the change; gnulib's test-stat-time checks
// exactly that. So the change time comes from the host file system's own clock.
describe.runIf(posixHost)("stampNativeStatusChange", () => {
  it("has the host file system stamp the change, and changes nothing else", () => {
    const root = tempRoot();
    const earlier = join(root, "earlier");
    const path = join(root, "file");
    writeFileSync(path, "");
    chmodSync(path, 0o640);
    writeFileSync(earlier, "");
    const before = statSync(path, { bigint: true });

    expect(stampNativeStatusChange(before, (mode) => chmodSync(path, mode))).toBe(true);

    const after = statSync(path, { bigint: true });
    expect(Number(after.mode) & 0o7777).toBe(0o640);
    expect(after.mtimeNs).toBe(before.mtimeNs);
    expect(after.ctimeNs).toBeGreaterThanOrEqual(statSync(earlier, { bigint: true }).mtimeNs);
  });

  it("leaves a symlink and a set-ID file to the caller", () => {
    const root = tempRoot();
    const target = join(root, "target");
    const link = join(root, "link");
    writeFileSync(target, "");
    symlinkSync(target, link);
    let chmods = 0;
    const counting = () => { chmods += 1; };

    expect(stampNativeStatusChange(lstatSync(link, { bigint: true }), counting)).toBe(false);
    chmodSync(target, 0o2644);
    const setId = statSync(target, { bigint: true });
    if ((Number(setId.mode) & 0o2000) !== 0) {
      expect(stampNativeStatusChange(setId, counting)).toBe(false);
    }
    expect(chmods).toBe(0);
  });

  it("leaves a chmod the host refuses to the caller", () => {
    const root = tempRoot();
    const path = join(root, "file");
    writeFileSync(path, "");
    const s = statSync(path, { bigint: true });
    const refusing = () => { throw Object.assign(new Error("EPERM"), { code: "EPERM" }); };

    expect(stampNativeStatusChange(s, refusing)).toBe(false);
  });
});

// Windows has no POSIX permission model: Node's `fs.statSync` reports every
// entry as 0o666 (writable) or 0o444 (read-only), with no execute/search bit
// on directories, and `chmod` can't express POSIX bits. `synthesizePosixMode`
// represents host-backed entries as world-accessible so a privilege-dropped
// guest process can both traverse and write the mounted sandbox (WordPress
// writes its SQLite database, uploads, and cache into it), honoring only the
// read-only attribute Windows does expose. These inputs are exactly what Node
// reports on Windows.
describe("nativeStat", () => {
  it("takes the negative number that macOS gives the file system of /dev", () => {
    const root = tempRoot();
    const native = Object.assign(statSync(root, { bigint: true }), { dev: -969619425n });
    expect(nativeStat(native).dev).toBe(2n ** 64n - 969619425n);
  });
});

describe("synthesizePosixMode", () => {
  it("gives writable directories full rwx for owner, group, and other", () => {
    expect(synthesizePosixMode(S_IFDIR | 0o666)).toBe(S_IFDIR | 0o777);
  });

  it("keeps read-only directories traversable but not writable", () => {
    expect(synthesizePosixMode(S_IFDIR | 0o444)).toBe(S_IFDIR | 0o555);
  });

  it("maps writable regular files to world read/write (0o666)", () => {
    expect(synthesizePosixMode(S_IFREG | 0o666)).toBe(S_IFREG | 0o666);
  });

  it("maps read-only regular files to 0o444", () => {
    expect(synthesizePosixMode(S_IFREG | 0o444)).toBe(S_IFREG | 0o444);
  });

  it("reports symlinks as 0o777 regardless of the read-only attribute", () => {
    expect(synthesizePosixMode(S_IFLNK | 0o666)).toBe(S_IFLNK | 0o777);
    expect(synthesizePosixMode(S_IFLNK | 0o444)).toBe(S_IFLNK | 0o777);
  });

  it("preserves the file-type bits", () => {
    expect(synthesizePosixMode(S_IFDIR | 0o666) & 0o170000).toBe(S_IFDIR);
    expect(synthesizePosixMode(S_IFREG | 0o666) & 0o170000).toBe(S_IFREG);
  });

  it("gives writable directories other search+write, so lookup and writes succeed", () => {
    // Windows reports writable dirs as 0o666; the uid-dropped worker needs
    // both the search (0o1) and write (0o2) bit as "other".
    expect(synthesizePosixMode(S_IFDIR | 0o666) & 0o003).toBe(0o003);
  });
});
