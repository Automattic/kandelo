import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { ForkFunctionCatalog, type FunctionLookup, moduleFunctions } from "../src/program/fork-function-catalog";

/** A module of two functions, which return 17 and 29. */
function twoFunctions(): WebAssembly.Module {
  const wat = join(mkdtempSync(join(tmpdir(), "kandelo-function-lookup-")), "lookup.wat");
  writeFileSync(wat, `(module
    (func $first (result i32) i32.const 17)
    (func $second (result i32) i32.const 29)
    (elem declare func $first $second)
    (func (export "__kandelo_fork_function") (param i32) (result funcref)
      (if (i32.eqz (local.get 0)) (then (return (ref.func $first))))
      (if (i32.eq (local.get 0) (i32.const 1)) (then (return (ref.func $second))))
      (ref.null func))
  )`);
  execFileSync("wat2wasm", [wat, "-o", `${wat}.wasm`]);
  return new WebAssembly.Module(readFileSync(`${wat}.wasm`));
}

const lookup = (module: WebAssembly.Module) => moduleFunctions(new WebAssembly.Instance(module), "module");
const listed = (...functions: CallableFunction[]): FunctionLookup => (ordinal) => functions[ordinal] ?? null;

describe("ForkFunctionCatalog", () => {
  it("refuses a module without a lookup", () => {
    const empty = new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
    expect(() => lookup(empty)).toThrow("module has no lookup of its functions");
  });

  it("looks no function up at registration", () => {
    let lookups = 0;
    const catalog = new ForkFunctionCatalog();
    catalog.register(0, () => { lookups++; return null; });
    expect(lookups).toBe(0);
  });

  it("decodes only what is registered, and no number past the last function", () => {
    const functions = lookup(twoFunctions());
    const catalog = new ForkFunctionCatalog();
    const first = { moduleActivation: 1, ordinal: 0 };
    expect(() => catalog.encode(functions(0))).toThrow("absent from");
    expect(() => catalog.decode(first)).toThrow("not registered");
    catalog.register(1, functions);
    expect(catalog.encode(functions(0))).toEqual(first);
    expect(() => catalog.decode({ moduleActivation: 1, ordinal: 2 })).toThrow("out of bounds");
  });

  it("reconstructs the same logical function from a fresh module instance", () => {
    const module = twoFunctions();
    const [parentFunctions, childFunctions] = [lookup(module), lookup(module)];
    const parent = new ForkFunctionCatalog();
    parent.register(0, parentFunctions);
    const recipe = parent.encode(parentFunctions(1));
    expect(recipe).toEqual({ moduleActivation: 0, ordinal: 1 });

    const child = new ForkFunctionCatalog();
    child.register(0, childFunctions);
    const reconstructed = child.decode(recipe);
    expect(reconstructed).not.toBe(parentFunctions(1));
    expect(reconstructed).toBe(childFunctions(1));
    expect((reconstructed as () => number)()).toBe(29);
  });

  it("keeps side-module activation identities distinct", () => {
    const module = twoFunctions();
    const [main, side] = [lookup(module), lookup(module)];
    const catalog = new ForkFunctionCatalog();
    catalog.register(0, main);
    catalog.register(7, side);
    expect(catalog.encode(main(0))).toEqual({ moduleActivation: 0, ordinal: 0 });
    expect(catalog.encode(side(0))).toEqual({ moduleActivation: 7, ordinal: 0 });
  });

  it("reconstructs a side-module funcref written into the shared process table", () => {
    const module = twoFunctions();
    const parentSide = lookup(module);
    const processTable = new WebAssembly.Table({ element: "anyfunc", initial: 1, maximum: 1 });
    processTable.set(0, parentSide(1));

    const parent = new ForkFunctionCatalog();
    parent.register(0, lookup(module));
    parent.register(9, parentSide);
    const recipe = parent.encode(processTable.get(0));
    expect(recipe).toEqual({ moduleActivation: 9, ordinal: 1 });

    const childSide = lookup(module);
    const child = new ForkFunctionCatalog();
    child.register(0, lookup(module));
    child.register(9, childSide);
    const reconstructed = child.decode(recipe);
    expect(reconstructed).toBe(childSide(1));
    expect(reconstructed).not.toBe(processTable.get(0));
    expect((reconstructed as () => number)()).toBe(29);
  });

  it("rejects an unregistered foreign-instance function instead of encoding the wrong module", () => {
    const module = twoFunctions();
    const catalog = new ForkFunctionCatalog();
    catalog.register(0, lookup(module));
    expect(() => catalog.encode(lookup(module)(0))).toThrow("absent from");
  });

  it("rebinds shared function aliases when a module is unloaded", () => {
    const value = lookup(twoFunctions())(0)!;
    const catalog = new ForkFunctionCatalog();
    catalog.register(7, listed(value));
    catalog.register(2, listed(value));
    expect(catalog.encode(value)).toEqual({ moduleActivation: 2, ordinal: 0 });
    catalog.unregister(2);
    expect(catalog.encode(value)).toEqual({ moduleActivation: 7, ordinal: 0 });
    catalog.unregister(7);
    expect(() => catalog.encode(value)).toThrow("absent from");
  });
});
