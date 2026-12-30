import { describe, expect, it } from "vitest";
import {
  decodeForkModuleStateDescriptor,
  computeForkModuleTemplateId,
  computeForkModuleTemplateIdSync,
  readForkModuleStateDescriptor,
} from "../src/program/fork-module-state";
import {
  WPK_FORK_MODULE_STATE_ARENA_VERSION,
  WPK_FORK_MODULE_STATE_DESCRIPTOR_SIZE as FORK_MODULE_STATE_DESCRIPTOR_SIZE,
  WPK_FORK_MODULE_STATE_FORMAT_MAGIC,
  WPK_FORK_MODULE_STATE_FORMAT_SECTION as FORK_MODULE_STATE_SECTION,
  WPK_FORK_MODULE_STATE_FORMAT_VERSION as FORK_MODULE_STATE_DESCRIPTOR_VERSION,
  WPK_FORK_MODULE_STATE_RECORD_ALIGNMENT,
  WPK_FORK_MODULE_STATE_RECORD_VERSION,
  WPK_FORK_MODULE_STATE_REQUIRED_FLAGS as FORK_MODULE_STATE_REQUIRED_FLAGS,
  WPK_FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET as FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET,
} from "../src/generated/abi";

/** The section as wasm-fork-instrument writes it. */
function encodeForkModuleStateDescriptor(ptrWidth: 4 | 8): Uint8Array {
  const bytes = new Uint8Array(FORK_MODULE_STATE_DESCRIPTOR_SIZE);
  const view = new DataView(bytes.buffer);
  bytes.set(WPK_FORK_MODULE_STATE_FORMAT_MAGIC, 0);
  view.setUint16(4, FORK_MODULE_STATE_DESCRIPTOR_VERSION, true);
  view.setUint16(6, FORK_MODULE_STATE_DESCRIPTOR_SIZE, true);
  view.setUint8(8, ptrWidth);
  view.setUint8(9, WPK_FORK_MODULE_STATE_RECORD_ALIGNMENT);
  view.setUint16(10, FORK_MODULE_STATE_REQUIRED_FLAGS, true);
  view.setUint16(12, WPK_FORK_MODULE_STATE_ARENA_VERSION, true);
  view.setUint16(14, WPK_FORK_MODULE_STATE_RECORD_VERSION, true);
  view.setUint32(16, FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET, true);
  return bytes;
}

function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

describe("fork module template identity", () => {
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

function uleb128(value: number): number[] {
  const bytes: number[] = [];
  do {
    let byte = value & 0x7f;
    value >>>= 7;
    if (value !== 0) byte |= 0x80;
    bytes.push(byte);
  } while (value !== 0);
  return bytes;
}

function moduleWithDescriptors(...descriptors: Uint8Array[]): WebAssembly.Module {
  return moduleWithCustomSections(FORK_MODULE_STATE_SECTION, ...descriptors);
}

function moduleWithCustomSections(
  sectionName: string,
  ...descriptors: Uint8Array[]
): WebAssembly.Module {
  const name = [...new TextEncoder().encode(sectionName)];
  const sections = descriptors.flatMap((descriptor) => {
    const payload = [...uleb128(name.length), ...name, ...descriptor];
    return [0, ...uleb128(payload.length), ...payload];
  });
  return new WebAssembly.Module(new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    ...sections,
  ]));
}

describe("fork module-state descriptor", () => {
  it.each([4, 8] as const)(
    "round-trips the exact wasm%s descriptor and custom section",
    (ptrWidth) => {
      const bytes = encodeForkModuleStateDescriptor(ptrWidth);
      expect(bytes).toHaveLength(FORK_MODULE_STATE_DESCRIPTOR_SIZE);
      expect(decodeForkModuleStateDescriptor(bytes)).toEqual({
        version: FORK_MODULE_STATE_DESCRIPTOR_VERSION,
        ptrWidth,
        alignment: 8,
        flags: FORK_MODULE_STATE_REQUIRED_FLAGS,
        arenaVersion: 1,
        recordVersion: 1,
        rootPointerWordOffset: FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET,
      });
      expect(readForkModuleStateDescriptor(moduleWithDescriptors(bytes))).toEqual(
        decodeForkModuleStateDescriptor(bytes),
      );
    },
  );

  it("rejects duplicate, unknown, and noncanonical descriptors", () => {
    const exact = encodeForkModuleStateDescriptor(4);
    expect(() => readForkModuleStateDescriptor(
      moduleWithDescriptors(exact, exact),
    )).toThrow("expected one kandelo.wpk_fork.module_state section, found 2");

    const unknownFlags = exact.slice();
    new DataView(unknownFlags.buffer).setUint16(
      10,
      FORK_MODULE_STATE_REQUIRED_FLAGS | 0x8000,
      true,
    );
    expect(() => decodeForkModuleStateDescriptor(unknownFlags))
      .toThrow("unknown module-state descriptor flags");

    const wrongRootWord = exact.slice();
    new DataView(wrongRootWord.buffer).setUint32(16, 2, true);
    expect(() => decodeForkModuleStateDescriptor(wrongRootWord))
      .toThrow("unsupported module-state root-pointer word offset 2");

    const reserved = exact.slice();
    new DataView(reserved.buffer).setUint32(20, 1, true);
    expect(() => decodeForkModuleStateDescriptor(reserved))
      .toThrow("reserved field is nonzero");
  });
});
