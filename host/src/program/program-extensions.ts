import { FORK_FUNCTIONS_DECLARATION, FORK_FUNCTIONS_MODULE } from "../generated/program-extensions";

/**
 * What a program or side module imports only to say what it holds:
 * `kandelo.fork-functions.v1` that it has a function lookup
 * (`moduleFunctions`). Nothing calls it.
 */
export const DECLARATION_IMPORTS: WebAssembly.Imports = {
  [FORK_FUNCTIONS_MODULE]: { [FORK_FUNCTIONS_DECLARATION]: () => {} },
};
