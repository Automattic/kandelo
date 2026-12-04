#!/usr/bin/env node
// Refresh the built-in Linux images for the exact SDK version in host/package.json.
import { createHash } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";

const manifest = JSON.parse(await readFile(new URL("../host/package.json", import.meta.url), "utf8"));
const version = manifest.dependencies?.unkernel;
if (!/^\d+\.\d+\.\d+-[0-9]+-[a-f0-9]+$/.test(version)) {
  throw new Error("host/package.json must pin an exact unkernel release");
}
const catalogUrl = new URL("../host/src/linux/distros.json", import.meta.url);
const release = "https://github.com/pithings/unkernel/releases/download/v" + version + "/";
if (process.argv[2] === "--check") {
  const catalog = JSON.parse(await readFile(catalogUrl, "utf8"));
  if (catalog.unkernelVersion !== version ||
      !Number.isSafeInteger(catalog.unkernelWasm?.size) || catalog.unkernelWasm.size <= 0 ||
      !/^[a-f0-9]{64}$/.test(catalog.unkernelWasm.sha256) ||
      catalog.distros.some(({ image }) => !image.startsWith(release))) {
    throw new Error("Linux distro catalog needs updating for unkernel " + version);
  }
} else {
  const memoryMiB = { alpine: 512, debian: 512 };
  const response = await fetch(release + "distros.json");
  if (!response.ok) throw new Error("upstream distro index returned HTTP " + response.status);
  const index = await response.json();
  const distros = Object.entries(memoryMiB).map(([name, memoryMiB]) => {
    const distro = index.distros.find((entry) => entry.name === name);
    if (!distro || distro.file !== name + ".erofs" || !Number.isSafeInteger(distro.size) ||
        distro.size <= 0 || !/^[a-f0-9]{64}$/.test(distro.sha256)) {
      throw new Error("invalid upstream index entry for " + name);
    }
    return {
      name,
      image: new URL(distro.file, release).href,
      size: distro.size,
      sha256: distro.sha256,
      memoryMiB,
    };
  });
  const wasmResponse = await fetch(release + "unkernel.wasm");
  if (!wasmResponse.ok) throw new Error("upstream Unkernel WASM returned HTTP " + wasmResponse.status);
  const wasm = Buffer.from(await wasmResponse.arrayBuffer());
  const unkernelWasm = { size: wasm.length, sha256: createHash("sha256").update(wasm).digest("hex") };
  await writeFile(catalogUrl, JSON.stringify({ unkernelVersion: version, unkernelWasm, distros }, null, 2) + "\n");
}
