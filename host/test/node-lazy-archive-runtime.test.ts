import { createHash } from "node:crypto";
import { createServer } from "node:http";
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { zipSync } from "fflate";
import { describe, expect, it } from "vitest";

import { NodeKernelHost, internals } from "../src/node-kernel-host";
import { tryResolveBinary } from "../src/binary-resolver";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { parseZipCentralDirectory } from "../../images/vfs/lib/zip";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, "../..");
const mountProbe = join(repoRoot, "examples/mount_probe_test.wasm");
// Ask the resolver for the kernel rather than probing fixed paths: the kernel
// can live in a source-only generation (`local-binaries/source-only-v1`), and
// cargo's raw `target/` output is an artifact nothing checks for freshness.
const kernel = tryResolveBinary("kernel.wasm");
const available = existsSync(mountProbe) && kernel !== null;

function arrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

function integrity(bytes: Uint8Array): { sha256: string; bytes: number } {
  return {
    sha256: createHash("sha256").update(bytes).digest("hex"),
    bytes: bytes.byteLength,
  };
}

describe.skipIf(!available)("Node lazy archive runtime paths", () => {
  // `closedAssets` answers for the addresses it has and never reaches the
  // network. The kernel fetches an archive once and keeps it, and checks what
  // it got against the image. The names of the members are in the image, so
  // `open` works either way, and a failure appears as EIO on the read.
  it("reads a supplied archive once, and refuses a missing or changed one", async () => {
    const probeBytes = new Uint8Array(readFileSync(mountProbe));
    const archive = (name: string) => zipSync({ [`etc/${name}`]: new TextEncoder().encode("lazy archive\n") });
    const address = (name: string) => `https://example.com/${name}.zip`;
    const fs = KandeloImageFs.create();
    for (const name of ["supplied", "missing", "changed"]) {
      fs.registerLazyArchive({
        url: address(name),
        entries: parseZipCentralDirectory(archive(name)),
        mountPrefix: "/",
        integrity: integrity(archive(name)),
      });
    }
    const changed = archive("changed");
    changed[changed.length - 1]! ^= 1;

    let stdout = "";
    const downloads: string[] = [];
    const host = new NodeKernelHost({
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    }, {
      onLazyDownload: ({ status, url }) => { if (status === "complete") downloads.push(url); },
    });
    const read = async (name: string) => {
      stdout = "";
      const status = await (await host.spawn(arrayBuffer(probeBytes), ["mount_probe_test", "rootfs", `/etc/${name}`])).exit;
      return { status, stdout };
    };
    try {
      await internals(host).start({
        from: await fs.saveImage(),
        kernel: arrayBuffer(new Uint8Array(readFileSync(kernel!))),
        lazyFiles: { closedAssets: [
        { url: address("supplied"), bytes: archive("supplied") },
        { url: address("changed"), bytes: changed },
      ] },
      });
      for (let time = 0; time < 2; time++) {
        expect(await read("supplied")).toEqual({ status: 0, stdout: expect.stringContaining("ROOTFS size=13") });
      }
      expect(downloads).toEqual([address("supplied")]);
      for (const name of ["missing", "changed"]) {
        expect(await read(name)).toEqual({ status: 1, stdout: expect.stringContaining("ROOTFS read-errno=5") });
      }
    } finally {
      await host.destroy().catch(() => {});
    }
  });

  it("reads an archive from another address than the image records", async () => {
    const archive = zipSync({ "etc/elsewhere": new TextEncoder().encode("lazy archive\n") });
    const requests: string[] = [];
    // As ghcr.io does, the address leads to another.
    const server = createServer((request, response) => {
      requests.push(request.url!);
      if (request.url === "/blob") response.writeHead(307, { location: "/storage" }).end();
      else response.end(archive);
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const { port } = server.address() as { port: number };
    const url = "https://example.com/elsewhere.zip";
    const fs = KandeloImageFs.create();
    fs.registerLazyArchive({ url, entries: parseZipCentralDirectory(archive), mountPrefix: "/", integrity: integrity(archive) });
    let stdout = "";
    const host = new NodeKernelHost({
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    });
    try {
      await internals(host).start({
        from: await fs.saveImage(),
        kernel: arrayBuffer(new Uint8Array(readFileSync(kernel!))),
        lazyFiles: { sources: [{ url, sourceUrl: `http://127.0.0.1:${port}/blob`, sha256: integrity(archive).sha256, size: archive.length }] },
      });
      expect(requests).toEqual([]);
      const probe = arrayBuffer(new Uint8Array(readFileSync(mountProbe)));
      expect(await (await host.spawn(probe, ["mount_probe_test", "rootfs", "/etc/elsewhere"])).exit).toBe(0);
      expect(stdout).toContain("ROOTFS size=13");
      expect(requests).toEqual(["/blob", "/storage"]);
    } finally {
      await host.destroy().catch(() => {});
      await new Promise((resolve) => server.close(resolve));
    }
  });

  // With the in-kernel rootfs owning `/`, a read of
  // a lazy (not-yet-materialized) base file must park and retry until the host
  // materializes it — not fail with a spurious EIO. This exercises the whole
  // chain: overlay-owned `/` -> blob_read -> provider -> backend.open throws
  // EAGAIN (kicking off the async fetch) -> provider returns -EAGAIN -> kernel
  // parks the read -> host default poll-retry re-drives it -> materialized bytes.
  // Without the provider's EAGAIN propagation this fails (the first blob_read
  // returns EIO and the read never retries), so it pins the fix.
  it("materializes a lazy base file read through the kernel rootfs overlay", async () => {
    const probeBytes = new Uint8Array(readFileSync(mountProbe));
    const payload = new TextEncoder().encode("lazy-node-data"); // 14 bytes
    const dataArchive = zipSync({ "etc/lazy-runtime-data": payload });

    // Serve the archive from a local file:// URL the Node lazy transport can read.
    const temp = mkdtempSync(join(tmpdir(), "kandelo-lazy-rootfs-"));
    const dataArchivePath = join(temp, "data.zip");
    writeFileSync(dataArchivePath, dataArchive);

    const fs = KandeloImageFs.create();
    fs.registerLazyArchive({
      url: pathToFileURL(dataArchivePath).href,
      entries: parseZipCentralDirectory(dataArchive),
      mountPrefix: "/",
      integrity: integrity(dataArchive),
    });
    const image = await fs.saveImage();

    let stdout = "";
    let stderr = "";
    const host = new NodeKernelHost({
      onStdout: (_pid, bytes) => {
        stdout += new TextDecoder().decode(bytes);
      },
      onStderr: (_pid, bytes) => {
        stderr += new TextDecoder().decode(bytes);
      },
    });

    try {
      await host.start({ from: image, kernel: arrayBuffer(new Uint8Array(readFileSync(kernel!))) });
      expect(await (await host.spawn(arrayBuffer(probeBytes), [
        "mount_probe_test",
        "rootfs",
        "/etc/lazy-runtime-data",
      ])).exit).toBe(0);
      expect(stdout).toContain(`ROOTFS size=${payload.byteLength}`);
      expect(stderr).toBe("");
    } finally {
      await host.destroy().catch(() => {});
      rmSync(temp, { recursive: true, force: true });
    }
  });

  // A producer that reads only the archive's central directory knows its
  // length but not its digest. The length alone bounds the fetch.
  it("reads a member of an archive registered with its length and no digest", async () => {
    const probeBytes = new Uint8Array(readFileSync(mountProbe));
    const payload = new TextEncoder().encode("lazy-node-data");
    const dataArchive = zipSync({ "etc/lazy-runtime-data": payload });
    const temp = mkdtempSync(join(tmpdir(), "kandelo-lazy-rootfs-"));
    const dataArchivePath = join(temp, "data.zip");
    writeFileSync(dataArchivePath, dataArchive);

    const fs = KandeloImageFs.create();
    fs.registerLazyArchive({
      url: pathToFileURL(dataArchivePath).href,
      entries: parseZipCentralDirectory(dataArchive),
      mountPrefix: "/",
      integrity: { bytes: dataArchive.byteLength },
    });

    let stdout = "";
    const host = new NodeKernelHost({
      onStdout: (_pid, bytes) => {
        stdout += new TextDecoder().decode(bytes);
      },
    });

    try {
      await host.start({
        from: await fs.saveImage(),
        kernel: arrayBuffer(new Uint8Array(readFileSync(kernel!))),
      });
      expect(await (await host.spawn(arrayBuffer(probeBytes), [
        "mount_probe_test",
        "rootfs",
        "/etc/lazy-runtime-data",
      ])).exit).toBe(0);
      expect(stdout).toContain(`ROOTFS size=${payload.byteLength} read=${payload.byteLength}`);
    } finally {
      await host.destroy().catch(() => {});
      rmSync(temp, { recursive: true, force: true });
    }
  });

  // Host-side reads and writes of `/` must route THROUGH the kernel's rootfs
  // (the authority), not the base image bytes the host holds. The decisive proof is cross-authority:
  // a file the host writes must be visible to a live guest, and read back
  // through the overlay round-trips.
  it("routes host read/write of `/` through the overlay, visible to guests", async () => {
    const probeBytes = new Uint8Array(readFileSync(mountProbe));
    // A minimal eager `/` image (just the root dir); the file under test does
    // not exist in it, so a guest seeing it proves the host write reached the
    // authoritative overlay.
    const fs = KandeloImageFs.create();
    const image = await fs.saveImage();

    let stdout = "";
    const host = new NodeKernelHost({
      onStdout: (_pid, bytes) => {
        stdout += new TextDecoder().decode(bytes);
      },
    });

    try {
      await host.start({ from: image, kernel: arrayBuffer(new Uint8Array(readFileSync(kernel!))) });
      const payload = new TextEncoder().encode("host-written-body");
      await host.writeFileToVfs("/host-written", payload, 0o644);
      // Host read-back through the overlay round-trips the exact bytes.
      const readBack = await host.readFileFromVfs("/host-written");
      expect(readBack).not.toBeNull();
      expect(new TextDecoder().decode(readBack!)).toBe("host-written-body");
      // A guest reads the same path and sees the host's write via the overlay.
      expect(await (await host.spawn(arrayBuffer(probeBytes), [
        "mount_probe_test",
        "rootfs",
        "/host-written",
      ])).exit).toBe(0);
      expect(stdout).toContain(`ROOTFS size=${payload.byteLength}`);
    } finally {
      await host.destroy().catch(() => {});
    }
  });

  // Exec-target reads program bytes through the kernel's rootfs.
  // The decisive proof is an executable that exists ONLY in the overlay (planted
  // via the host write RPC), absent from the base image, so a successful
  // exec-resolve proves exec-target opened and read it from the kernel's
  // rootfs rather than from any host-side copy of the image.
  it("execs an overlay-only `/` binary the base image lacks", async () => {
    const probeBytes = new Uint8Array(readFileSync(mountProbe));
    const fs = KandeloImageFs.create();
    const image = await fs.saveImage();

    let stdout = "";
    const host = new NodeKernelHost({
      onStdout: (_pid, bytes) => {
        stdout += new TextDecoder().decode(bytes);
      },
    });

    try {
      await host.start({ from: image, kernel: arrayBuffer(new Uint8Array(readFileSync(kernel!))) });
      // Plant a real executable under `/` that the base image does not contain.
      await host.writeFileToVfs("/planted", probeBytes, 0o755);
      // Exec-resolve it by path from the overlay and run it (it reads itself).
      const { exit } = await host.spawn("/planted", [
        "planted",
        "rootfs",
        "/planted",
      ]);
      expect(await exit).toBe(0);
      expect(stdout).toContain(`ROOTFS size=${probeBytes.byteLength}`);
    } finally {
      await host.destroy().catch(() => {});
    }
  });
});
