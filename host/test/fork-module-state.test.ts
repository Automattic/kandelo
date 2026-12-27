import { describe, expect, it } from "vitest";
import {
  decodeForkModuleStateDescriptor,
  decodeForkImportedGlobalBindings,
  decodeForkImportedTableBindings,
  encodeForkImportedGlobalBindings,
  encodeForkImportedTableBindings,
  computeForkModuleTemplateId,
  computeForkModuleTemplateIdSync,
  ForkImportedGlobalBindingKind,
  ForkImportedTableBindingKind,
  readForkModuleStateDescriptor,
  readForkImportedGlobals,
  readForkImportedTables,
} from "../src/fork-module-state";
import {
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F64,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64,
  WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE,
  WPK_FORK_IMPORTED_GLOBALS_FLAG_SHARED,
  WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE,
  WPK_FORK_IMPORTED_GLOBALS_MAGIC,
  WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE,
  WPK_FORK_IMPORTED_GLOBALS_SECTION,
  WPK_FORK_IMPORTED_GLOBALS_VERSION,
  WPK_FORK_IMPORTED_TABLES_HEADER_SIZE,
  WPK_FORK_IMPORTED_TABLES_MAGIC,
  WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE,
  WPK_FORK_IMPORTED_TABLES_SECTION,
  WPK_FORK_IMPORTED_TABLES_VERSION,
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

type TestImport = {
  module: string;
  name: string;
  kind: "function" | "global" | "table";
};

/**
 * A module whose import section declares `imports` in order (functions take
 * type 0 `() -> ()`, globals are immutable i32, tables are funcref) followed
 * by one custom section.
 */
function moduleWithImports(
  imports: readonly TestImport[],
  sectionName: string,
  descriptor: Uint8Array,
): WebAssembly.Module {
  const encoder = new TextEncoder();
  const vec = (bytes: number[]) => [...uleb128(bytes.length), ...bytes];
  const str = (value: string) => vec([...encoder.encode(value)]);
  const entries = imports.flatMap((imported) => [
    ...str(imported.module),
    ...str(imported.name),
    ...(imported.kind === "function"
      ? [0x00, 0x00]
      : imported.kind === "global"
        ? [0x03, 0x7f, 0x00]
        : [0x01, 0x70, 0x00, 0x00]),
  ]);
  const typeSection = [0x01, ...vec([0x01, 0x60, 0x00, 0x00])];
  const importSection = [0x02, ...vec([...uleb128(imports.length), ...entries])];
  const name = [...encoder.encode(sectionName)];
  const payload = [...uleb128(name.length), ...name, ...descriptor];
  return new WebAssembly.Module(new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    ...typeSection,
    ...importSection,
    0x00, ...uleb128(payload.length), ...payload,
  ]));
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

function importedGlobalsSection(
  records: ReadonlyArray<{
    module: string;
    name: string;
    ownerId: number;
    reservedWord?: number;
    typeCode: number;
    mutable?: boolean;
    shared?: boolean;
  }>,
): Uint8Array {
  const encoder = new TextEncoder();
  const encoded = records.map((record) => ({
    ...record,
    moduleBytes: encoder.encode(record.module),
    nameBytes: encoder.encode(record.name),
  }));
  const size = WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE
    + encoded.reduce(
      (sum, record) =>
        sum
        + WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE
        + record.moduleBytes.byteLength
        + record.nameBytes.byteLength,
      0,
    );
  const bytes = new Uint8Array(size);
  const view = new DataView(bytes.buffer);
  bytes.set(WPK_FORK_IMPORTED_GLOBALS_MAGIC, 0);
  view.setUint16(4, WPK_FORK_IMPORTED_GLOBALS_VERSION, true);
  view.setUint16(6, WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE, true);
  view.setUint32(8, encoded.length, true);
  let offset = WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE;
  for (const record of encoded) {
    const recordSize = WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE
      + record.moduleBytes.byteLength
      + record.nameBytes.byteLength;
    view.setUint32(offset, recordSize, true);
    view.setUint32(offset + 4, record.ownerId, true);
    view.setUint8(offset + 8, record.typeCode);
    view.setUint8(
      offset + 9,
      (record.mutable ? WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE : 0)
      | (record.shared ? WPK_FORK_IMPORTED_GLOBALS_FLAG_SHARED : 0),
    );
    view.setUint32(offset + 12, record.moduleBytes.byteLength, true);
    view.setUint32(offset + 16, record.nameBytes.byteLength, true);
    view.setUint32(offset + 20, record.reservedWord ?? 0, true);
    bytes.set(
      record.moduleBytes,
      offset + WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE,
    );
    bytes.set(
      record.nameBytes,
      offset
        + WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE
        + record.moduleBytes.byteLength,
    );
    offset += recordSize;
  }
  return bytes;
}

