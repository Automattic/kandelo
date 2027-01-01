import { readFileSync } from "node:fs";
import type { Worker } from "node:worker_threads";
import { zstdCompressSync } from "node:zlib";
import { describe, expect, it, vi } from "vitest";

import { tryResolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer } from "../src/owner/node/computer";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { maybeDecompressImage } from "../src/vfs/vfs-image-transport";

// Counts what this thread decompresses. The kernel's Worker has its own module.
vi.mock("../src/vfs/vfs-image-transport", { spy: true });

/**
 * An image the kernel refuses fails init rather than booting a half-usable
 * computer.
 *
 * The kernel authenticates the image itself (`rootfs::load_image`), so a real
 * kernel must be present to refuse one. The Rust loader is the first parser to
 * meet the image bytes, and it refuses mismatched ABIs, undescribed archives
 * and unverifiable set-ID bits.
 */
const kernelPath = tryResolveBinary("kernel.wasm");
const haveKernel = kernelPath !== null;

function asArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

describe("NodeComputer refuses an image the kernel rejects", () => {
  it.skipIf(!haveKernel)(
    "fails init on an image declaring an ABI this kernel was not built for",
    async () => {
      const fs = KandeloImageFs.create();
      fs.mkdir("/etc", 0o755);
      fs.writeFile("/etc/hostname", new TextEncoder().encode("kandelo\n"), 0o644);
      // An ABI no build of this kernel carries. `check_declared_abi` answers
      // EPROTO, which is the truthful failure for a stale or foreign artifact
      // rather than a best-effort boot of one.
      const image = await fs.saveImage({ metadata: { version: 1, kernelAbi: 7 } });

      const host = new NodeComputer();
      try {
        await expect(
          host.start({ from: image, kernel: asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))) }),
        ).rejects.toThrow();
      } finally {
        await host.destroy();
      }
    },
    30_000,
  );

  it.skipIf(!haveKernel)(
    "boots the same tree when the image declares nothing about the ABI",
    async () => {
      // THE NEGATIVE CONTROL. Without it the refusal above could be any
      // failure this fixture happens to produce — an empty `/etc`, a missing
      // init, a kernel that cannot boot a two-entry image — and the test would
      // read as a working gate either way.
      const fs = KandeloImageFs.create();
      fs.mkdir("/etc", 0o755);
      fs.writeFile("/etc/hostname", new TextEncoder().encode("kandelo\n"), 0o644);
      const image = await fs.saveImage();

      const host = new NodeComputer();
      try {
        await host.start({ from: image, kernel: asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))) });
        expect(await host.readFileFromVfs("/etc/hostname")).toEqual(
          new TextEncoder().encode("kandelo\n"),
        );
      } finally {
        await host.destroy();
      }
    },
    30_000,
  );

  it.skipIf(!haveKernel)("has the kernel's Worker decompress an image, and refuse a broken one", async () => {
    const fs = KandeloImageFs.create();
    fs.mkdir("/etc", 0o755);
    fs.writeFile("/etc/hostname", new TextEncoder().encode("kandelo\n"), 0o644);
    const image = new Uint8Array(zstdCompressSync(await fs.saveImage()));
    const kernel = asArrayBuffer(new Uint8Array(readFileSync(kernelPath!)));
    vi.mocked(maybeDecompressImage).mockClear();
    // The caller keeps the image, and can start another computer from it.
    const buffer = asArrayBuffer(image);
    for (const from of [image, buffer, buffer]) {
      const host = new NodeComputer();
      try {
        await host.start({ from, kernel });
        expect(await host.readFileFromVfs("/etc/hostname")).toEqual(new TextEncoder().encode("kandelo\n"));
      } finally {
        await host.destroy();
      }
    }
    const workers: Worker[] = [];
    const noteWorker = (worker: Worker) => { workers.push(worker); };
    process.on("worker", noteWorker);
    try {
      await expect(new NodeComputer().start({ from: image.subarray(0, 20), kernel })).rejects.toThrow(/zstd/);
    } finally {
      process.off("worker", noteWorker);
    }
    // The kernel's Worker and the supervisor. One that has ended has no number.
    expect(workers.map(({ threadId }) => threadId)).toEqual([-1, -1]);
    expect(maybeDecompressImage).not.toHaveBeenCalled();
  }, 30_000);
});
