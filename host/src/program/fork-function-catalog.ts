/**
 * Deterministic fresh-instance recipes for Wasm function references.
 *
 * A WebAssembly function object belongs to one JS Agent and cannot be moved to
 * a fork child's Worker. Instrumented modules therefore number every function
 * that can become a reference. The parent records `(module activation,
 * ordinal)`; after main/side modules are instantiated in the child, the same
 * pair resolves to that instance's fresh function object.
 */
import { FORK_FUNCTIONS_LOOKUP } from "../generated/program-extensions";

export const FORK_FUNCTION_CATALOG_EXPORT = "__kandelo_fork_function_catalog";

/** A module's function by number, or null when it has fewer. */
export type FunctionLookup = (ordinal: number) => CallableFunction | null;

/**
 * The functions of `instance` by number: what its lookup export returns, or
 * for a program built before `kandelo.fork-functions.v1`, the entries of its
 * table `table`. The numbers are the module's own, so only another instance
 * of the same module can use them.
 */
export function moduleFunctions(instance: WebAssembly.Instance, table: string, label: string): FunctionLookup {
  const lookup = instance.exports[FORK_FUNCTIONS_LOOKUP];
  if (typeof lookup === "function") return lookup as FunctionLookup;
  const entries = instance.exports[table];
  if (!(entries instanceof WebAssembly.Table)) throw new Error(`${label} has no lookup of its functions and no table ${table}`);
  return tableFunctions(entries, label);
}

/** The functions a table holds. A hole is an error, not its end. */
export function tableFunctions(table: WebAssembly.Table, label: string): FunctionLookup {
  return (ordinal) => {
    if (ordinal >= table.length) return null;
    const value: unknown = table.get(ordinal);
    if (typeof value !== "function") throw new Error(`${label} has non-function entry ${ordinal}`);
    return value as CallableFunction;
  };
}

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
 * WHY lazy: handing a function to JavaScript makes the engine create a JS
 * function for it (in V8, also an entry in the process-wide JS dispatch
 * table). A large program has many functions, and every guest thread and
 * process registers it, so eager lookups would cost each instance tens of
 * thousands of function objects that no fork ever uses. Functions are
 * therefore looked up only when a replay decodes them or a capture needs the
 * inverse mapping.
 */
export class ForkFunctionCatalog {
  private readonly catalogs = new Map<number, FunctionLookup>();
  private recipesByFunction?: Map<CallableFunction, ForkFunctionRecipe>;

  register(moduleActivation: number, functions: FunctionLookup): void {
    assertU32(moduleActivation, "module activation");
    if (this.catalogs.has(moduleActivation)) {
      throw new Error(`function catalog ${moduleActivation} is already registered`);
    }
    this.catalogs.set(moduleActivation, functions);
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
    // looks every function of every registered module up once.
    if (!this.recipesByFunction) {
      const recipes = new Map<CallableFunction, ForkFunctionRecipe>();
      for (const [moduleActivation, functions] of this.catalogs) {
        for (let ordinal = 0; ; ordinal++) {
          const entry = functions(ordinal);
          if (entry === null) break;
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
    const functions = this.catalogs.get(recipe.moduleActivation);
    if (!functions) {
      throw new Error(`function catalog ${recipe.moduleActivation} is not registered`);
    }
    const value = functions(recipe.ordinal);
    if (value === null) {
      throw new Error(
        `function recipe ${recipeKey(recipe.moduleActivation, recipe.ordinal)} is out of bounds`,
      );
    }
    return value;
  }

  clear(): void {
    this.catalogs.clear();
    this.recipesByFunction = undefined;
  }
}
