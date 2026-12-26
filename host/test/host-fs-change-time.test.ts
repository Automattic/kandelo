import { afterEach, describe, expect, it } from "vitest";
import { chmodSync, mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HostFileSystem } from "../src/vfs/host-fs";

const O_WRONLY = 0o1;
const CREATE = 0o100 | 0o200; // O_CREAT | O_EXCL, as the kernel creates

const nativeStat = (path: string) => statSync(path, { bigint: true });

// A guest chmod or chown lives in the kernel, but its ctime must come from the
// clock the host file system stamps mtimes with, as every timestamp does on
// macOS, Linux and the BSDs. The kernel's own clock can land before the mtime
// of a file created just before, and gnulib's test-stat-time failed on that.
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

  it("stamps a guest's status change with the host file system's clock and changes nothing else", () => {
    const dir = root();
    const fsys = new HostFileSystem(dir, "/tmp");
    fsys.close(fsys.open("/file", O_WRONLY | CREATE, 0o644));
    fsys.close(fsys.open("/later", O_WRONLY | CREATE, 0o644));
    const nativeMode = nativeStat(join(dir, "file")).mode;

    expect(fsys.chmod("/file", 0o400)).toBe(true);
    let native = nativeStat(join(dir, "file"));
    expect(native.ctimeNs).toBeGreaterThanOrEqual(nativeStat(join(dir, "later")).mtimeNs);
    expect(native.mode).toBe(nativeMode);

    const handle = fsys.open("/file", O_WRONLY, 0);
    const before = native.ctimeNs;
    expect(fsys.fchmod(handle, 0o600)).toBe(true);
    fsys.close(handle);
    native = nativeStat(join(dir, "file"));
    expect(native.ctimeNs).toBeGreaterThan(before);
    expect(native.mode).toBe(nativeMode);
  });

  it("says when it could not, so that the kernel stamps the change", () => {
    const dir = root();
    writeFileSync(join(dir, "setuid"), "");
    chmodSync(join(dir, "setuid"), 0o4700);
    // Changing it natively could clear the bit.
    expect(new HostFileSystem(dir, "/tmp").chmod("/setuid", 0o755)).toBe(false);
    expect(Number(nativeStat(join(dir, "setuid")).mode) & 0o7777).toBe(0o4700);
  });
});
