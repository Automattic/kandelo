import { createHash } from "node:crypto";
import { afterEach, describe, expect, it, vi } from "vitest";
import { prepareBrowserDistroImage } from "../src/linux/browser-distro-image";

const bytes = new Uint8Array([0x00, 0xff, 0x62, 0x01]);
const distro = {
  name: "alpine",
  image: "https://kandelo.example/alpine.erofs",
  size: bytes.byteLength,
  sha256: createHash("sha256").update(bytes).digest("hex"),
  memoryMiB: 512,
};

afterEach(() => vi.unstubAllGlobals());

describe("browser Linux distro image transport", () => {
  it("preserves lazy reads on a host that supports byte ranges", async () => {
    const fetchDisk = vi.fn(async () => new Response(bytes.subarray(0, 1), {
      status: 206,
      headers: { "Content-Range": "bytes 0-0/4" },
    }));
    vi.stubGlobal("fetch", fetchDisk);
    const progress = vi.fn();
    await expect(prepareBrowserDistroImage(distro, new AbortController().signal, progress))
      .resolves.toBe(distro.image);
    expect(fetchDisk).toHaveBeenCalledWith(distro.image, expect.objectContaining({
      headers: { Range: "bytes=0-0" },
    }));
    expect(progress).not.toHaveBeenCalled();
  });

  it("uses the verified full response when the host ignores a Range request", async () => {
    const fetchDisk = vi.fn(async () => new Response(bytes));
    const fetchBlob = globalThis.fetch;
    vi.stubGlobal("fetch", fetchDisk);
    const image = await prepareBrowserDistroImage(distro, new AbortController().signal, vi.fn());
    try {
      expect(image).toMatch(/^blob:/);
      expect(new Uint8Array(await (await fetchBlob(image)).arrayBuffer())).toEqual(bytes);
      expect(fetchDisk).toHaveBeenCalledTimes(1);
    } finally {
      URL.revokeObjectURL(image);
    }
  });

  it("rejects a whole response with the wrong length or digest", async () => {
    for (const body of [bytes.subarray(1), new Uint8Array([1, 2, 3, 4]), new Uint8Array(5)]) {
      vi.stubGlobal("fetch", async () => new Response(body));
      await expect(prepareBrowserDistroImage(distro, new AbortController().signal, vi.fn()))
        .rejects.toThrow(/declared (?:size|identity)/);
    }
  });
});
