import { manifestEntries } from "../../../images/vfs/lib/manifest-entries.ts";
import { fileURLToPath } from "node:url";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it, vi } from "vitest";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { assertKandeloFilesystemLayout } from "../../../images/vfs/scripts/filesystem-layout";
import { COREUTILS_ALIASES } from "../../../images/vfs/lib/init/shell-manifest-files";
import { SHELL_LAZY_BINARY_SPECS } from "../../../images/vfs/lib/init/shell-program-manifests";
import { readShellManifestFragment } from "../../../images/vfs/lib/init/shell-manifest-files";
import { installManifestNodes } from "../../../images/vfs/scripts/install-manifest-nodes";
import { ensureDirRecursive, symlink, writeVfsFile } from "../../../images/vfs/lib/image-helpers";
import { resolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";

describe("Kandelo FHS image layout", () => {
  it("gives the base manifest and lazy composer the same single coreutils paths", () => {
    const installed = manifestEntries(
      fileURLToPath(new URL("../../../images/rootfs/packages.kandelo-manifest", import.meta.url)),
    ).flatMap(entry =>
      entry.kind === "node" && entry.package === "coreutils" ? [entry.path] : []);
    const expected = ["/bin/coreutils", ...COREUTILS_ALIASES];
    expect(installed.sort()).toEqual([...expected].sort());
    expect(SHELL_LAZY_BINARY_SPECS.find(s => s.id === "coreutils")?.symlinks).toEqual(expected.slice(1));
    expect(installed).toContain("/bin/ls");
    expect(installed).toContain("/usr/bin/sha256sum");
    expect(installed).toContain("/usr/sbin/chroot");
  });

  it("preserves multicall aliases and empty administrator directories", () => {
    const fs = KandeloImageFs.create();
    installManifestNodes(fs, readShellManifestFragment("runtime-layout"));
    writeVfsFile(fs, "/bin/coreutils", "multicall", 0o755);
    for (const path of COREUTILS_ALIASES) symlink(fs, "/bin/coreutils", path);
    expect(() => assertKandeloFilesystemLayout(fs)).not.toThrow();
    expect(fs.readlink("/var/run")).toBe("/run");
    expect(fs.readlink("/var/lock")).toBe("/run/lock");
    expect(fs.stat("/tmp").mode & 0o7777).toBe(0o1777);
    expect(fs.stat("/var/tmp").mode & 0o7777).toBe(0o1777);
  });

  it("keeps installed FHS recovery tools in /bin", () => {
    const manifest = manifestEntries(
      fileURLToPath(new URL("../../../images/rootfs/packages.kandelo-manifest", import.meta.url)),
    );
    for (const command of ["dmesg", "hostname", "kill", "more", "ed"]) {
      const paths = manifest.flatMap(entry =>
        entry.kind === "node" && [`/bin/${command}`, `/usr/bin/${command}`].includes(entry.path)
          ? [entry.path] : []);
      expect(paths).toEqual([`/bin/${command}`]);
    }
    for (const [id, paths] of [
      ["dmesg", ["/bin/dmesg"]], ["hostname", ["/bin/hostname"]], ["kill", ["/bin/kill"]],
      ["tar", ["/bin/tar"]], ["gzip", ["/bin/gzip", "/bin/gunzip", "/bin/zcat"]],
    ] as const) {
      const specs = SHELL_LAZY_BINARY_SPECS.filter(spec => spec.id === id);
      expect(specs).toHaveLength(1);
      const spec = specs[0]!;
      expect([spec.vfsPath, ...spec.symlinks]).toEqual(paths);
    }
  });

  it("rejects a duplicated command even when both names refer to one inode", () => {
    const fs = KandeloImageFs.create();
    ensureDirRecursive(fs, "/bin");
    writeVfsFile(fs, "/bin/cat", "cat", 0o755);
    ensureDirRecursive(fs, "/usr/bin");
    symlink(fs, "/bin/cat", "/usr/bin/cat");
    expect(() => assertKandeloFilesystemLayout(fs)).toThrow("/bin/cat duplicates /usr/bin/cat");
  });

  it("rejects lazy shipped files under /usr/local without reading them", () => {
    const fs = KandeloImageFs.create();
    ensureDirRecursive(fs, "/usr/local/bin");
    fs.registerLazyFile("/usr/local/bin/editor", "https://invalid.example/editor", 100, 0o755);
    const read = vi.spyOn(fs, "readFile");
    expect(() => assertKandeloFilesystemLayout(fs)).toThrow("/usr/local/bin/editor");
    expect(read).not.toHaveBeenCalled();
  });

  it("rejects configuration beneath /usr even when it is lazy", () => {
    const fs = KandeloImageFs.create();
    ensureDirRecursive(fs, "/usr/etc");
    fs.registerLazyFile("/usr/etc/man.conf", "https://invalid.example/man.conf", 100, 0o644);
    const read = vi.spyOn(fs, "readFile");
    expect(() => assertKandeloFilesystemLayout(fs)).toThrow("/usr/etc");
    expect(read).not.toHaveBeenCalled();
  });

  it("requires the system layout only for general-purpose images", () => {
    const fs = KandeloImageFs.create();
    ensureDirRecursive(fs, "/bin");
    writeVfsFile(fs, "/bin/kill", "not executable", 0o644);
    expect(() => assertKandeloFilesystemLayout(fs)).not.toThrow();
    expect(() => assertKandeloFilesystemLayout(fs, "general-purpose"))
      .toThrow(/\/boot: expected a directory[\s\S]*\/bin\/kill: expected an executable/);
  });

  it("requires the Dinit socket directory to be private and root-owned", () => {
    const fs = KandeloImageFs.create();
    ensureDirRecursive(fs, "/sbin");
    writeVfsFile(fs, "/sbin/dinit", "dinit", 0o755);
    expect(() => assertKandeloFilesystemLayout(fs)).toThrow("/run/kandelo-services");
    ensureDirRecursive(fs, "/run/kandelo-services", 0o755);
    expect(() => assertKandeloFilesystemLayout(fs)).toThrow("mode 0700");
    fs.chmod("/run/kandelo-services", 0o700);
    fs.chown("/run/kandelo-services", 1000, 1000);
    expect(() => assertKandeloFilesystemLayout(fs)).toThrow("root-owned");
    fs.chown("/run/kandelo-services", 0, 0);
    expect(() => assertKandeloFilesystemLayout(fs)).not.toThrow();
  });

  it.each(["/data", "/sqlite", "/php-src", "/mysql-test", "/var/www", "/usr/wasm32posix"])("rejects retired product root %s", path => {
    const fs = KandeloImageFs.create();
    ensureDirRecursive(fs, path);
    expect(() => assertKandeloFilesystemLayout(fs)).toThrow(path);
  });

  it("rejects mutable game directories in /usr while allowing game state in /var/games", () => {
    const fs = KandeloImageFs.create();
    ensureDirRecursive(fs, "/var/games/quake", 0o755);
    expect(() => assertKandeloFilesystemLayout(fs)).not.toThrow();
    ensureDirRecursive(fs, "/usr/share/quake", 0o777);
    expect(() => assertKandeloFilesystemLayout(fs)).toThrow("/usr/share/quake: mutable data");
  });

  it("retains /var/tmp and logs across Node reboots while clearing runtime files", async () => {
    const image = new Uint8Array(readFileSync(resolveBinary("programs/wasm32/shell.kandelo-disk")));
    const fs = KandeloImageFs.create();
    fs.loadImage(image);
    assertKandeloFilesystemLayout(fs, "general-purpose");
    const directory = mkdtempSync(join(tmpdir(), "kandelo-fhs-reboot-"));
    let closed = true;
    try {
      for (const recovered of [false, true]) {
        let output = "";
        const append = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
        const host = new NodeKernelHost({
          rootfsImage: image,
          experimentalResizablePersistencePath: join(directory, "journal"),
          requireExistingRootfsPersistence: recovered,
          onStdout: append, onStderr: append,
        });
        closed = false;
        try {
          await host.init();
          const runtime = await host.statVfsPath("/run/user/1000");
          expect(runtime).toMatchObject({ uid: 1000, gid: 1000 });
          expect(runtime!.mode & 0o7777).toBe(0o700);
          expect((await host.statVfsPath("/var/tmp"))!.mode & 0o7777).toBe(0o1777);
          const source = recovered
            ? '[[ $(</var/tmp/fhs-marker) == retained && ! -e /run/user/1000/fhs-marker && ! -e /tmp/fhs-marker ]]'
            : '[[ -L /var/run ]] && printf retained > /var/tmp/fhs-marker && printf transient > /var/run/user/1000/fhs-marker && printf transient > /tmp/fhs-marker';
          const process = await host.spawnFromVfs("/bin/bash", ["bash", "-c", source], {
            uid: 1000, gid: 1000, cwd: "/home/maker",
            env: ["HOME=/home/maker", "PATH=/usr/bin:/bin"],
          });
          expect(await process.exit, output).toBe(0);
          if (recovered) {
            expect(new TextDecoder().decode((await host.readFileFromVfs("/var/log/fhs-marker"))!)).toBe("retained log");
          } else {
            await host.writeFileToVfs("/var/log/fhs-marker", new TextEncoder().encode("retained log"), 0o640);
            expect(new TextDecoder().decode((await host.readFileFromVfs("/run/user/1000/fhs-marker"))!)).toBe("transient");
          }
        } finally {
          await host.destroy();
          closed = true;
        }
      }
    } finally {
      if (closed) rmSync(directory, { recursive: true, force: true });
      else console.error(`Retained FHS journal after unproven shutdown: ${directory}`);
    }
  }, 90_000);
});
