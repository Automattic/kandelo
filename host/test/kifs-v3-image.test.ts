/** A `/` image that is a KIFS v3 volume boots like one in the older format. */
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, truncateSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import { createOverlayActivationCodec } from "../src/vfs/overlay-activation-codec";
import { nativeOverlayControlCall } from "./fixtures/native-overlay-activation";
import {
  buildKifsGuestFixture, capacityProgram, imageIdentity, kifsGuestPath, kifsGuestProgram, kifsGuestSuccess,
} from "./fixtures/kifs-v3-guest";
import { readSavedShellPrograms } from "./fixtures/kifs-v3-shell";

describe("KIFS v3 images", () => {
  let directory: string;
  let fixture: ReturnType<typeof buildKifsGuestFixture>;
  let kernel: ArrayBuffer;
  beforeAll(() => {
    directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-image-"));
    fixture = buildKifsGuestFixture(directory, imageIdentity);
    kernel = Uint8Array.from(readSavedShellPrograms(capacityProgram).kernel).buffer;
  });
  afterAll(() => rmSync(directory, { recursive: true, force: true }));

  it.each([
    ["from memory", () => ({ rootfsImage: Uint8Array.from(fixture.image) })],
    ["in pages from a file", () => ({ rootfsImageFile: fixture.path })],
  ])("boots %s, runs a program, and exports its disk", async (_name, image) => {
    const output: string[] = [];
    const record = (_pid: number, bytes: Uint8Array) => {
      output.push(new TextDecoder().decode(bytes));
    };
    const text = (bytes: Uint8Array | null) => new TextDecoder().decode(bytes ?? undefined);
    const computer = () => new NodeKernelHost({
      ...image(), rootfsLazyAssets: fixture.assets, onStdout: record, onStderr: record,
    });
    const program = computer();
    try {
      await program.init(kernel);
      const { exit } = await program.spawnFromVfs(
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
      await source.init(kernel);
      expect(text(await source.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
      expect(text(await source.readFileFromVfs("/opt/deferred/file"))).toBe("deferred KIFS guest file\n");
      await source.writeFileToVfs("/opt/captured", new Uint8Array([7]));
      exported = await source.exportRootfsImage();
    } finally {
      await source.destroy();
    }

    const restored = new NodeKernelHost({ rootfsImage: exported, rootfsLazyAssets: fixture.assets });
    try {
      await restored.init(kernel);
      expect(await restored.readFileFromVfs("/opt/captured")).toEqual(new Uint8Array([7]));
      expect(text(await restored.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
    } finally {
      await restored.destroy();
    }
  }, 60_000);

  describe("as the disk of a new saved computer", () => {
    const text = (bytes: Uint8Array | null) => new TextDecoder().decode(bytes ?? undefined);
    const computer = (path: string, options = {}) => new NodeKernelHost({
      rootfsImageFile: fixture.path, rootfsLazyAssets: fixture.assets,
      experimentalResizablePersistencePath: path, ...options,
    });
    const use = async (host: NodeKernelHost, run: () => Promise<void>) => {
      try {
        await host.init(kernel);
        await run();
      } finally { await host.destroy(); }
    };

    it("keeps its files, and its changes after a restart", async () => {
      const path = join(directory, "saved");
      let saved: Uint8Array | undefined;
      const first = computer(path);
      await use(first, async () => {
        const { exit } = await first.spawnFromVfs(
          kifsGuestPath, [kifsGuestPath, "image"], { uid: 0, gid: 0 },
        );
        expect(await exit).toBe(0);
        expect(text(await first.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
        await first.writeFileToVfs("/opt/kept", new Uint8Array([7]));
      });
      // A copy of the image, and no older journal.
      expect(statSync(`${path}.g0.volume`).size).toBe(fixture.image.length);
      expect(existsSync(path)).toBe(false);

      const second = computer(path, { requireExistingRootfsPersistence: true });
      await use(second, async () => {
        expect(await second.readFileFromVfs("/opt/kept")).toEqual(new Uint8Array([7]));
        expect(text(await second.readFileFromVfs("/opt/deferred/file"))).toBe("deferred KIFS guest file\n");
        saved = await second.exportRootfsImage();
      });
      // The export is an image, not a copy of this computer's disk.
      const third = new NodeKernelHost({ rootfsImage: saved, rootfsLazyAssets: fixture.assets });
      await use(third, async () => {
        expect(await third.readFileFromVfs("/opt/kept")).toEqual(new Uint8Array([7]));
        expect(text(await third.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
      });
    }, 60_000);

    it("starts again after an interrupted start", async () => {
      const path = join(directory, "interrupted");
      const first = computer(path);
      await use(first, async () => {});
      // What is on disk when a start stops while it copies the image: controls
      // that name the image, and part of the copy.
      const started = createOverlayActivationCodec(nativeOverlayControlCall).encode({
        sequence: 1, generation: 0, slot: "legacy", sealDigest: new Uint8Array(32),
        baseDigest: createHash("sha256").update(fixture.image).digest(),
      });
      for (const copy of [0, 1]) writeFileSync(`${path}.activation${copy}`, started);
      truncateSync(`${path}.g0.volume`, fixture.image.length / 2);
      truncateSync(`${path}.g0.volume-redo`);
      rmSync(`${path}.g0.volume-seal`);
      const expected = computer(path, { requireExistingRootfsPersistence: true });
      try { await expect(expected.init(kernel)).rejects.toThrow("no valid journal generation"); }
      finally { await expected.destroy(); }

      const second = computer(path);
      await use(second, async () => {
        expect(text(await second.readFileFromVfs("/opt/deferred/member"))).toBe("deferred KIFS guest file\n");
      });
    }, 60_000);

    it("gives back the space of a copy that failed", async () => {
      const program = readFileSync(kifsGuestProgram).subarray(0, 4096);
      const damaged = Buffer.from(fixture.image);
      const at = damaged.indexOf(program);
      expect(at).toBeGreaterThan(0);
      damaged[at + 100]! ^= 1;
      const image = join(directory, "damaged.vfs");
      writeFileSync(image, damaged);
      const path = join(directory, "failed");
      const host = computer(path, { rootfsImageFile: image });
      try { await expect(host.init(kernel)).rejects.toThrow("errno 5"); }
      finally { await host.destroy(); }
      expect(statSync(`${path}.g0.volume`).size).toBe(0);
    });

    it("is not made when an existing computer was asked for", async () => {
      const path = join(directory, "absent");
      const host = computer(path, { requireExistingRootfsPersistence: true });
      try { await expect(host.init(kernel)).rejects.toThrow("no valid journal generation"); }
      finally { await host.destroy(); }
      expect(existsSync(`${path}.g0.volume`)).toBe(false);
    });
  });

  it("refuses a volume that belongs to a saved computer", async () => {
    const saved = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-saved-"));
    const host = new NodeKernelHost({ rootfsImage: Uint8Array.from(buildKifsGuestFixture(saved).image) });
    try {
      await expect(host.init(kernel)).rejects.toThrow("errno 5");
    } finally {
      await host.destroy();
      rmSync(saved, { recursive: true, force: true });
    }
  });
});
