import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { findRepoRoot, resolveBinary } from "../../src/shared/binary-resolver";
import { maybeDecompressImage } from "../../src/vfs/vfs-image-transport";

export function readSavedShellPrograms(defaultGuest: string) {
  const kernel = readFileSync(process.env.KANDELO_KIFS_BENCH_KERNEL ?? resolveBinary("kernel.wasm"));
  const guest = readFileSync(process.env.KANDELO_KIFS_BENCH_GUEST ?? defaultGuest);
  const digest = (bytes: Buffer) => createHash("sha256").update(bytes).digest("hex");
  const digests = { kernelSha256: digest(kernel), guestSha256: digest(guest) };
  const expected = process.env.KANDELO_KIFS_KERNEL_SHA256;
  if (expected && digests.kernelSha256 !== expected) {
    throw new Error(`Selected kernel ${digests.kernelSha256} differs from benchmark kernel ${expected}`);
  }
  return { kernel, guest, digests };
}

function readPartialShell() {
  const partial = process.env.KANDELO_KIFS_BENCH_PARTIAL ?? join(findRepoRoot(), "local-binaries", "partial");
  const manifest = JSON.parse(readFileSync(join(partial, "partial.json"), "utf8"));
  if (manifest.image !== "shell" ||
      !["shell-partial.kandelo-disk", "shell-partial.vfs.zst"].includes(manifest.file)) {
    throw new Error("Build the partial shell with ./run.sh partial shell bash coreutils git");
  }
  const source = readFileSync(join(partial, manifest.file));
  const digest = createHash("sha256").update(source).digest();
  if (digest.toString("hex") !== manifest.sha256) throw new Error("Partial shell digest mismatch");
  const raw = maybeDecompressImage(source);
  return { raw, digest };
}

/** The exact local package artifact, decoded, as an image file. */
export function stagePartialShell(directory: string) {
  const { raw, digest } = readPartialShell();
  const path = join(directory, "shell.kifs");
  writeFileSync(path, raw);
  return { path, source: digest.toString("hex") };
}

export function shellWorkloadCount(): number | undefined {
  const value = process.env.KANDELO_KIFS_SHELL_ENTRIES;
  if (value === undefined) return undefined;
  const count = Number(value);
  if (!Number.isSafeInteger(count) || count < 1 || count > 1000000) throw new Error("Invalid shell workload count");
  return count;
}
