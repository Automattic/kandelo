import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { ForkFunctionCatalog, type FunctionLookup, moduleFunctions, tableFunctions } from "../src/program/fork-function-catalog";

function catalogModule(): WebAssembly.Module {
  const dir = mkdtempSync(join(tmpdir(), "kandelo-funcref-catalog-"));
  const wat = join(dir, "catalog.wat");
  const wasm = join(dir, "catalog.wasm");
  writeFileSync(wat, `(module
    (table $catalog (export "__kandelo_fork_function_catalog") 2 2 funcref)
    (func $first (result i32) i32.const 17)
    (func $second (result i32) i32.const 29)
    (elem (table $catalog) (i32.const 0) func $first $second)
  )`);
  execFileSync("wat2wasm", [wat, "-o", wasm]);
  return new WebAssembly.Module(readFileSync(wasm));
}

const functions = (table: WebAssembly.Table) => tableFunctions(table, "catalog");

describe("ForkFunctionCatalog", () => {
  it("publishes no recipes from a partially invalid catalog", () => {
    const source = new WebAssembly.Instance(catalogModule()).exports
      .__kandelo_fork_function_catalog as WebAssembly.Table;
    const incomplete = new WebAssembly.Table({ element: "anyfunc", initial: 2 });
    const value = source.get(0);
    incomplete.set(0, value);
    const catalog = new ForkFunctionCatalog();
    expect(() => catalog.encode(value)).toThrow("absent from");
    expect(() => catalog.decode({ moduleActivation: 1, ordinal: 0 })).toThrow("not registered");
    // Entries are read when used, so the hole fails the first use.
    catalog.register(1, functions(incomplete));
    expect(() => catalog.encode(value)).toThrow("non-function entry 1");
    expect(() => catalog.decode({ moduleActivation: 1, ordinal: 1 })).toThrow("non-function entry 1");
    catalog.unregister(1);
    catalog.register(1, functions(source));
    expect(catalog.encode(value)).toEqual({ moduleActivation: 1, ordinal: 0 });
  });

  it("reads no catalog entry at registration", () => {
    let reads = 0;
    const table = new WebAssembly.Table({ element: "anyfunc", initial: 2 });
    const counting = new Proxy(table, {
      get(target, property) {
        if (property === "get") return (index: number) => { reads++; return target.get(index); };
        const value = Reflect.get(target, property, target);
        return typeof value === "function" ? value.bind(target) : value;
      },
    });
    const catalog = new ForkFunctionCatalog();
    catalog.register(0, functions(counting as WebAssembly.Table));
    expect(reads).toBe(0);
  });

  it("reconstructs the same logical function from a fresh module instance", () => {
    const module = catalogModule();
    const parentInstance = new WebAssembly.Instance(module);
    const childInstance = new WebAssembly.Instance(module);
    const parentTable = parentInstance.exports.__kandelo_fork_function_catalog as WebAssembly.Table;
    const childTable = childInstance.exports.__kandelo_fork_function_catalog as WebAssembly.Table;

    const parent = new ForkFunctionCatalog();
    parent.register(0, functions(parentTable));
    const recipe = parent.encode(parentTable.get(1));
    expect(recipe).toEqual({ moduleActivation: 0, ordinal: 1 });

    const child = new ForkFunctionCatalog();
    child.register(0, functions(childTable));
    const reconstructed = child.decode(recipe);
    expect(reconstructed).not.toBe(parentTable.get(1));
    expect(reconstructed).toBe(childTable.get(1));
    expect((reconstructed as () => number)()).toBe(29);
  });

  it("keeps side-module activation identities distinct", () => {
    const module = catalogModule();
    const mainTable = new WebAssembly.Instance(module).exports
      .__kandelo_fork_function_catalog as WebAssembly.Table;
    const sideTable = new WebAssembly.Instance(module).exports
      .__kandelo_fork_function_catalog as WebAssembly.Table;
    const catalog = new ForkFunctionCatalog();
    catalog.register(0, functions(mainTable));
    catalog.register(7, functions(sideTable));

    expect(catalog.encode(mainTable.get(0))).toEqual({
      moduleActivation: 0,
      ordinal: 0,
    });
    expect(catalog.encode(sideTable.get(0))).toEqual({
      moduleActivation: 7,
      ordinal: 0,
    });
  });

  it("reconstructs a side-module funcref written into the shared process table", () => {
    const module = catalogModule();
    const parentMain = new WebAssembly.Instance(module);
    const parentSide = new WebAssembly.Instance(module);
    const parentSideCatalog = parentSide.exports
      .__kandelo_fork_function_catalog as WebAssembly.Table;
    const processTable = new WebAssembly.Table({
      element: "anyfunc",
      initial: 1,
      maximum: 1,
    });
    processTable.set(0, parentSideCatalog.get(1));

    const parent = new ForkFunctionCatalog();
    parent.register(0, functions(parentMain.exports.__kandelo_fork_function_catalog as WebAssembly.Table));
    parent.register(9, functions(parentSideCatalog));
    const recipe = parent.encode(processTable.get(0));
    expect(recipe).toEqual({ moduleActivation: 9, ordinal: 1 });

    const childMain = new WebAssembly.Instance(module);
    const childSide = new WebAssembly.Instance(module);
    const childSideCatalog = childSide.exports
      .__kandelo_fork_function_catalog as WebAssembly.Table;
    const child = new ForkFunctionCatalog();
    child.register(0, functions(childMain.exports.__kandelo_fork_function_catalog as WebAssembly.Table));
    child.register(9, functions(childSideCatalog));
    const reconstructed = child.decode(recipe);
    expect(reconstructed).toBe(childSideCatalog.get(1));
    expect(reconstructed).not.toBe(processTable.get(0));
    expect((reconstructed as () => number)()).toBe(29);
  });

  it("rejects an unregistered foreign-instance function instead of encoding the wrong module", () => {
    const module = catalogModule();
    const first = new WebAssembly.Instance(module);
    const second = new WebAssembly.Instance(module);
    const catalog = new ForkFunctionCatalog();
    catalog.register(0, functions(first.exports.__kandelo_fork_function_catalog as WebAssembly.Table));
    const foreign = (
      second.exports.__kandelo_fork_function_catalog as WebAssembly.Table
    ).get(0);
    expect(() => catalog.encode(foreign)).toThrow("absent from");
  });

  it("rebinds shared function aliases when a module is unloaded", () => {
    const module = catalogModule();
    const source = new WebAssembly.Instance(module).exports
      .__kandelo_fork_function_catalog as WebAssembly.Table;
    const value = source.get(0);
    const first = new WebAssembly.Table({
      element: "anyfunc",
      initial: 1,
      maximum: 1,
    });
    const second = new WebAssembly.Table({
      element: "anyfunc",
      initial: 1,
      maximum: 1,
    });
    first.set(0, value);
    second.set(0, value);

    const catalog = new ForkFunctionCatalog();
    catalog.register(7, functions(second));
    catalog.register(2, functions(first));
    expect(catalog.encode(value)).toEqual({
      moduleActivation: 2,
      ordinal: 0,
    });
    catalog.unregister(2);
    expect(catalog.encode(value)).toEqual({
      moduleActivation: 7,
      ordinal: 0,
    });
    catalog.unregister(7);
    expect(() => catalog.encode(value)).toThrow("absent from");
  });

  it("asks a module that declares it for its functions", () => {
    type Registered = { lookup: FunctionLookup; catalog: ForkFunctionCatalog };
    const wat = join(mkdtempSync(join(tmpdir(), "kandelo-funcref-lookup-")), "lookup.wat");
    // It also has the older table, with another function.
    writeFileSync(wat, `(module
      (table $catalog (export "__kandelo_fork_function_catalog") 1 1 funcref)
      (func $first (result i32) i32.const 17)
      (func $second (result i32) i32.const 29)
      (elem (table $catalog) (i32.const 0) func $second)
      (elem declare func $first)
      (func (export "__kandelo_fork_function_v1") (param i32) (result funcref)
        (if (i32.eqz (local.get 0)) (then (return (ref.func $first))))
        (if (i32.eq (local.get 0) (i32.const 1)) (then (return (ref.func $second))))
        (ref.null func))
    )`);
    execFileSync("wat2wasm", [wat, "-o", `${wat}.wasm`]);
    const module = new WebAssembly.Module(readFileSync(`${wat}.wasm`));
    const [parent, child] = [0, 1].map(() => {
      const lookup = moduleFunctions(new WebAssembly.Instance(module), "__kandelo_fork_function_catalog", "module");
      const catalog = new ForkFunctionCatalog();
      catalog.register(3, lookup);
      return { lookup, catalog };
    }) as [Registered, Registered];
    const recipe = parent.catalog.encode(parent.lookup(1));
    expect(recipe).toEqual({ moduleActivation: 3, ordinal: 1 });
    expect(child.catalog.decode(recipe)).toBe(child.lookup(1));
    expect((child.catalog.decode(recipe) as () => number)()).toBe(29);
    expect(() => child.catalog.decode({ moduleActivation: 3, ordinal: 2 })).toThrow("out of bounds");
  });
});
