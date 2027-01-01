/**
 * Real package acceptance through the dedicated Node kernel worker.
 * Frames and peer multiplayer are verified separately in the browser.
 */
import { describe, expect, it } from "vitest";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";
import { resolveBinary, tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { NodeComputer, internals } from "../../../../host/src/owner/node/computer";
import { sharedMemoryProgramPath } from "../../../../host/src/program/shared-memory-program";
import { evdevRecords } from "../../../../host/src/input/host-input";
import { extractZipEntry, parseZipCentralDirectory } from "../../../../images/vfs/lib/zip";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive } from "../../../../images/vfs/lib/image-helpers";
import {
  registerDeclaredShellLazyArchive,
  SHELL_LAZY_ARCHIVE_SPECS,
} from "../../../../images/vfs/scripts/shell-lazy-archives";
import { resolvePackagePrefix } from "../../../../host/test/package-prefix";
import { DEVICE_GROUPS } from "../../../../host/test/support/device-groups";
import { DISPLAY_GROUP, TEST_MEMORY_GROUPS } from "../../../../host/test/support/memory-group";

const bundle = tryResolveBinary("programs/wasm32/freeciv-browser-bundle/freeciv.zip");
const encoder = new TextEncoder();
const env = [
  "HOME=/home/maker", "USER=maker", "LANG=C.UTF-8", "TERM=dumb",
  "ICU_DATA=/usr/share/icu", "FREECIV_DATA_PATH=/usr/share/freeciv",
];

async function boot(display = false) {
  const fs = KandeloImageFs.create();
  fs.setImageCapacity((display ? 64 : 16) * 1024 * 1024);
  for (const path of ["/tmp", "/etc", "/usr", "/home/maker"]) {
    ensureDirRecursive(fs, path);
  }
  // The server runs as uid 1000 and saves its game here.
  fs.chown("/home/maker", 1000, 1000);
  const spec = SHELL_LAZY_ARCHIVE_SPECS.find((spec) => spec.id === "freeciv")!;
  const archive = registerDeclaredShellLazyArchive(fs, spec, () => bundle!);
  if (display) {
    // A memory group, from which the client draws, runs grouped outputs. SDL
    // finds the keyboard through libudev.
    const udev = join(resolvePackagePrefix("libudev-zero"), "lib");
    const grouped = new Uint8Array(readFileSync(resolveBinary("programs/wasm32/freeciv/freeciv-client-shared.zip")));
    const install = (ordinary: Uint8Array, variant: Uint8Array) => {
      const path = sharedMemoryProgramPath(createHash("sha256").update(ordinary).digest("hex"));
      ensureDirRecursive(fs, path.slice(0, path.lastIndexOf("/")));
      fs.writeFile(path, variant, 0o755);
    };
    install(readFileSync(resolveBinary("programs/wasm32/freeciv/freeciv-sdl2.wasm")),
      extractZipEntry(grouped, parseZipCentralDirectory(grouped)[0]!));
    const library = new Uint8Array(readFileSync(join(udev, "libudev.so")));
    install(library, new Uint8Array(readFileSync(join(udev, "libudev-shared.wasm"))));
    ensureDirRecursive(fs, "/usr/lib");
    fs.writeFile("/usr/lib/libudev.so.1", library, 0o755);
  }
  let output = "";
  const record = (_pid: number, bytes: Uint8Array) => {
    output += new TextDecoder().decode(bytes);
  };
  const host = new NodeComputer({
    onStdout: record,
    onStderr: record,
  }, display ? {
    memoryGroups: TEST_MEMORY_GROUPS,
    kgpuWebGL2Factory: new URL("../../../../host/test/support/kgpu-webgl2-double.ts", import.meta.url).href,
  } : {});
  await internals(host).start({
    from: await fs.saveImage(),
    lazyFiles: { urlBase: "https://freeciv.test/", assetDirectory: "https://freeciv.test/", closedAssets: [{
      url: "https://freeciv.test/assets/programs/wasm32/freeciv-browser-bundle/freeciv.zip",
      bytes: archive.bytes,
    }] },
  });
  return { host, output: () => output };
}