function importedTablesSection(
  records: ReadonlyArray<{
    module: string;
    name: string;
    ownerId: number;
    reservedWord?: number;
    typeCode: number;
    table64?: boolean;
  }>,
): Uint8Array {
  const encoder = new TextEncoder();
  const encoded = records.map((record) => ({
    ...record,
    moduleBytes: encoder.encode(record.module),
    nameBytes: encoder.encode(record.name),
  }));
  const size = WPK_FORK_IMPORTED_TABLES_HEADER_SIZE
    + encoded.reduce(
      (sum, record) =>
        sum
        + WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE
        + record.moduleBytes.byteLength
        + record.nameBytes.byteLength,
      0,
    );
  const bytes = new Uint8Array(size);
  const view = new DataView(bytes.buffer);
  bytes.set(WPK_FORK_IMPORTED_TABLES_MAGIC, 0);
  view.setUint16(4, WPK_FORK_IMPORTED_TABLES_VERSION, true);
  view.setUint16(6, WPK_FORK_IMPORTED_TABLES_HEADER_SIZE, true);
  view.setUint32(8, encoded.length, true);
  let offset = WPK_FORK_IMPORTED_TABLES_HEADER_SIZE;
  for (const record of encoded) {
    const recordSize = WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE
      + record.moduleBytes.byteLength
      + record.nameBytes.byteLength;
    view.setUint32(offset, recordSize, true);
    view.setUint32(offset + 4, record.ownerId, true);
    view.setUint8(offset + 8, record.typeCode);
    view.setUint8(offset + 9, record.table64 ? 1 : 0);
    view.setUint32(offset + 12, record.moduleBytes.byteLength, true);
    view.setUint32(offset + 16, record.nameBytes.byteLength, true);
    view.setUint32(offset + 20, record.reservedWord ?? 0, true);
    bytes.set(
      record.moduleBytes,
      offset + WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE,
    );
    bytes.set(
      record.nameBytes,
      offset
        + WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE
        + record.moduleBytes.byteLength,
    );
    offset += recordSize;
  }
  return bytes;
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

describe("fork imported-global ownership", () => {
  it("parses immutable and mutable pre-instantiation recipes exactly", () => {
    const descriptor = importedGlobalsSection([
      {
        module: "callbacks",
        name: "handler",
        ownerId: 2,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
      },
      {
        module: "env",
        name: "counter",
        ownerId: 7,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64,
        mutable: true,
        shared: true,
      },
    ]);
    // Ordinals come from the module's own import section, counted across
    // every import kind, in whatever order a later tool left them.
    expect(readForkImportedGlobals(moduleWithImports(
      [
        { module: "env", name: "counter", kind: "global" },
        { module: "env", name: "fork", kind: "function" },
        { module: "callbacks", name: "handler", kind: "global" },
      ],
      WPK_FORK_IMPORTED_GLOBALS_SECTION,
      descriptor,
    ))).toEqual([
      {
        module: "callbacks",
        name: "handler",
        importOrdinal: 2,
        ownerId: 2,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
        mutable: false,
        shared: false,
      },
      {
        module: "env",
        name: "counter",
        importOrdinal: 0,
        ownerId: 7,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64,
        mutable: true,
        shared: true,
      },
    ]);
  });

  it("rejects format 1 ordinals and records without a matching import", () => {
    const record = {
      module: "env",
      name: "value",
      ownerId: 1,
      typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
    };
    const valueImport = { module: "env", name: "value", kind: "global" } as const;
    expect(() => readForkImportedGlobals(moduleWithImports(
      [valueImport],
      WPK_FORK_IMPORTED_GLOBALS_SECTION,
      importedGlobalsSection([{ ...record, reservedWord: 1 }]),
    ))).toThrow("reserved import word is nonzero");
    expect(() => readForkImportedGlobals(moduleWithImports(
      [{ module: "env", name: "value", kind: "table" }],
      WPK_FORK_IMPORTED_GLOBALS_SECTION,
      importedGlobalsSection([record]),
    ))).toThrow("which the module does not import");
    expect(() => readForkImportedGlobals(moduleWithImports(
      [valueImport, valueImport],
      WPK_FORK_IMPORTED_GLOBALS_SECTION,
      importedGlobalsSection([record]),
    ))).toThrow("records cover 1 of 2 global imports named env.value");
  });

  it("preserves repeated bindings but rejects ambiguous owners and trailing bytes", () => {
    const duplicate = importedGlobalsSection([
      {
        module: "env",
        name: "value",
        ownerId: 1,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
      },
      {
        module: "env",
        name: "value",
        ownerId: 2,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
      },
    ]);
    const valueImport = { module: "env", name: "value", kind: "global" } as const;
    expect(readForkImportedGlobals(moduleWithImports(
      [valueImport, { module: "env", name: "fork", kind: "function" }, valueImport],
      WPK_FORK_IMPORTED_GLOBALS_SECTION,
      duplicate,
    )).map(({ ownerId, importOrdinal }) => [ownerId, importOrdinal])).toEqual([
      [1, 0],
      [2, 2],
    ]);

    const duplicateOwner = importedGlobalsSection([
      {
        module: "env",
        name: "first",
        ownerId: 1,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
      },
      {
        module: "env",
        name: "second",
        ownerId: 1,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
      },
    ]);
    expect(() => readForkImportedGlobals(
      moduleWithCustomSections(WPK_FORK_IMPORTED_GLOBALS_SECTION, duplicateOwner),
    )).toThrow("duplicates owner 1");

    const trailing = new Uint8Array(duplicate.byteLength + 1);
    trailing.set(importedGlobalsSection([]));
    expect(() => readForkImportedGlobals(
      moduleWithCustomSections(WPK_FORK_IMPORTED_GLOBALS_SECTION, trailing),
    )).toThrow("trailing bytes");
  });
});

describe("fork imported-table ownership", () => {
  it("resolves import ordinals by name and parses reference classes and table64 flags", () => {
    const descriptor = importedTablesSection([
      {
        module: "env",
        name: "dispatch",
        ownerId: 3,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
      },
      {
        module: "shared",
        name: "objects",
        ownerId: 8,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
        table64: true,
      },
    ]);
    // A global import with the same module and name is a different identity.
    expect(readForkImportedTables(moduleWithImports(
      [
        { module: "env", name: "fork", kind: "function" },
        { module: "env", name: "dispatch", kind: "global" },
        { module: "env", name: "dispatch", kind: "table" },
        { module: "shared", name: "objects", kind: "table" },
      ],
      WPK_FORK_IMPORTED_TABLES_SECTION,
      descriptor,
    ))).toEqual([
      {
        module: "env",
        name: "dispatch",
        importOrdinal: 2,
        ownerId: 3,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
        table64: false,
      },
      {
        module: "shared",
        name: "objects",
        importOrdinal: 3,
        ownerId: 8,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
        table64: true,
      },
    ]);
  });

  it("rejects format 1 ordinals, duplicate owners, and non-reference elements", () => {
    expect(() => readForkImportedTables(moduleWithImports(
      [{ module: "env", name: "a", kind: "table" }],
      WPK_FORK_IMPORTED_TABLES_SECTION,
      importedTablesSection([
        {
          module: "env",
          name: "a",
          reservedWord: 1,
          ownerId: 1,
          typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
        },
      ]),
    ))).toThrow("reserved import word is nonzero");
    expect(() => readForkImportedTables(moduleWithCustomSections(
      WPK_FORK_IMPORTED_TABLES_SECTION,
      importedTablesSection([
        {
          module: "env",
          name: "a",
          ownerId: 1,
          typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
        },
        {
          module: "env",
          name: "b",
          ownerId: 1,
          typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
        },
      ]),
    ))).toThrow("duplicates owner 1");
    expect(() => readForkImportedTables(moduleWithCustomSections(
      WPK_FORK_IMPORTED_TABLES_SECTION,
      importedTablesSection([{
        module: "env",
        name: "bad",
        ownerId: 1,
        typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
      }]),
    ))).toThrow("unknown element type");
  });
});


describe("fork imported-global binding manifest", () => {
  const bindings = [
    {
      consumerActivation: 1,
      consumerOwner: 1,
      sourceActivation: 0,
      sourceOwner: 0,
      reserved: 0,
      recipeId: 0,
      rawBits: 0x7ff8_0000_0000_0042n,
      kind: ForkImportedGlobalBindingKind.RawNumber,
      mutable: false,
      shared: false,
      typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F64,
    },
    {
      consumerActivation: 1,
      consumerOwner: 2,
      sourceActivation: 0,
      sourceOwner: 0,
      reserved: 0,
      recipeId: 0,
      rawBits: 0xffff_ffff_ffff_fffen,
      kind: ForkImportedGlobalBindingKind.RawBigInt,
      mutable: false,
      shared: false,
      typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64,
    },
    {
      consumerActivation: 2,
      consumerOwner: 1,
      sourceActivation: 0,
      sourceOwner: 0,
      reserved: 0,
      recipeId: 17,
      rawBits: 0n,
      kind: ForkImportedGlobalBindingKind.RawReference,
      mutable: false,
      shared: false,
      typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
    },
    {
      consumerActivation: 2,
      consumerOwner: 2,
      sourceActivation: 7,
      sourceOwner: 4,
      reserved: 0,
      recipeId: 0,
      rawBits: 0n,
      kind: ForkImportedGlobalBindingKind.ActivationGlobal,
      mutable: true,
      shared: false,
      typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
    },
    {
      consumerActivation: 3,
      consumerOwner: 1,
      sourceActivation: 0,
      sourceOwner: 0,
      reserved: 0,
      recipeId: 0,
      rawBits: 0n,
      kind: ForkImportedGlobalBindingKind.BaseImport,
      mutable: true,
      shared: true,
      typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
    },
  ] as const;

  it("round-trips every deterministic provider kind with exact scalar bits", () => {
    expect(decodeForkImportedGlobalBindings(
      encodeForkImportedGlobalBindings(bindings),
    )).toEqual(bindings);
  });

  it("rejects duplicate declarations, inconsistent owners, and reserved bytes", () => {
    expect(() => encodeForkImportedGlobalBindings([
      bindings[0],
      bindings[0],
    ])).toThrow("unique and strictly ordered");
    expect(() => encodeForkImportedGlobalBindings([{
      ...bindings[3],
      sourceOwner: 0,
    }])).toThrow("activation-global binding fields are inconsistent");

    const wire = encodeForkImportedGlobalBindings(bindings);
    wire[24 + 35] = 1;
    expect(() => decodeForkImportedGlobalBindings(wire))
      .toThrow("reserved fields are nonzero");
  });
});

describe("fork imported-table binding manifest", () => {
  const bindings = [
    {
      consumerActivation: 1,
      consumerOwner: 2,
      sourceActivation: 4,
      sourceOwner: 3,
      reserved: 0,
      kind: ForkImportedTableBindingKind.ActivationTable,
    },
    {
      consumerActivation: 7,
      consumerOwner: 1,
      sourceActivation: 0,
      sourceOwner: 0,
      reserved: 0,
      kind: ForkImportedTableBindingKind.BaseImport,
    },
  ] as const;

  it("round-trips activation and base-import table identities", () => {
    expect(decodeForkImportedTableBindings(
      encodeForkImportedTableBindings(bindings),
    )).toEqual(bindings);
  });

  it("rejects duplicate consumers, inconsistent owners, and reserved bytes", () => {
    expect(() => encodeForkImportedTableBindings([
      bindings[0],
      bindings[0],
    ])).toThrow("unique and strictly ordered");
    expect(() => encodeForkImportedTableBindings([{
      ...bindings[0],
      sourceOwner: 0,
    }])).toThrow("activation-table binding fields are inconsistent");
    expect(() => encodeForkImportedTableBindings([{
      ...bindings[1],
      sourceActivation: 1,
    }])).toThrow("base-import binding fields are inconsistent");

    const wire = encodeForkImportedTableBindings(bindings);
    wire[24 + 21] = 1;
    expect(() => decodeForkImportedTableBindings(wire))
      .toThrow("reserved fields are nonzero");
  });
});
