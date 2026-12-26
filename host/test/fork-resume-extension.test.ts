import { describe, expect, it } from "vitest";
import { readWasmFunctionImports, readWasmImportDescriptors } from "../src/constants";
import { readForkInstrumentCapabilityClaim } from "../src/dylink";
import { describeProgramExtensionFailures, resumesContinuationsAlone } from "../src/program-extensions";
import {
  WPK_FORK_CAP_ACTIVATION_STATE_SAFE,
  WPK_FORK_CAP_ON_DEMAND_RESUME,
  WPK_FORK_CAPABILITIES_SECTION,
  WPK_FORK_CAPABILITIES_VERSION,
} from "../src/generated/abi";
import {
  CONTINUATION_LIBRARY_FUNCTIONS,
  CONTINUATION_LIBRARY_KIND,
  CONTINUATION_LIBRARY_MODULE,
  CONTINUATION_RESUME2_FUNCTIONS,
  CONTINUATION_RESUME2_MODULE,
  CONTINUATION_RESUME3_FUNCTIONS,
  CONTINUATION_RESUME3_MODULE,
  CONTINUATION_RESUME_FUNCTIONS,
  CONTINUATION_RESUME_MODULE,
  FORK_RESUME_CONTINUATION_SITES,
  FORK_RESUME_FRAME_COMMIT,
  FORK_RESUME_FRAME_RESERVE,
  FORK_RESUME_MODULE,
  FORK_TABLES_MODULE,
  FORK_TABLES_RESUME_PEEK,
  RESUME_MAP_DECLARATION,
  RESUME_MAP_MODULE,
} from "../src/generated/program-extensions";

const I32 = 0x7f;
const I64 = 0x7e;

type FunctionImport = { module: string; name: string; params: number[]; results: number[] };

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

function encode(
  functions: FunctionImport[],
  options: { capability?: number; memory64?: boolean } = {},
): ArrayBuffer {
  const types = functions.map(({ params, results }) =>
    [0x60, ...vector(params.map((type) => [type])), ...vector(results.map((type) => [type]))]);
  const imports = functions.map(({ module, name: field }, index) =>
    [...name(module), ...name(field), 0, ...leb(index)]);
  const custom = options.capability === undefined
    ? []
    : section(0, [
        ...name(WPK_FORK_CAPABILITIES_SECTION),
        WPK_FORK_CAPABILITIES_VERSION,
        options.capability,
      ]);
  const bytes = [
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    ...section(1, vector(types)),
    ...section(2, vector(imports)),
    ...section(5, vector([options.memory64 ? [0x04, 1] : [0x00, 1]])),
    ...custom,
  ];
  return Uint8Array.from(bytes).buffer;
}

const frameStorage = (pointer = I32): FunctionImport[] => [
  { module: FORK_RESUME_MODULE, name: FORK_RESUME_FRAME_RESERVE, params: [pointer], results: [pointer] },
  { module: FORK_RESUME_MODULE, name: FORK_RESUME_FRAME_COMMIT, params: [pointer], results: [] },
];

function failures(functions: FunctionImport[], memory64 = false, supported?: ReadonlySet<string>): string[] {
  const bytes = encode(functions, { memory64 });
  return describeProgramExtensionFailures(
    readWasmImportDescriptors(bytes),
    readWasmFunctionImports(bytes),
    [memory64 ? 8 : 4],
    supported,
  );
}

describe("kandelo.fork-resume.v1", () => {
  it("admits on-demand frame storage and refuses it on a host without the interface", () => {
    expect(failures(frameStorage())).toEqual([]);
    expect(failures(frameStorage(), false, new Set())).toEqual(
      expect.arrayContaining([expect.stringContaining("unsupported required program extension")]),
    );
  });

  it("takes the process memory's pointer type", () => {
    expect(failures(frameStorage(I64), true)).toEqual([]);
    expect(failures(frameStorage(I32), true).join("\n")).toContain("incompatible function signature");
    expect(failures(frameStorage(I64)).join("\n")).toContain("incompatible function signature");
  });

  it("refuses replay imports, unknown names and wrong signatures", () => {
    const replayNext = { module: "env", name: "__wpk_fork_frame_next", params: [I32], results: [I32] };
    const replayPeek = { module: FORK_TABLES_MODULE, name: FORK_TABLES_RESUME_PEEK, params: [I32], results: [I32] };
    expect(failures([...frameStorage(), replayNext]).join("\n")).toContain("mixes the replay import env.__wpk_fork_frame_next");
    expect(failures([...frameStorage(), replayPeek]).join("\n")).toContain(`mixes the replay import ${FORK_TABLES_MODULE}`);
    expect(failures([{ module: FORK_RESUME_MODULE, name: "__kandelo_fork_unknown_v1", params: [], results: [] }]))
      .toEqual([expect.stringContaining("unsupported import in program extension")]);
  });

  it("accepts the on-demand capability bit only beside the declaration", () => {
    const onDemand = WPK_FORK_CAP_ACTIVATION_STATE_SAFE | WPK_FORK_CAP_ON_DEMAND_RESUME;
    const claim = (functions: FunctionImport[], capability: number) =>
      readForkInstrumentCapabilityClaim(new WebAssembly.Module(encode(functions, { capability })));
    expect(claim(frameStorage(), onDemand)).toEqual({ present: true, flags: onDemand });
    expect(() => claim([], onDemand)).toThrow(/unknown fork-instrument capability flags/);
    expect(() => claim(frameStorage(), WPK_FORK_CAP_ACTIVATION_STATE_SAFE))
      .toThrow(`${FORK_RESUME_MODULE} requires the on-demand resume capability bit`);
    expect(claim([], WPK_FORK_CAP_ACTIVATION_STATE_SAFE).flags).toBe(WPK_FORK_CAP_ACTIVATION_STATE_SAFE);
  });
});

