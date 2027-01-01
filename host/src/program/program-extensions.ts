import {
  FORK_FUNCTIONS_DECLARATION, FORK_FUNCTIONS_MODULE, RESUME_MAP_DECLARATION, RESUME_MAP_MODULE,
} from "../generated/program-extensions";

/**
 * What a program or side module imports only to say what it holds:
 * `kandelo.resume-map.v1` the layout of its resume map, which the kernel's
 * generator reads, and `kandelo.fork-functions.v1` that it has a function
 * lookup (`moduleFunctions`). Nothing calls them.
 */
export const DECLARATION_IMPORTS: WebAssembly.Imports = {
  [RESUME_MAP_MODULE]: { [RESUME_MAP_DECLARATION]: () => {} },
  [FORK_FUNCTIONS_MODULE]: { [FORK_FUNCTIONS_DECLARATION]: () => {} },
};

/** A version of the process-owned loader interface (`kandelo.loader.v<N>`). */
export type LoaderVersion = 1 | 2 | 3;
