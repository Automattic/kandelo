/** A `/` image that is a KIFS v3 volume boots like one in the older format. */
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import {
  buildKifsGuestFixture, capacityProgram, imageIdentity, kifsGuestPath, kifsGuestSuccess,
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
