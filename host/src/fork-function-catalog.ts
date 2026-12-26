/**
 * Deterministic fresh-instance recipes for Wasm function references.
 *
 * A WebAssembly function object belongs to one JS Agent and cannot be moved to
 * a fork child's Worker. Instrumented modules therefore export an immutable
 * catalog table containing every function that can become a reference. The
 * parent records `(module activation, catalog ordinal)`; after main/side
 * modules are instantiated in the child, the same pair resolves to that
 * instance's fresh function object.
 */

export const FORK_FUNCTION_CATALOG_EXPORT = "__wpk_fork_function_catalog";

export interface ForkFunctionRecipe {
  readonly moduleActivation: number;
  readonly ordinal: number;
}

function assertU32(value: number, label: string): void {
  if (!Number.isInteger(value) || value < 0 || value > 0xffff_ffff) {
    throw new RangeError(`invalid ${label} ${value}`);
  }
}

function recipeKey(moduleActivation: number, ordinal: number): string {
  return `${moduleActivation}:${ordinal}`;
}

/**
 * WHY lazy: reading a funcref table entry makes the engine create a JS
 * function for it (in V8, also an entry in the process-wide JS dispatch
 * table). A large program's catalog holds every original function, and
 * every guest thread and process registers one, so eager reads cost each
 * instance tens of thousands of function objects that no fork ever uses.
 * Entries are therefore read only when a replay decodes them or a capture
 * needs the inverse mapping.
 */
export class ForkFunctionCatalog {
  private readonly catalogs = new Map<number, WebAssembly.Table>();
  private recipesByFunction?: Map<CallableFunction, ForkFunctionRecipe>;

  register(moduleActivation: number, table: WebAssembly.Table): void {
    assertU32(moduleActivation, "module activation");
    if (this.catalogs.has(moduleActivation)) {
      throw new Error(`function catalog ${moduleActivation} is already registered`);
    }
    if (!(table instanceof WebAssembly.Table)) {
      throw new TypeError(`function catalog ${moduleActivation} is not a Table`);
    }
    this.catalogs.set(moduleActivation, table);
    this.recipesByFunction = undefined;
  }

  unregister(moduleActivation: number): void {
    assertU32(moduleActivation, "module activation");
    if (!this.catalogs.delete(moduleActivation)) {
      throw new Error(`function catalog ${moduleActivation} is not registered`);
    }
    this.recipesByFunction = undefined;
  }

  encode(value: unknown): ForkFunctionRecipe | null {
    if (value === null) return null;
    if (typeof value !== "function") {
      throw new TypeError("funcref encoder received a non-function value");
    }
    // Replay resolves ordinals directly from the snapshots. Only a capture
    // that encounters a non-null funcref needs the inverse mapping, which
    // reads every registered catalog entry once.
    if (!this.recipesByFunction) {
      const recipes = new Map<CallableFunction, ForkFunctionRecipe>();
      for (const [moduleActivation, table] of this.catalogs) {
        for (let ordinal = 0; ordinal < table.length; ordinal++) {
          const entry = catalogEntry(table, moduleActivation, ordinal);
          const previous = recipes.get(entry);
          // Ordinals arrive in ascending order within each activation.
          if (!previous || moduleActivation < previous.moduleActivation) {
            recipes.set(entry, { moduleActivation, ordinal });
          }
        }
      }
      this.recipesByFunction = recipes;
    }
    const recipe = this.recipesByFunction.get(value as CallableFunction);
    if (!recipe) {
      throw new Error("funcref is absent from the process module catalogs");
    }
    return recipe;
  }

  decode(recipe: ForkFunctionRecipe | null): CallableFunction | null {
    if (recipe === null) return null;
    assertU32(recipe.moduleActivation, "module activation");
    assertU32(recipe.ordinal, "function ordinal");
    const table = this.catalogs.get(recipe.moduleActivation);
    if (!table) {
      throw new Error(`function catalog ${recipe.moduleActivation} is not registered`);
    }
    if (recipe.ordinal >= table.length) {
      throw new Error(
        `function recipe ${recipeKey(recipe.moduleActivation, recipe.ordinal)} is out of bounds`,
      );
    }
    return catalogEntry(table, recipe.moduleActivation, recipe.ordinal);
  }

  clear(): void {
    this.catalogs.clear();
    this.recipesByFunction = undefined;
  }
}

function catalogEntry(
  table: WebAssembly.Table,
  moduleActivation: number,
  ordinal: number,
): CallableFunction {
  const value: unknown = table.get(ordinal);
  if (typeof value !== "function") {
    throw new Error(`function catalog ${moduleActivation} has non-function entry ${ordinal}`);
  }
  return value as CallableFunction;
}
