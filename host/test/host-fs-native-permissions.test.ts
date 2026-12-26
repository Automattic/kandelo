import { afterEach, describe, expect, it } from "vitest";
import { mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HostFileSystem } from "../src/vfs/host-fs";

const O_WRONLY = 0o1;
const CREATE = 0o100 | 0o200; // O_CREAT | O_EXCL, as the kernel creates
const PERMISSIONS = 0o7777;

const nativePermissions = (path: string) => statSync(path).mode & PERMISSIONS;

describe.skipIf(process.platform === "win32")("HostFileSystem nativePermissions", () => {
  const roots: string[] = [];
  const root = () => {
    const dir = mkdtempSync(join(tmpdir(), "kandelo-native-permissions-"));
    roots.push(dir);
    return dir;
  };

  afterEach(() => {
    for (const dir of roots.splice(0)) rmSync(dir, { recursive: true, force: true });
  });

  it("writes the guest's modes to the files it creates and changes", () => {
    const dir = root();
    writeFileSync(join(dir, "existing"), "x", { mode: 0o600 });
    const fsys = new HostFileSystem(dir, "/usr/local", { nativePermissions: true });

    fsys.close(fsys.open("/tool", O_WRONLY | CREATE, 0o755));
    fsys.close(fsys.open("/data", O_WRONLY | CREATE, 0o644));
    fsys.mkdir("/lib", 0o755);
    fsys.chmod("/existing", 0o755);
    const handle = fsys.open("/data", O_WRONLY, 0);
    fsys.fchmod(handle, 0o664);
    fsys.close(handle);

    expect(nativePermissions(join(dir, "tool"))).toBe(0o755);
    expect(nativePermissions(join(dir, "data"))).toBe(0o664);
    expect(nativePermissions(join(dir, "lib"))).toBe(0o755);
    expect(nativePermissions(join(dir, "existing"))).toBe(0o755);
    expect(fsys.stat("/tool").mode & PERMISSIONS).toBe(0o755);
  });

  it("keeps the owner's access and leaves set-id bits to the guest", () => {
    const dir = root();
    const fsys = new HostFileSystem(dir, "/usr/local", { nativePermissions: true });

    fsys.close(fsys.open("/readonly", O_WRONLY | CREATE, 0o444));
    fsys.close(fsys.open("/setuid", O_WRONLY | CREATE, 0o4755));
    fsys.mkdir("/closed", 0o000);

    expect(nativePermissions(join(dir, "readonly"))).toBe(0o644);
    expect(nativePermissions(join(dir, "setuid"))).toBe(0o755);
    expect(nativePermissions(join(dir, "closed"))).toBe(0o700);
    expect(fsys.stat("/readonly").mode & PERMISSIONS).toBe(0o444);
    expect(fsys.stat("/setuid").mode & PERMISSIONS).toBe(0o4755);
  });

  it("leaves native modes alone without the option", () => {
    const dir = root();
    writeFileSync(join(dir, "existing"), "x", { mode: 0o600 });
    const fsys = new HostFileSystem(dir, "/usr/local");

    fsys.close(fsys.open("/tool", O_WRONLY | CREATE, 0o755));
    fsys.chmod("/existing", 0o755);

    expect(nativePermissions(join(dir, "tool"))).toBe(0o600);
    expect(nativePermissions(join(dir, "existing"))).toBe(0o600);
    expect(fsys.stat("/tool").mode & PERMISSIONS).toBe(0o755);
  });
});
