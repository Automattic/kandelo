import { describe, expect, it } from "vitest";
import {
  decodeProgramText,
  isProgramBytes,
  isSharedProgramBytes,
  privateProgramBytes,
} from "../src/program-bytes";

describe("program bytes", () => {
  it("copies a shared image only for APIs that refuse shared memory", () => {
    const shared = new SharedArrayBuffer(4);
    new Uint8Array(shared).set([1, 2, 3, 4]);
    const copied = privateProgramBytes(shared);
    expect(copied).toBeInstanceOf(ArrayBuffer);
    expect(new Uint8Array(copied)).toEqual(new Uint8Array([1, 2, 3, 4]));

    const owned = new Uint8Array([5]).buffer;
    expect(privateProgramBytes(owned)).toBe(owned);
    expect(isSharedProgramBytes(shared)).toBe(true);
    expect(isSharedProgramBytes(owned)).toBe(false);
    expect(isProgramBytes(shared) && isProgramBytes(owned)).toBe(true);
    expect(isProgramBytes(new Uint8Array(1))).toBe(false);
  });

  it("decodes names that lie in a shared image", () => {
    const shared = new SharedArrayBuffer(5);
    new Uint8Array(shared).set(new TextEncoder().encode("hello"));
    // A decoder that refuses shared views, as browsers' TextDecoder does.
    const decoder = {
      decode(view: Uint8Array) {
        if (view.buffer instanceof SharedArrayBuffer) throw new TypeError("shared view");
        return new TextDecoder().decode(view);
      },
    } as TextDecoder;
    expect(decodeProgramText(decoder, new Uint8Array(shared, 1, 3))).toBe("ell");
  });
});
