import createExceptionStore from "./exception_recipe_host.cjs";

// The host's part in saving references to functions, values of the host and
// exceptions, for an instance of a module that the tests assembled. Exceptions
// are made by the module's own code. `replaced` gives a child its own value for
// one that the parent held. `options.functions` gives the functions of an
// instance by number, if the tests assembled the module without a lookup.
export default function createReferenceStore(providerModule, wide, options = {}) {
  const FUNCTION = 1000000, EXTERNAL = 2000000;
  const vectors = [{ expected: 0, values: [] }];
  const exceptions = createExceptionStore();
  const externals = [], replaced = new Map();

  function instantiate() {
    const memory = options.memory ? options.memory()
      : new WebAssembly.Memory({ initial: wide ? 2n : 2, address: wide ? "i64" : "i32" });
    let instance;
    const binding = exceptions.bind(() => instance, () => memory);
    const functions = options.functions ?? ((instance) => instance.exports.__kandelo_fork_function);
    const implemented = {
      ...binding.imports,
      __kandelo_fork_ref_encode_funcref(value) {
        if (value === null) return 0;
        const lookup = functions(instance);
        for (let index = 0, found; (found = lookup(index)) !== null; index++) {
          if (found === value) return FUNCTION + index;
        }
        throw new Error("the module does not have this function");
      },
      __kandelo_fork_ref_decode_funcref(id) {
        return id === 0 ? null : functions(instance)(id - FUNCTION);
      },
      __kandelo_fork_ref_encode_externref(value) {
        if (value === null) return 0;
        if (!externals.includes(value)) externals.push(value);
        return EXTERNAL + externals.indexOf(value);
      },
      __kandelo_fork_ref_decode_externref(id) {
        if (id === 0) return null;
        const value = externals[id - EXTERNAL];
        if (value === undefined) throw new Error("unknown value of the host");
        return replaced.get(value) ?? value;
      },
      __kandelo_fork_ref_vector_begin: (expected) => vectors.push({ expected, values: [] }) - 1,
      __kandelo_fork_ref_vector_append(ordinal, id) {
        const vector = vectors[ordinal];
        if (!vector || vector.values.length >= vector.expected) throw new Error("invalid vector append");
        vector.values.push(id);
      },
      __kandelo_fork_ref_vector_finish(ordinal) {
        const vector = vectors[ordinal];
        if (!vector || vector.values.length !== vector.expected) throw new Error("incomplete vector finish");
        return ordinal;
      },
      __kandelo_fork_ref_vector_get(ordinal, index) {
        const id = vectors[ordinal]?.values[index];
        if (id === undefined) throw new Error("invalid vector lookup");
        return id;
      },
    };
    const imports = options.bind ? options.bind(() => instance, memory) : {};
    for (const { module, name, kind } of WebAssembly.Module.imports(providerModule)) {
      const namespace = imports[module] ??= {};
      if (name in namespace) continue;
      if (kind === "memory") namespace[name] = memory;
      else if (kind === "global") {
        namespace[name] = new WebAssembly.Global(
          { value: "i32", mutable: name !== "__kandelo_fork_module_activation" }, name === "__kandelo_fork_module_activation" ? 7 : 0);
      } else if (kind === "table") namespace[name] = new WebAssembly.Table({ element: "anyfunc", initial: 1 });
      else if (kind === "tag") namespace[name] = new WebAssembly.Tag({ parameters: [] });
      else if (kind === "function") {
        namespace[name] = implemented[name] ?? (() => { throw new Error(`unexpected import call ${name}`); });
      }
    }
    instance = new WebAssembly.Instance(providerModule, imports);
    return { instance, memory, assertReleased: binding.assertIdle };
  }
  return { replaced, externals, vectors, instantiate };
}
