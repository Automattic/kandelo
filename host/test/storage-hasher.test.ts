import { createHash } from "node:crypto";
import { expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { ERRNO } from "../src/generated/abi";
import { createStorageHasher, type ImagePolicyCall } from "../src/vfs/storage-hasher";

const images = KandeloImageFs.create();
const policy: ImagePolicyCall = (operation, input) => images.imagePolicyCall(operation, input);

it("digests like another SHA-256, in bounded pieces", () => {
  let largest = 0;
  const hash = createStorageHasher((operation, input) => {
    largest = Math.max(largest, input.length);
    return policy(operation, input);
  });
  const bytes = Uint8Array.from({ length: 1024 * 1024 + 131 }, (_, index) => index % 251);
  for (const length of [0, 1, 55, 56, 63, 64, 65, 119, 120, bytes.length]) {
    for (const size of [13, 4096, 65536, bytes.length]) {
      hash.reset();
      for (let offset = 0; offset < length; offset += size) hash.update(bytes.subarray(offset, Math.min(length, offset + size)));
      expect(Buffer.from(hash.finish())).toEqual(createHash("sha256").update(bytes.subarray(0, length)).digest());
      expect(() => hash.finish()).toThrow("already finished");
      expect(() => hash.update(Uint8Array.of(1))).toThrow("already finished");
    }
  }
  expect(largest).toBe(60 * 1024 + 112);
});

it("reports the module's errno", () => {
  const hash = createStorageHasher((operation, input) => operation === 7 ? -ERRNO.EINVAL : policy(operation, input));
  expect(() => hash.update(Uint8Array.of(1))).toThrow(expect.objectContaining({ errno: ERRNO.EINVAL }));
});