const CONTINUATION_FUNCTIONS = {
  [CONTINUATION_RESUME_MODULE]: CONTINUATION_RESUME_FUNCTIONS,
  [CONTINUATION_RESUME2_MODULE]: CONTINUATION_RESUME2_FUNCTIONS,
  [CONTINUATION_RESUME3_MODULE]: CONTINUATION_RESUME3_FUNCTIONS,
};
type ContinuationModule = keyof typeof CONTINUATION_FUNCTIONS;
const CONTINUATION_MODULES = Object.keys(CONTINUATION_FUNCTIONS) as ContinuationModule[];

const continuationSites = (module: ContinuationModule, pointer = I32): FunctionImport[] =>
  CONTINUATION_FUNCTIONS[module].map((entry) => ({
    module,
    name: entry.name,
    // Version 3 names the module instance first.
    params: [...(module === CONTINUATION_RESUME3_MODULE ? [I32] : []), pointer, I32],
    results: [I32],
  }));

describe.each(CONTINUATION_MODULES)("%s", (module) => {
  const sites = (pointer = I32) => continuationSites(module, pointer);

  it("admits the site resolver alone and refuses it on a host without the interface", () => {
    expect(failures(sites())).toEqual([]);
    expect(failures(sites(), false, new Set())).toEqual(
      expect.arrayContaining([expect.stringContaining("unsupported required program extension")]),
    );
  });

  it("takes the process memory's pointer type", () => {
    expect(failures(sites(I64), true)).toEqual([]);
    expect(failures(sites(I64)).join("\n")).toContain("incompatible function signature");
  });
});

describe("continuation resume beside other resume interfaces", () => {
  const [v1, v2, v3] = CONTINUATION_MODULES.map((module) => continuationSites(module));

  it("lets a program that can fork declare version 2 or 3, not version 1", () => {
    expect(failures([...frameStorage(), ...v2!])).toEqual([]);
    expect(failures([...frameStorage(), ...v3!])).toEqual([]);
    expect(failures([...frameStorage(), ...v1!]).join("\n")).toContain("mixes");
  });

  it("refuses two ways to resume one program's continuations", () => {
    const inFork = {
      module: FORK_RESUME_MODULE, name: FORK_RESUME_CONTINUATION_SITES, params: [I32, I32], results: [I32],
    };
    expect(failures([...frameStorage(), inFork])).toEqual([]);
    expect(failures([...frameStorage(), inFork, ...v2!]).join("\n")).toContain("mixes");
    expect(failures([...frameStorage(), inFork, ...v3!]).join("\n")).toContain("mixes");
    expect(failures([...v1!, ...v2!]).join("\n")).toContain("mixes");
    expect(failures([...v1!, ...v3!]).join("\n")).toContain("mixes");
    expect(failures([...v2!, ...v3!]).join("\n")).toContain("mixes");
  });

  it("generates code for a program that cannot fork through any version", () => {
    const alone = (functions: FunctionImport[]) =>
      resumesContinuationsAlone(new WebAssembly.Module(encode(functions)));
    expect(alone(v1!)).toBe(true);
    expect(alone(v2!)).toBe(true);
    expect(alone(v3!)).toBe(true);
    expect(alone([...frameStorage(), ...v2!])).toBe(false);
    expect(alone([...frameStorage(), ...v3!])).toBe(false);
    expect(alone(frameStorage())).toBe(false);
  });
});

describe(RESUME_MAP_MODULE, () => {
  const declaration = { module: RESUME_MAP_MODULE, name: RESUME_MAP_DECLARATION, params: [], results: [] };

  it("is admitted beside fork storage and refused by a host that reads only older maps", () => {
    expect(failures([...frameStorage(), declaration])).toEqual([]);
    expect(failures([...frameStorage(), declaration], false, new Set([FORK_RESUME_MODULE]))).toEqual([
      expect.stringContaining("unsupported required program extension"),
    ]);
  });

  it("refuses unknown names and wrong signatures", () => {
    expect(failures([{ ...declaration, params: [I32] }]).join("\n")).toContain("incompatible function signature");
    expect(failures([{ ...declaration, name: "__kandelo_resume_map_v2" }]).join("\n"))
      .toContain("unsupported import in program extension");
  });
});

describe(CONTINUATION_LIBRARY_MODULE, () => {
  const storage: FunctionImport[] = CONTINUATION_LIBRARY_FUNCTIONS.map((entry) => ({
    module: CONTINUATION_LIBRARY_MODULE,
    name: entry.name,
    params: [...entry.params],
    results: [...entry.results],
  }));

  it("is admitted beside fork storage and refused on a host without the interface", () => {
    expect(failures([...frameStorage(), ...storage])).toEqual([]);
    expect(failures(storage, false, new Set())).toEqual(
      expect.arrayContaining([expect.stringContaining("unsupported required program extension")]),
    );
  });

  it("refuses unknown names and wrong signatures", () => {
    const [first, ...rest] = storage;
    expect(failures([{ ...first!, params: [] }, ...rest]).join("\n")).toContain("incompatible function signature");
    expect(failures([{ ...first!, name: CONTINUATION_LIBRARY_KIND }]).join("\n"))
      .toContain("unsupported import in program extension");
  });
});
