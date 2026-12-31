import { expect, test } from "../playwright-test";
import {
  FORK_ANYREF_TRANSIT_IMPORT,
  forkAnyrefTransitProviderBytes,
} from "../../../host/src/program/fork-anyref-transit";
import {
  FORK_TABLES_GC_TRANSIT_GET,
  FORK_TABLES_GC_TRANSIT_SET,
  FORK_TABLES_MODULE,
} from "../../../host/src/generated/program-extensions";

// WHY: the dev shell's WABT release cannot parse typed Wasm GC references.
// This is the Rust `wat` crate's deterministic encoding of the adjacent
// fixtures/static-root-gc.wat source.
const FIXTURE_WASM_HEX = [
  "0061736d01000000010e035f017f0060000060016300017f03030201020405016e",
  "010101060a016400004129fb00000b07240307636174616c6f6701000768617276",
  "65737400000c6d6174636865735f726f6f7400010a120208004100230026000b07",
  "0020002300d30b0023046e616d65040701000470616972050a010007636174616c",
  "6f670707010004726f6f74",
].join("");

// (module
//   (import "kandelo.fork-tables.v1" "__kandelo_fork_gc_transit_get_v1"
//     (func $get (param i32) (result anyref)))
//   (import "kandelo.fork-tables.v1" "__kandelo_fork_gc_transit_set_v1"
//     (func $set (param i32 anyref)))
//   (func (export "copy") (param i32 i32)
//     local.get 1 local.get 0 call $get call $set))
// A fork-tables program reaches the transit slots through these imports.
function accessorConsumerBytes(): number[] {
  const name = (value: string) => [value.length, ...Buffer.from(value)];
  const module = name(FORK_TABLES_MODULE);
  const types = [3,
    0x60, 1, 0x7f, 1, 0x6e,
    0x60, 2, 0x7f, 0x6e, 0,
    0x60, 2, 0x7f, 0x7f, 0];
  const imports = [2,
    ...module, ...name(FORK_TABLES_GC_TRANSIT_GET), 0, 0,
    ...module, ...name(FORK_TABLES_GC_TRANSIT_SET), 0, 1];
  const body = [0, 0x20, 1, 0x20, 0, 0x10, 0, 0x10, 1, 0x0b];
  const section = (id: number, payload: number[]) => [id, payload.length, ...payload];
  return [
    0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
    ...section(1, types),
    ...section(2, imports),
    ...section(3, [1, 2]),
    ...section(7, [1, ...name("copy"), 0, 2]),
    ...section(10, [1, body.length, ...body]),
  ];
}

function fixtureBytes(): number[] {
  return Array.from(Buffer.from(FIXTURE_WASM_HEX, "hex"));
}

test("browser preserves GC identity through weak harvest and anyref transit", async ({
  page,
  baseURL,
}) => {
  const bytes = fixtureBytes();
  const providerBytes = Array.from(forkAnyrefTransitProviderBytes());
  await page.goto(new URL("/trap-signal-test.html", baseURL!).href);
  const result = await page.evaluate(async ({
    moduleBytes,
    transitProviderBytes,
    transitExport,
    consumerBytes,
    accessorModule,
    accessorGet,
    accessorSet,
  }) => {
    const module = await WebAssembly.compile(new Uint8Array(moduleBytes));
    const transitProviderModule = await WebAssembly.compile(
      new Uint8Array(transitProviderBytes),
    );
    const parent = await WebAssembly.instantiate(module);
    const child = await WebAssembly.instantiate(module);
    const transitProvider = await WebAssembly.instantiate(transitProviderModule);
    const parentExports = parent.exports as {
      catalog: WebAssembly.Table;
      harvest: () => void;
      matches_root: (value: unknown) => number;
    };
    const childExports = child.exports as typeof parentExports;
    const transit = transitProvider.exports[transitExport] as WebAssembly.Table;
    const clearTransit = transitProvider.exports[
      `${transitExport}_clear`
    ] as () => void;

    parentExports.harvest();
    childExports.harvest();
    const parentRoot = parentExports.catalog.get(0);
    const childRoot = childExports.catalog.get(0);
    const repeatedReadIsIdentical =
      childExports.catalog.get(0) === childRoot;
    const freshInstancesDiffer = parentRoot !== childRoot;

    // The host creates the ABI transit table from an audited provider module
    // for this exact WebKit compatibility boundary.
    transit.set(0, childRoot);
    transit.grow(2);
    transit.set(1, parentRoot);
    transit.set(2, childRoot);
    const transported = transit.get(0);
    const jsTransitIsIdentical = transported === childRoot;
    const wasmTransitIsIdentical =
      childExports.matches_root(transported) === 1;
    // The fork-tables accessors are the provider's own Wasm functions, so the
    // copy below never moves the GC reference through JavaScript.
    const consumer = await WebAssembly.instantiate(
      await WebAssembly.compile(new Uint8Array(consumerBytes)),
      {
        [accessorModule]: {
          [accessorGet]: transitProvider.exports[accessorGet],
          [accessorSet]: transitProvider.exports[accessorSet],
        },
      },
    );
    (consumer.exports.copy as (from: number, to: number) => void)(2, 1);
    const accessorTransitIsIdentical =
      transit.get(1) === childRoot
      && childExports.matches_root(transit.get(1)) === 1;

    parentExports.catalog.set(0, null);
    childExports.catalog.set(0, null);
    clearTransit();
    return {
      repeatedReadIsIdentical,
      freshInstancesDiffer,
      jsTransitIsIdentical,
      wasmTransitIsIdentical,
      accessorTransitIsIdentical,
      harvestCleared:
        parentExports.catalog.get(0) === null
        && childExports.catalog.get(0) === null
        && Array.from(
          { length: transit.length },
          (_, index) => transit.get(index),
        ).every((value) => value === null),
    };
  }, {
    moduleBytes: bytes,
    transitProviderBytes: providerBytes,
    transitExport: FORK_ANYREF_TRANSIT_IMPORT,
    consumerBytes: accessorConsumerBytes(),
    accessorModule: FORK_TABLES_MODULE,
    accessorGet: FORK_TABLES_GC_TRANSIT_GET,
    accessorSet: FORK_TABLES_GC_TRANSIT_SET,
  });

  expect(result).toEqual({
    repeatedReadIsIdentical: true,
    freshInstancesDiffer: true,
    jsTransitIsIdentical: true,
    wasmTransitIsIdentical: true,
    accessorTransitIsIdentical: true,
    harvestCleared: true,
  });
});
