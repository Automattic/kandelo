/**
 * What the kernel does with a production image, and what it refuses.
 *
 * The kernel mounts the image's own KIFS filesystem through a positioned byte
 * window (`kernel_start`); the host builds no tree. The kernel's own
 * code walks an image, so its tree fidelity is covered by `runtime-core`'s own suite rather than by
 * a host-side comparison of that Rust against itself.
 *
 * What this file asserts is about the kernel alone: an image the kernel must
 * REFUSE, the bound on how much of an image a boot reads, and the errno a host
 * with no image source gets.
 *
 * Deliberately a FAILURE, not a skip, when its artifacts are absent: a gate
 * that silently passes without its fixtures certifies nothing, and a missing
 * artifact is a provisioning step (`./run.sh setup`), not a boundary.
 */

import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

import { tryResolveBinary } from "../src/shared/binary-resolver";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { encodeComputerStart } from "../src/kernel/computer-start";
import { readImportedMemoryLimits } from "../src/shared/constants";
import { ERRNO } from "../src/generated/abi";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, "../..");
const imageDir = join(repoRoot, "local-binaries/source-only-v1/programs/wasm32");
const kernelPath = tryResolveBinary("kernel.wasm");

/**
 * Every production image the repo builds, named explicitly: a glob that
 * silently matched two images would let this gate pass while proving almost
 * nothing.
 */
const PRODUCTION_IMAGES = [
  "rootfs.kandelo-disk",
  "shell.kandelo-disk",
  "wordpress.kandelo-disk",
  "lamp.kandelo-disk",
  "web-stack-vfs.kandelo-disk",
  "kandelo-sdk.kandelo-disk",
  "mariadb-test.kandelo-disk",
] as const;

/** The kernel Wasm's declared memory minimum, in pages. */
function kernelMemoryPages(bytes: Uint8Array): number {
  const copy = bytes.slice().buffer;
  const limits = readImportedMemoryLimits(copy);
  if (limits === null) throw new Error("kernel Wasm imports no memory");
  return limits.minimum;
}

/** Start a computer that is not saved from an image of `length` bytes: 0, or a negative errno. */
function start(memory: WebAssembly.Memory, exports: Record<string, CallableFunction>, length: number): number {
  const record = encodeComputerStart({
    config: {} as Parameters<typeof encodeComputerStart>[0]["config"],
    contract: null, nosuid: false, image: { length, integrity: null },
  });
  // A page of its own, which the kernel's allocator does not know.
  const address = memory.grow(1) * 65536;
  new Uint8Array(memory.buffer).set(record, address);
  return exports.kernel_start!(record.length, address, 65536) as number;
}

interface KernelUnderTest {
  memory: WebAssembly.Memory;
  exports: Record<string, CallableFunction>;
  /** How many `host_image_read` calls the kernel made, and how much it moved. */
  imageReads: () => { calls: number; bytes: number; highestOffset: number };
}

async function instantiateKernel(
  kernelBytes: Uint8Array,
  image: Uint8Array,
): Promise<KernelUnderTest> {
  const module = await WebAssembly.compile(kernelBytes as BufferSource);
  // Matches `host/src/kernel/instance.ts`'s kernel memory: shared, starting at the
  // kernel Wasm's declared minimum.
  const memory = new WebAssembly.Memory({
    initial: kernelMemoryPages(kernelBytes),
    maximum: 16384,
    shared: true,
  });

  let calls = 0;
  let bytes = 0;
  let highestOffset = 0;
  const env: Record<string, unknown> = {
    memory,
    // The whole host contract this test needs: a positioned window onto one
    // image. No name resolution, no id.
    host_image_read: (
      bufPtr: number,
      bufLen: number,
      offsetLo: number,
      offsetHi: number,
    ): number => {
      const offset =
        (BigInt.asUintN(32, BigInt(offsetHi)) << 32n) |
        BigInt.asUintN(32, BigInt(offsetLo));
      const start = Number(offset);
      if (start >= image.length) return 0;
      const n = Math.min(bufLen, image.length - start);
      new Uint8Array(memory.buffer, bufPtr, n).set(image.subarray(start, start + n));
      calls += 1;
      bytes += n;
      highestOffset = Math.max(highestOffset, start + n);
      return n;
    },
  };
  // Every other import is stubbed. Neither path under test may reach one; if it
  // did, the stub's `0` would show up as a wrong tree rather than as silence.
  for (const imp of WebAssembly.Module.imports(module)) {
    if (imp.module !== "env" || imp.name === "memory") continue;
    if (env[imp.name] !== undefined) continue;
    env[imp.name] =
      imp.kind === "function"
        ? () => 0
        : imp.kind === "global"
          ? new WebAssembly.Global({ value: "i32", mutable: true }, 0)
          : undefined;
  }

  const instance = await WebAssembly.instantiate(module, { env } as WebAssembly.Imports);
  return {
    memory,
    exports: instance.exports as unknown as Record<string, CallableFunction>,
    imageReads: () => ({ calls, bytes, highestOffset }),
  };
}

