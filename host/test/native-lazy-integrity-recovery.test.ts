import { createHash } from "node:crypto";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { describe, expect, it } from "vitest";
import { NodeKernelHost, internals } from "../src/node-kernel-host";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";

describe("native deferred content integrity", () => {
  // The server answers each request with the next body in `bodies`, then
  // repeats the last one.
  async function readThrough(bodies: Uint8Array[], good: Uint8Array,
    reads: (host: NodeKernelHost, fetches: () => number, diagnostics: Array<{ source: string; message: string }>) => Promise<void>) {
    let fetches = 0;
    const server = createServer((_request, response) => {
      const bytes = bodies[Math.min(fetches++, bodies.length - 1)];
      response.writeHead(200, { "content-length": bytes.length });
      response.end(bytes);
    });
    await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
    const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}/data`;
    const fs = KandeloImageFs.create();
    fs.registerLazyFile("/data", url, good.length, 0o644, createHash("sha256").update(good).digest("hex"));
    const diagnostics: Array<{ source: string; message: string }> = [];
    const host = new NodeKernelHost({
      onHostDiagnostic: diagnostic => diagnostics.push(diagnostic) });
    try {
      await host.start({ from: await fs.saveImage() });
      await reads(host, () => fetches, diagnostics);
    } finally {
      await host.destroy();
      await new Promise<void>((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
    }
  }

  const good = new TextEncoder().encode("verified bytes");
  const bad = good.slice();
  bad[0] ^= 0xff;
  const rejected = { pid: 0, source: "vfs-integrity",
    message: expect.stringMatching(/size or SHA-256 mismatch.*otherwise the read fails with EIO/) };

  it("refuses corrupt bytes once and reads the verified bytes the reload returns", async () => {
    await readThrough([bad, good], good, async (host, fetches, diagnostics) => {
      const before = await internals(host).statVfsPath("/data");
      const read = await host.readFileFromVfs("/data");
      expect(Buffer.compare(read!, good)).toBe(0);
      expect(fetches(), "one reload bypassing caches").toBe(2);
      expect(diagnostics, "the refusal stays visible").toContainEqual(rejected);
      expect(await internals(host).statVfsPath("/data")).toEqual(before);
    });
  }, 60_000);

  it("fails without mutation when the reload is corrupt too, and a deliberate later read fetches again", async () => {
    await readThrough([bad, bad, good], good, async (host, fetches, diagnostics) => {
      const before = await internals(host).statVfsPath("/data");
      await expect(host.readFileFromVfs("/data")).rejects.toThrow();
      expect(fetches(), "only one automatic reload").toBe(2);
      expect(diagnostics).toContainEqual(rejected);
      expect(await internals(host).statVfsPath("/data")).toEqual(before);
      const recovered = await host.readFileFromVfs("/data");
      expect(Buffer.compare(recovered!, good)).toBe(0);
      expect(fetches()).toBe(3);
    });
  }, 60_000);
});
