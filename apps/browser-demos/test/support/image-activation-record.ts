import { createHash } from "node:crypto";

/**
 * What both control files of a saved computer hold while the kernel installs
 * its disk: a record that names the image, and no generation. The format is
 * `ActivationRecord::encode` in `crates/runtime-core/src/overlay_activation.rs`.
 *
 * WHY: an install replaces both records in one synchronous step, so a test
 * cannot stop a page between them. It puts the earlier record back instead.
 */
export function imageActivationRecord(imageSha256: Uint8Array): Buffer {
  const record = Buffer.alloc(128);
  record.write("KOGA", 0, "ascii");
  record.writeUInt32LE(1, 4);
  record.writeBigUInt64LE(1n, 8);
  record.set(imageSha256, 32);
  createHash("sha256").update(record.subarray(0, 96)).digest().copy(record, 96);
  return record;
}
