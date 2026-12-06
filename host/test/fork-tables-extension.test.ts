import { describe, expect, it } from "vitest";
import {
  describeWasmForkArtifactContractFailures,
  readWasmFunctionImports,
  readWasmImportDescriptors,
} from "../src/constants";
import { describeProgramExtensionFailures } from "../src/program-extensions";
import {
  FORK_TABLES_GC_TRANSIT_GET,
  FORK_TABLES_GC_TRANSIT_SET,
  FORK_TABLES_MODULE,
  FORK_TABLES_RESUME_PEEK,
  FORK_TABLES_RESUME_TABLE_EXPORT,
} from "../src/generated/program-extensions";

// The dev shell's WABT cannot parse `anyref`, so these small modules are
// encoded directly.
const I32 = 0x7f;
const ANYREF = 0x6e;
const EXTERNREF = 0x6f;
const FUNCREF = 0x70;

type FunctionImport = { module: string; name: string; params: number[]; results: number[] };
type TableImport = { module: string; name: string; element: number };
type Table = { element: number; minimum: number; maximum?: number; exportName?: string };

const text = new TextEncoder();
const leb = (value: number): number[] => {
  const out: number[] = [];
  do {
    let byte = value & 0x7f;
    value >>>= 7;
    if (value) byte |= 0x80;
    out.push(byte);
  } while (value);
  return out;
};
const name = (value: string) => [...leb(text.encode(value).length), ...text.encode(value)];
const vector = (items: number[][]) => [...leb(items.length), ...items.flat()];
const section = (id: number, payload: number[]) => [id, ...leb(payload.length), ...payload];
const limits = (minimum: number, maximum?: number) =>
  maximum === undefined ? [0, ...leb(minimum)] : [1, ...leb(minimum), ...leb(maximum)];

function encode(
  functions: FunctionImport[],
  tableImports: TableImport[] = [],
  tables: Table[] = [],
): ArrayBuffer {
  const types = functions.map(({ params, results }) =>
    [0x60, ...vector(params.map((type) => [type])), ...vector(results.map((type) => [type]))]);
  const imports = [
    ...functions.map(({ module, name: field }, index) =>
      [...name(module), ...name(field), 0, ...leb(index)]),
    ...tableImports.map(({ module, name: field, element }) =>
      [...name(module), ...name(field), 1, element, ...limits(1)]),
  ];
  const exports = tables.flatMap((table, index) => table.exportName === undefined
    ? []
    : [[...name(table.exportName), 1, ...leb(tableImports.length + index)]]);
  const bytes = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    ...section(1, vector(types)),
    ...section(2, vector(imports)),
    ...section(4, vector(tables.map(({ element, minimum, maximum }) =>
      [element, ...limits(minimum, maximum)]))),
    ...section(5, vector([limits(1)])),
    ...section(7, vector(exports)),
  ];
  return Uint8Array.from(bytes).buffer;
}

const forkTables = (overrides: Partial<Record<string, Partial<FunctionImport>>> = {}) =>
  [
    { module: FORK_TABLES_MODULE, name: FORK_TABLES_RESUME_PEEK, params: [I32], results: [I32] },
    { module: FORK_TABLES_MODULE, name: FORK_TABLES_GC_TRANSIT_GET, params: [I32], results: [ANYREF] },
    { module: FORK_TABLES_MODULE, name: FORK_TABLES_GC_TRANSIT_SET, params: [I32, ANYREF], results: [] },
  ].map((entry) => ({ ...entry, ...overrides[entry.name] }));

const functionTable: Table = { element: FUNCREF, minimum: 4 };
const resumeTable: Table = { element: FUNCREF, minimum: 1, exportName: FORK_TABLES_RESUME_TABLE_EXPORT };

function extensionFailures(bytes: ArrayBuffer, supported?: ReadonlySet<string>): string[] {
  return describeProgramExtensionFailures(
    readWasmImportDescriptors(bytes),
    readWasmFunctionImports(bytes),
    [4],
    supported,
  );
}

const exportFailure = `requires one exported 32-bit funcref table ${FORK_TABLES_RESUME_TABLE_EXPORT}`;

describe("kandelo.fork-tables.v1 admission", () => {
  it("admits a module that owns its resume table and imports no table", () => {
    const bytes = encode(forkTables(), [], [functionTable, resumeTable]);
    expect(readWasmImportDescriptors(bytes).some(({ kind }) => kind === "table")).toBe(false);
    expect(extensionFailures(bytes)).toEqual([]);
    expect(describeWasmForkArtifactContractFailures(bytes).join("\n")).not.toContain(exportFailure);
    // The module is valid Wasm, and its own function table is index 0.
    const module = new WebAssembly.Module(bytes);
    expect(WebAssembly.Module.imports(module).every(({ kind }) => kind === "function")).toBe(true);
  });

  it("is refused by a host without the extension", () => {
    const bytes = encode(forkTables(), [], [functionTable, resumeTable]);
    expect(extensionFailures(bytes, new Set())).toContain(
      `unsupported required program extension ${FORK_TABLES_MODULE}.${FORK_TABLES_RESUME_PEEK}`,
    );
  });

  it("keeps admitting ABI-56 modules that import the env tables, without the extension", () => {
    const bytes = encode(
      [{ module: "env", name: "__wpk_fork_resume_peek", params: [I32], results: [I32] }],
      [
        { module: "env", name: "__wpk_fork_ref_gc_transit", element: ANYREF },
        { module: "env", name: "__wpk_fork_resume_table", element: FUNCREF },
      ],
      [functionTable],
    );
    expect(extensionFailures(bytes, new Set())).toEqual([]);
    expect(extensionFailures(bytes)).toEqual([]);
  });

  it("refuses a peek without a growable exported funcref table", () => {
    for (const tables of [
      [functionTable],
      [functionTable, { ...resumeTable, maximum: 8 }],
      [functionTable, { ...resumeTable, element: EXTERNREF }],
    ]) {
      const bytes = encode(forkTables(), [], tables);
      expect(describeWasmForkArtifactContractFailures(bytes).join("\n")).toContain(exportFailure);
    }
  });

  it("refuses mixed forms, unknown names and wrong signatures", () => {
    const mixed = encode(
      forkTables(),
      [{ module: "env", name: "__wpk_fork_resume_table", element: FUNCREF }],
      [functionTable, resumeTable],
    );
    expect(extensionFailures(mixed).join("\n")).toContain("mixes ABI-56 fork table imports");

    for (const overrides of [
      { [FORK_TABLES_GC_TRANSIT_GET]: { results: [EXTERNREF] } },
      { [FORK_TABLES_GC_TRANSIT_SET]: { params: [I32, I32] } },
      { [FORK_TABLES_RESUME_PEEK]: { params: [0x7e] } },
      { [FORK_TABLES_RESUME_PEEK]: { name: "__kandelo_fork_unknown_v1" } },
      { [FORK_TABLES_RESUME_PEEK]: { module: "kandelo.fork-tables.v2" } },
      { [FORK_TABLES_RESUME_PEEK]: { module: "env" } },
    ]) {
      const bytes = encode(forkTables(overrides), [], [functionTable, resumeTable]);
      expect(extensionFailures(bytes), JSON.stringify(overrides)).not.toEqual([]);
    }
  });
});
