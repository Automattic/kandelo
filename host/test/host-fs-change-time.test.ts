import { afterEach, describe, expect, it } from "vitest";
import { mkdtempSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HostFileSystem } from "../src/vfs/host-fs";

const O_WRONLY = 0o1;
const CREATE = 0o100 | 0o200; // O_CREAT | O_EXCL, as the kernel creates

/** A nanosecond timestamp in milliseconds, as the backend reports it. */
const milliseconds = (ns: bigint) =>
  Number(ns / 1_000_000n) + Number(ns % 1_000_000n) / 1_000_000;
const nativeStat = (path: string) => statSync(path, { bigint: true });

// A guest chmod or chown lives in the metadata overlay, but its ctime must
// come from the clock the host file system stamps mtimes with, as every
// timestamp does on macOS, Linux and the BSDs. With `Date.now()`, truncated to
// the millisecond, a chmod's ctime could land before the mtime of a file
// created just before it, and gnulib's test-stat-time failed on host mounts.
// A millisecond number this large resolves to about a quarter of a
// microsecond, so times are compared to within one.
describe.skipIf(process.platform === "win32")("HostFileSystem change times", () => {
  const roots: string[] = [];
  const root = () => {
    const dir = mkdtempSync(join(tmpdir(), "kandelo-change-time-"));
    roots.push(dir);
    return dir;
  };

  afterEach(() => {
    for (const dir of roots.splice(0)) rmSync(dir, { recursive: true, force: true });
  });

  it("stamps a guest chmod, fchmod and chown with the host file system's clock", () => {
    const dir = root();
    const fsys = new HostFileSystem(dir, "/tmp");
    fsys.close(fsys.open("/file", O_WRONLY | CREATE, 0o644));
    fsys.close(fsys.open("/later", O_WRONLY | CREATE, 0o644));
    const nativeMode = Number(nativeStat(join(dir, "file")).mode) & 0o7777;

    fsys.chmod("/file", 0o400);
    let native = nativeStat(join(dir, "file"));
    expect(fsys.stat("/file").ctimeMs).toBeCloseTo(milliseconds(native.ctimeNs), 3);
    expect(native.ctimeNs).toBeGreaterThanOrEqual(nativeStat(join(dir, "later")).mtimeNs);
    expect(Number(native.mode) & 0o7777).toBe(nativeMode);
    expect(fsys.stat("/file").mode & 0o7777).toBe(0o400);

    const handle = fsys.open("/later", O_WRONLY, 0);
    fsys.fchmod(handle, 0o600);
    fsys.close(handle);
    native = nativeStat(join(dir, "later"));
    expect(fsys.stat("/later").ctimeMs).toBeCloseTo(milliseconds(native.ctimeNs), 3);

    fsys.chown("/file", 1000, 1000);
    native = nativeStat(join(dir, "file"));
    expect(fsys.stat("/file").ctimeMs).toBeCloseTo(milliseconds(native.ctimeNs), 3);
    expect(fsys.stat("/file").uid).toBe(1000);
  });

  it("gives a new file and directory their creation time as the change time", () => {
    const dir = root();
    const fsys = new HostFileSystem(dir, "/tmp");

    fsys.close(fsys.open("/file", O_WRONLY | CREATE, 0o500));
    fsys.mkdir("/dir", 0o700);

    for (const name of ["file", "dir"]) {
      expect(fsys.stat(`/${name}`).ctimeMs).toBeCloseTo(
        milliseconds(nativeStat(join(dir, name)).ctimeNs),
        3,
      );
    }
    expect(fsys.stat("/file").mode & 0o7777).toBe(0o500);
  });
});
