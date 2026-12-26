/** The most one positioned read of an image returns. */
export const MAX_IMAGE_READ_BYTES = 64 * 1024;

export function sha256Words(identitySha256: string): readonly number[] {
  if (!/^[0-9a-f]{64}$/.test(identitySha256)) throw new Error("An image identity must be a SHA-256 digest");
  const bytes = new Uint8Array(32);
  for (let index = 0; index < bytes.length; index++) {
    bytes[index] = Number.parseInt(identitySha256.slice(index * 2, index * 2 + 2), 16);
  }
  const view = new DataView(bytes.buffer);
  return Array.from({ length: 8 }, (_, index) => view.getUint32(index * 4, true));
}

/** What an image must be, for the kernel to check before it loads one. */
export interface ImageIntegrity {
  length: number;
  imageSha256: string;
}

export function isImageIntegrity(value: unknown): value is ImageIntegrity {
  if (typeof value !== "object" || value === null) return false;
  const { length, imageSha256 } = value as Partial<ImageIntegrity>;
  return Number.isSafeInteger(length) && length! > 0
    && typeof imageSha256 === "string" && /^[0-9a-f]{64}$/.test(imageSha256);
}
