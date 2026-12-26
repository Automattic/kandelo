import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";

const sha256 = (...parts: Uint8Array[]) =>
  parts.reduce((hash, part) => hash.update(part), createHash("sha256")).digest();

/**
 * Seal one generation of an older journal, as earlier releases left it on
 * disk. The format is `OverlayGenerationSeal` in
 * `crates/runtime-core/src/overlay_seal.rs`.
 */
export function sealGeneration(
  path: string, slot: `g${number}`, generation: number, image: Uint8Array,
  source?: { slot: "legacy" | `g${number}`; journalLength: number },
): void {
  const files = [`${path}.${slot}.journal`, `${path}.${slot}.index`].filter(existsSync).map((file) => readFileSync(file));
  const header = Buffer.alloc(source !== undefined ? 80 : files.length === 2 ? 64 : 56);
  header.write("KOGS");
  header.writeUInt32LE(source !== undefined ? 3 : files.length, 4);
  header.writeBigUInt64LE(BigInt(generation), 8);
  header.writeBigUInt64LE(BigInt(files[0]!.length), 16);
  header.set(sha256(image), 24);
  if (files.length === 2) header.writeBigUInt64LE(BigInt(files[1]!.length), 56);
  if (source !== undefined) {
    header.writeBigUInt64LE(BigInt(source.journalLength), 64);
    header.writeBigUInt64LE(source.slot === "legacy" ? 0n : BigInt(source.slot.slice(1)) + 1n, 72);
  }
  const chunk = 1024 * 1024;
  writeFileSync(`${path}.${slot}.seal`, Buffer.concat([header, sha256(header), ...files.flatMap((file) =>
    Array.from({ length: Math.ceil(file.length / chunk) }, (_, index) =>
      sha256(file.subarray(index * chunk, (index + 1) * chunk))))]));
}

/** Make both activation records name the seal of `slot` as it is now. */
export function nameSealAgain(path: string, slot: `g${number}`): void {
  const record = readFileSync(`${path}.activation0`);
  if (record.readBigUInt64LE(24) !== BigInt(slot.slice(1)) + 1n) throw new Error(`${slot} is not active`);
  record.set(sha256(readFileSync(`${path}.${slot}.seal`)), 64);
  record.set(sha256(record.subarray(0, 96)), 96);
  for (const copy of [0, 1]) writeFileSync(`${path}.activation${copy}`, record);
}
