import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { zipSync } from "fflate";
import { beforeAll, describe, expect, it } from "vitest";
import { NodeComputer } from "../../../../host/src/owner/node/computer";
import { resolveBinary } from "../../../../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive } from "../../../../images/vfs/scripts/vfs-image-helpers";
import { dosSmokeCom } from "./fixtures";
import { DEVICE_GROUPS } from "../../../../host/test/support/device-groups";

const env = ["HOME=/home/player", "PATH=/usr/bin:/bin"];
const text = new TextDecoder();

describe("dos-play in Kandelo", () => {
  let kernel: ArrayBuffer;
  let goodImage: Uint8Array;
  let corruptImage: Uint8Array;
  let staleLockImage: Uint8Array;
  beforeAll(async () => {
    kernel = Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer;
    const archive = zipSync({ "release/SMOKE.COM": dosSmokeCom(false), "release/LICENSE": new TextEncoder().encode("fixture notice") });
    const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
    const digest = sha256(archive);
    // As made for a DOS installer: the game is in a ZIP inside the ZIP.
    const installer = zipSync({ "INSTALL.BAT": new TextEncoder().encode("DEICE"),
      "SMOKE.1": zipSync({ "SMOKE.COM": dosSmokeCom(false),
        // Attributes as PKZIP 2.0 for DOS left them: unzip takes 0673 from these.
        "SMOKE.DOC": [new TextEncoder().encode("inner notice"), { os: 0, attrs: 0x9bbbf720 }] }) });
    const make = async (sha: string, staleLockPid?: string) => {
      const fs = KandeloImageFs.create();
      fs.setImageCapacity(64 * 1024 * 1024);
      for (const dir of ["/bin", "/usr/bin", "/usr/share/dos-play", "/fixtures", "/home/player", "/tmp"])
        ensureDirRecursive(fs, dir);
      fs.chown("/home/player", 1000, 1000);
      fs.chmod("/tmp", 0o1777);
      const install = (path: string, artifact: string) => fs.writeFile(path, readFileSync(resolveBinary(artifact)), 0o755);
      install("/bin/bash", "programs/bash/bash.wasm");
      fs.symlink("/bin/bash", "/bin/sh");
      install("/bin/coreutils", "programs/coreutils/coreutils.wasm");
      for (const name of ["cat", "mkdir", "mv", "rm", "cp", "wc", "cut", "sha256sum", "mktemp", "chmod"])
        fs.symlink("/bin/coreutils", `/bin/${name}`);
      for (const name of ["grep", "curl", "unzip"])
        install(`/usr/bin/${name}`, `programs/wasm32/${name}/${name}.wasm`);
      install("/usr/bin/dosbox-pure", "programs/dosbox-pure/dosbox-pure.wasm");
      install("/usr/bin/dos-play", "programs/dosbox-pure/bin/dos-play");
      fs.writeFile("/usr/share/dos-play/games.tsv", new TextEncoder().encode(
        `smoke\t${archive.length}\t${sha}\tfile:///fixtures/game.zip\tzip\trelease\tSMOKE.COM\tDOS smoke fixture\tCC0-1.0\n`
        + `installer\t${installer.length}\t${sha256(installer)}\tfile:///fixtures/installer.zip\tzip:SMOKE.1\t.\tSMOKE/SMOKE.COM\tDOS installer fixture\tCC0-1.0\n`), 0o644);
      fs.writeFile("/fixtures/installer.zip", installer, 0o644);
      fs.writeFile("/fixtures/game.zip", archive, 0o644);
      if (staleLockPid !== undefined) {
        // The lock a download killed outright leaves behind.
        const lock = "/home/player/.local/share/dos-play/.smoke.lock";
        ensureDirRecursive(fs, lock);
        for (const dir of ["/home/player/.local", "/home/player/.local/share", "/home/player/.local/share/dos-play", lock])
          fs.chown(dir, 1000, 1000);
        fs.writeFile(`${lock}/pid`, new TextEncoder().encode(`${staleLockPid}\n`), 0o644);
        fs.chown(`${lock}/pid`, 1000, 1000);
        const previous = "/home/player/.local/share/dos-play/smoke";
        ensureDirRecursive(fs, previous);
        fs.chown(previous, 1000, 1000);
        fs.writeFile(`${previous}/OLD.SAV`, new TextEncoder().encode("saved progress"), 0o644);
        fs.writeFile(`${previous}/.download-sha256`, new TextEncoder().encode("old pin"), 0o644);
      }
      return fs.saveImage();
    };
    goodImage = await make(digest);
    corruptImage = await make("0".repeat(64));
    staleLockImage = await make(digest, "999999");
  }, 600_000);

  async function boot(image: Uint8Array) {
    let log = "";
    const host = new NodeComputer({
      onStderr: (_pid, data) => { log += text.decode(data); },
      onStdout: (_pid, data) => { log += text.decode(data); },
    });
    await host.start({ from: image, kernel });
    const run = async (...args: string[]) => {
      const child = await host.spawn("/usr/bin/dos-play", ["dos-play", ...args], { env, uid: 1000, gid: 1000, groups: DEVICE_GROUPS });
      return child.exit;
    };
    return { host, run, log: () => log };
  }

  it("downloads, verifies and unpacks a game, preserves its notice, then launches from cache", async () => {
    const { host, run, log } = await boot(goodImage);
    const game = "/home/player/.local/share/dos-play/smoke";
    try {
      expect(await run("--list"), log()).toBe(0);
      expect(log()).toContain("DOS smoke fixture");
      expect(await run("smoke", "--frames", "120"), log()).toBe(0);
      expect(Array.from(await host.readFileFromVfs(`${game}/RESULT.TXT`) ?? [])).toEqual([0x61]);
      expect(text.decode((await host.readFileFromVfs(`${game}/LICENSE`))!)).toBe("fixture notice");
      // Removing the source proves the second launch uses the installed game.
      const remove = await host.spawn("/bin/rm", ["rm", "/fixtures/game.zip"], { env });
      expect(await remove.exit).toBe(0);
      expect(await run("smoke", "--frames", "60"), log()).toBe(0);
      expect(log().match(/Downloading DOS smoke fixture/g)).toHaveLength(1);
      expect(log().match(/running x86 interpreter/g)).toHaveLength(2);
    } finally { await host.destroy(); }
  }, 120_000);

  it("unpacks the game inside an archive for a DOS installer, and keeps the rest", async () => {
    const { host, run, log } = await boot(goodImage);
    const game = "/home/player/.local/share/dos-play/installer";
    const read = async (path: string) => text.decode(await host.readFileFromVfs(`${game}/${path}`) ?? undefined);
    try {
      expect(await run("installer", "--frames", "120"), log()).toBe(0);
      expect(await read("SMOKE/RESULT.TXT")).toBe("a");
      expect([await read("SMOKE/SMOKE.DOC"), await read("INSTALL.BAT")]).toEqual(["inner notice", "DEICE"]);
      const list = await host.spawn("/bin/coreutils", ["ls", "-l", `${game}/SMOKE/SMOKE.DOC`], { env });
      expect(await list.exit).toBe(0);
      expect(log()).toMatch(/^-rw-r-x--x .*SMOKE\.DOC$/m);
    } finally { await host.destroy(); }
  }, 120_000);

  it("rejects changed bytes before extracting or launching and removes the incomplete download", async () => {
    const { host, run, log } = await boot(corruptImage);
    try {
      expect(await run("smoke"), log()).toBe(1);
      expect(log()).toContain("SHA-256 mismatch");
      expect(log()).not.toContain("running x86 interpreter");
      expect(await host.readFileFromVfs("/home/player/.local/share/dos-play/smoke/SMOKE.COM")).toBeNull();
      expect(await host.readFileFromVfs("/home/player/.local/share/dos-play/.smoke.lock/download")).toBeNull();
    } finally { await host.destroy(); }
  }, 90_000);

  it("recovers a stale download lock and backs up the previous install", async () => {
    const { host, run, log } = await boot(staleLockImage);
    try {
      expect(await run("smoke", "--frames", "60"), log()).toBe(0);
      expect(log()).toContain("Removing the lock of an interrupted download: smoke");
      const backup = log().match(/Previous installation and saves kept at (.*\/install)/)?.[1];
      expect(backup).toBeDefined();
      expect(text.decode((await host.readFileFromVfs(`${backup}/OLD.SAV`))!)).toBe("saved progress");
      expect(log()).toContain("running x86 interpreter");
      expect(await host.readFileFromVfs("/home/player/.local/share/dos-play/.smoke.lock/pid")).toBeNull();
    } finally { await host.destroy(); }
  }, 120_000);
});
