import { describe, expect, it } from "vitest";
import { computeForkModuleTemplateId, computeForkModuleTemplateIdSync } from "../src/program/module-identity";

function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

describe("the identity of a module", () => {
  it("matches the published SHA-256 empty and abc vectors synchronously", () => {
    expect(hex(computeForkModuleTemplateIdSync(new Uint8Array())))
      .toBe("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    expect(hex(computeForkModuleTemplateIdSync(new TextEncoder().encode("abc"))))
      .toBe("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
  });

  it("matches WebCrypto for sliced inputs spanning several blocks", async () => {
    const storage = new Uint8Array(271);
    for (let index = 0; index < storage.length; index++) {
      storage[index] = (index * 73 + 19) & 0xff;
    }
    const source = storage.subarray(7, 264);
    expect(computeForkModuleTemplateIdSync(source))
      .toEqual(await computeForkModuleTemplateId(source));
  });
});
