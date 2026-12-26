/** One call of the image module's `sm_image_policy`: its bytes, or a negated errno. */
export type ImagePolicyCall = (operation: number, input: Uint8Array) => Uint8Array | number;

export interface StorageHasher {
  reset(): void;
  update(bytes: Uint8Array): void;
  finish(): Uint8Array;
}

const STATE_BYTES = 112;
const STORAGE_DIGEST_CHUNK_BYTES = 60 * 1024;

/** SHA-256 in pieces. The state is the module's, and passes through here between calls. */
export function createStorageHasher(call: ImagePolicyCall): StorageHasher {
  const invoke = (operation: number, bytes: Uint8Array, count: number): Uint8Array => {
    const result = call(operation, bytes);
    if (typeof result === "number") {
      if (Number.isInteger(result) && result < 0) throw Object.assign(new Error("Native storage digest refused its request"), { errno: -result });
      throw new Error("Native storage digest returned no bytes");
    }
    if (result.length !== count) throw new Error("Native storage digest returned invalid transport geometry");
    return result;
  };
  const input = new Uint8Array(STATE_BYTES + STORAGE_DIGEST_CHUNK_BYTES);
  const initial = invoke(6, Uint8Array.of(0), STATE_BYTES);
  input.set(initial);
  let finished = false;
  return Object.freeze({
    reset: () => { input.set(initial); finished = false; },
    update: (bytes: Uint8Array) => {
      if (finished) throw new Error("Storage digest is already finished");
      for (let offset = 0; offset < bytes.length; offset += STORAGE_DIGEST_CHUNK_BYTES) {
        const part = bytes.subarray(offset, Math.min(bytes.length, offset + STORAGE_DIGEST_CHUNK_BYTES));
        input.set(part, STATE_BYTES);
        input.set(invoke(7, input.subarray(0, STATE_BYTES + part.length), STATE_BYTES));
      }
    },
    finish: () => {
      if (finished) throw new Error("Storage digest is already finished");
      finished = true;
      return invoke(8, input.subarray(0, STATE_BYTES), 32);
    },
  });
}