describe.skipIf(!bundle)("Freeciv package runtime", () => {
  it("runs both shipped executables from the lazy archive", async () => {
    const { host, output } = await boot();
    try {
      for (const name of ["client", "server"]) {
        const { exit } = await host.spawn(
          `/usr/libexec/freeciv/${name}.wasm`,
          [`freeciv-${name}`, "--version"],
          { env, uid: 1000, gid: 1000, groups: DEVICE_GROUPS, cwd: "/home/maker" },
        );
        expect(await exit, output()).toBe(0);
      }
      expect(output().match(/3\.2\.6/g)?.length, output()).toBeGreaterThanOrEqual(2);
    } finally {
      await host.destroy();
    }
  }, 90_000);

  it("ends the client when a player quits from the main menu", async () => {
    const { host, output } = await boot(true);
    try {
      internals(host).kmsSetDisplaySize(1, 640, 480);
      // With sound, as the gallery starts it: freed memory is used again at
      // once only in a program with a second thread.
      const { exit } = await internals(host).spawn("/usr/libexec/freeciv/client.wasm", ["freeciv"], {
        env: [...env, "SDL_VIDEODRIVER=kmsdrm", "SDL_AUDIODRIVER=dsp"], memoryGroup: DISPLAY_GROUP,
        uid: 1000, gid: 1000, groups: DEVICE_GROUPS, cwd: "/home/maker",
      });
      // Escape is the key of the menu's "Quit". Nothing says when the menu is
      // there, so press it until the client ends. A client that lost its menu
      // ignores the key.
      const escape = 1, press = () => internals(host).reportInput(evdevRecords(
        [0, 1, escape, 1], [0, 0, 0, 0], [0, 1, escape, 0], [0, 0, 0, 0]));
      const timer = setInterval(press, 500);
      try { expect(await exit, output()).toBe(0); } finally { clearInterval(timer); }
    } finally {
      await host.destroy();
    }
  }, 120_000);

  it("loads the ruleset, plays AI turns, saves, and reloads a real game", async () => {
    const { host, output } = await boot();
    const run = async (extra: string[], stdin: string) => {
      const reservation = createServer();
      await new Promise<void>((resolve) => reservation.listen(0, "127.0.0.1", resolve));
      const port = (reservation.address() as { port: number }).port;
      await new Promise<void>((resolve) => reservation.close(() => resolve()));
      const before = output().length;
      const { exit } = await host.spawn(
        "/usr/libexec/freeciv/server.wasm",
        ["freeciv-server", "--Announce", "none", "--bind", "127.0.0.1", "--port", String(port),
          "--exit-on-end", "--saves", "/home/maker", ...extra],
        { env, uid: 1000, gid: 1000, groups: DEVICE_GROUPS, cwd: "/home/maker",
          stdin: encoder.encode(stdin) },
      );
      expect(await exit, output()).toBe(0);
      // The server can exit successfully after rejecting a console setting.
      // A save/reload alone would therefore pass with a misspelled workload.
      expect(output().slice(before)).not.toMatch(
        /^(?:Option ['"][^'"]+['"] not recognized\.|Unknown command\b)/im,
      );
    };
    try {
      await run([], [
        "set minplayers 0", "set aifill 2", "set endturn 2", "set saveturns 1",
        "set timeout 1", "set first_timeout 1",
        "set mapsize PLAYER", "set tilesperplayer 50", "start", "",
      ].join("\n"));
      const saves = (await host.readDirFromVfs("/home/maker")) ?? [];
      const saved = saves.find((entry) => /\.sav(?:\.[a-z0-9]+)?$/.test(entry.name));
      expect(saved, output()).toBeDefined();
      const path = `/home/maker/${saved!.name}`;
      const bytes = await host.readFileFromVfs(path);
      expect(bytes?.length, output()).toBeGreaterThan(100);
      const before = output().length;
      await run(["--file", path], "quit\n");
      expect(output().slice(before)).toMatch(/load|Load/);
      expect(output()).not.toMatch(/Failed to load|Cannot load|undefined symbol|RuntimeError: unreachable/);
    } finally {
      await host.destroy();
    }
  }, 150_000);
});