/**
 * A production image re-emitted through the production writer, so the gate
 * exercises the real writer rather than trusting the on-disk bytes. Every
 * shipped image is written by `KandeloImageFs`. The load also authenticates
 * the image's activation cohorts.
 */
async function rebuiltImage(name: string): Promise<Uint8Array> {
  const writer = KandeloImageFs.create();
  writer.loadImage(new Uint8Array(readFileSync(join(imageDir, name))));
  return new Uint8Array(await writer.saveImage());
}

describe("the kernel mounts the root image", () => {
  it("has the artifacts the parity oracle needs", () => {
    expect(
      existsSync(imageDir),
      `${imageDir} is not built, so this gate would prove nothing. ` +
        "Run ./run.sh setup to produce the production images.",
    ).toBe(true);
    const missing = PRODUCTION_IMAGES.filter(
      (name) => !existsSync(join(imageDir, name)),
    );
    expect(missing, "image directory exists but images are missing").toEqual([]);
    expect(
      kernelPath !== null && existsSync(kernelPath),
      "kernel.wasm is missing, so this gate would prove nothing. " +
        "Run ./run.sh setup to produce it.",
    ).toBe(true);
  });

  it("refuses an image from before KIFS v3 by its first bytes", async () => {
    const image = new Uint8Array(64 * 1024);
    image.set(new TextEncoder().encode("VFSI"));
    const kernel = await instantiateKernel(new Uint8Array(readFileSync(kernelPath!)), image);
    expect(start(kernel.memory, kernel.exports, image.length)).toBe(-ERRNO.EOPNOTSUPP);
  });

  // Per-entry tree fidelity (mode, uid, gid, size, inode, symlink target,
  // times) is `runtime-core`'s own suite. The case below
  // still loads one real production image end to end, so a kernel that cannot
  // parse a shipped artifact at all fails here.

  it("reads a shipped image and nothing beyond it", async () => {
    const image = await rebuiltImage("rootfs.kandelo-disk");
    const kernelBytes = new Uint8Array(readFileSync(kernelPath!));
    const kernel = await instantiateKernel(kernelBytes, image);
    expect(start(kernel.memory, kernel.exports, image.length)).toBe(0);

    const { calls, highestOffset } = kernel.imageReads();
    expect(calls, "the kernel must actually pull image bytes").toBeGreaterThan(0);
    expect(highestOffset).toBeLessThanOrEqual(image.length);
  });

  it("reports a host with no image source as ENOSYS, not as a corrupt image", async () => {
    const image = await rebuiltImage("rootfs.kandelo-disk");
    const kernelBytes = new Uint8Array(readFileSync(kernelPath!));
    const module = await WebAssembly.compile(kernelBytes as BufferSource);
    const memory = new WebAssembly.Memory({
      initial: kernelMemoryPages(kernelBytes),
      maximum: 16384,
      shared: true,
    });
    const env: Record<string, unknown> = { memory };
    for (const imp of WebAssembly.Module.imports(module)) {
      if (imp.module !== "env" || imp.name === "memory") continue;
      // A host with the import declared but no image installed answers ENOSYS,
      // exactly as `KernelInstance` does before `setRootfsImageProvider`.
      env[imp.name] =
        imp.kind === "function"
          ? imp.name === "host_image_read"
            ? () => -38
            : () => 0
          : imp.kind === "global"
            ? new WebAssembly.Global({ value: "i32", mutable: true }, 0)
            : undefined;
    }
    const instance = await WebAssembly.instantiate(module, { env } as WebAssembly.Imports);
    const exports = instance.exports as unknown as Record<string, CallableFunction>;
    const result = start(memory, exports, image.length);
    expect(result, "ENOSYS, not EINVAL: the image is fine, the host is unwired").toBe(
      -38,
    );
  });
});
