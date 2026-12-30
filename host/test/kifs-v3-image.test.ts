/** An image, a KIFS v3 volume, as `/` and as the disk of a saved computer. */
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, truncateSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodeKernelHost, type NodeMachineStartOptions, internals } from "../src/node-kernel-host";
import { imageActivationRecord } from "../../apps/browser-demos/test/support/image-activation-record";
import {
  buildKifsGuestFixture, capacityProgram, kifsGuestPath, kifsGuestProgram, kifsGuestSuccess,
} from "./fixtures/kifs-v3-guest";
import { readSavedShellPrograms } from "./fixtures/kifs-v3-shell";

describe("KIFS v3 images", () => {
  let directory: string;
  let fixture: ReturnType<typeof buildKifsGuestFixture>;
  let kernel: ArrayBuffer;
  beforeAll(() => {
    directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-image-"));
    fixture = buildKifsGuestFixture(directory);
    kernel = Uint8Array.from(readSavedShellPrograms(capacityProgram).kernel).buffer;
  });
  afterAll(() => rmSync(directory, { recursive: true, force: true }));

  it.each([
    ["from memory", () => Uint8Array.from(fixture.image)],
    ["in pages from a file", () => ({ file: fixture.path })],
  ])("boots %s, runs a program, and exports its disk", async (_name, image) => {
    const output: string[] = [];
    const record = (_pid: number, bytes: Uint8Array) => {
      output.push(new TextDecoder().decode(bytes));
    };
    const text = (bytes: Uint8Array | null) => new TextDecoder().decode(bytes ?? undefined);
    const computer = () => new NodeKernelHost({ onStdout: record, onStderr: record });
    const start = () => ({ from: image(), kernel, lazyFiles: { closedAssets: fixture.assets } });
    const program = computer();
    try {
      await internals(program).start(start());
      const { exit } = await program.spawn(
        kifsGuestPath, [kifsGuestPath, "image"], { uid: 0, gid: 0 },
      );
      expect(await exit, output.join("")).toBe(0);
      expect(output.join("")).toContain(kifsGuestSuccess);
    } finally {
      await program.destroy();
    }

    // An export needs a kernel with no process still shutting down, and a
    // program's exit is reported before its Worker has ended.
    const source = computer();
    let exported: Uint8Array;
    try {
      await internals(source).start(start());
      expect(text(await source.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
      expect(text(await source.readFileFromVfs("/opt/deferred/file"))).toBe("deferred KIFS guest file\n");
      await source.writeFileToVfs("/opt/captured", new Uint8Array([7]));
      exported = await internals(source).exportRootfsImage();
    } finally {
      await source.destroy();
    }

    const restored = new NodeKernelHost();
    try {
      await internals(restored).start({ from: exported, kernel, lazyFiles: { closedAssets: fixture.assets } });
      expect(await restored.readFileFromVfs("/opt/captured")).toEqual(new Uint8Array([7]));
      expect(text(await restored.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
    } finally {
      await restored.destroy();
    }
  }, 60_000);

  describe("as the disk of a new saved computer", () => {
    const text = (bytes: Uint8Array | null) => new TextDecoder().decode(bytes ?? undefined);
    const file = (path: string, suffix = "") => join(directory, `${path}${suffix}`);
    // A function, because the image is built before the first test.
    const image = () => ({ from: { file: fixture.path }, kernel, lazyFiles: { closedAssets: fixture.assets } });
    const computer = (path: string, mustExist = false): NodeMachineStartOptions =>
      ({ ...image(), savedComputer: { name: file(path), mustExist } });
    const use = async (host: NodeKernelHost, start: NodeMachineStartOptions, run: () => Promise<void>) => {
      try {
        await internals(host).start(start);
        await run();
      } finally { await host.destroy(); }
    };

    it("keeps its files, and its changes after a restart", async () => {
      const path = "saved";
      let saved: Uint8Array | undefined;
      const first = new NodeKernelHost();
      await use(first, computer(path), async () => {
        const { exit } = await first.spawn(
          kifsGuestPath, [kifsGuestPath, "image"], { uid: 0, gid: 0 },
        );
        expect(await exit).toBe(0);
        expect(text(await first.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
        await first.writeFileToVfs("/opt/kept", new Uint8Array([7]));
        await internals(first).prepareVfsDirectory("/srv/data/private", 0o750, 1000, 1001);
      });
      // The image, and what the disk remembers of it.
      const added = statSync(file(path, ".g0.volume")).size - fixture.image.length;
      expect(added).toBeGreaterThan(0);
      expect(added).toBeLessThanOrEqual(4096);
      expect(existsSync(file(path, ".g1.volume"))).toBe(false);

      const second = new NodeKernelHost();
      await use(second, computer(path, true), async () => {
        expect(await second.readFileFromVfs("/opt/kept")).toEqual(new Uint8Array([7]));
        expect(await internals(second).statVfsPath("/srv/data/private")).toMatchObject({ mode: 0o40750, uid: 1000, gid: 1001 });
        expect(await internals(second).statVfsPath("/srv/data")).toMatchObject({ mode: 0o40755, uid: 0, gid: 0 });
        expect(text(await second.readFileFromVfs("/opt/deferred/file"))).toBe("deferred KIFS guest file\n");
        saved = await internals(second).exportRootfsImage();
      });
      // The export is an image, not a copy of this computer's disk.
      const third = new NodeKernelHost();
      await use(third, { ...image(), from: saved! }, async () => {
        expect(await third.readFileFromVfs("/opt/kept")).toEqual(new Uint8Array([7]));
        expect(text(await third.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
      });
    }, 60_000);

    it("starts again after an interrupted start", async () => {
      const path = "interrupted";
      const first = new NodeKernelHost();
      await use(first, computer(path), async () => {});
      // What is on disk when a start stops while it copies the image: controls
      // that name the image, and part of the copy.
      const started = imageActivationRecord(createHash("sha256").update(fixture.image).digest());
      for (const copy of [0, 1]) writeFileSync(file(path, `.activation${copy}`), started);
      truncateSync(file(path, ".g0.volume"), 4096 * 9);
      truncateSync(file(path, ".g0.volume-redo"));
      rmSync(file(path, ".g0.volume-seal"));
      const expected = new NodeKernelHost();
      try { await expect(internals(expected).start(computer(path, true))).rejects.toThrow("no valid journal generation"); }
      finally { await expected.destroy(); }

      const second = new NodeKernelHost();
      await use(second, computer(path), async () => {
        expect(text(await second.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
      });
    }, 60_000);

    it("starts with a damaged file, and the read of it fails", async () => {
      const program = readFileSync(kifsGuestProgram).subarray(0, 4096);
      const damaged = Buffer.from(fixture.image);
      const at = damaged.indexOf(program);
      expect(at).toBeGreaterThan(0);
      damaged[at + 100]! ^= 1;
      const damagedImage = file("damaged.vfs");
      writeFileSync(damagedImage, damaged);
      const host = new NodeKernelHost();
      await use(host, { ...computer("damaged"), from: { file: damagedImage } }, async () => {
        await expect(host.readFileFromVfs(kifsGuestPath)).rejects.toThrow("errno 5");
        expect(text(await host.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
      });
    });

    it("is not made when an existing computer was asked for", async () => {
      const path = "absent";
      const host = new NodeKernelHost();
      try { await expect(internals(host).start(computer(path, true))).rejects.toThrow("no valid journal generation"); }
      finally { await host.destroy(); }
      expect(existsSync(file(path, ".g0.volume"))).toBe(false);
    });
  });

  it("refuses a volume that belongs to a saved computer", async () => {
    const saved = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-saved-"));
    const path = join(saved, "computer");
    const owner = new NodeKernelHost();
    try { await internals(owner).start({ from: { file: fixture.path }, kernel, savedComputer: { name: path } }); } finally { await owner.destroy(); }
    const host = new NodeKernelHost();
    try {
      await expect(host.start({ from: { file: `${path}.g0.volume` }, kernel })).rejects.toThrow("errno 5");
    } finally {
      await host.destroy();
      rmSync(saved, { recursive: true, force: true });
    }
  });
});
