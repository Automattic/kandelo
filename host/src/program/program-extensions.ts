import {
  FORK_FUNCTIONS_DECLARATION, FORK_FUNCTIONS_MODULE, RESUME_MAP_DECLARATION, RESUME_MAP_MODULE,
  SIGNAL_POLL_DECLARATION, SIGNAL_POLL_MODULE,
} from "../generated/program-extensions";

/**
 * What a program or side module imports only to say what it holds:
 * `kandelo.resume-map.v1` the layout of its resume map, which the kernel's
 * generator reads, `kandelo.fork-functions.v1` that it has a function lookup
 * (`moduleFunctions`), and `kandelo.signal-poll.v1` that it polls for signals,
 * which the kernel then tells it of. Nothing calls them.
 */
export const DECLARATION_IMPORTS: WebAssembly.Imports = {
  [RESUME_MAP_MODULE]: { [RESUME_MAP_DECLARATION]: () => {} },
  [FORK_FUNCTIONS_MODULE]: { [FORK_FUNCTIONS_DECLARATION]: () => {} },
  [SIGNAL_POLL_MODULE]: { [SIGNAL_POLL_DECLARATION]: () => {} },
};

/** A version of the process-owned loader interface (`kandelo.loader.v<N>`). */
export type LoaderVersion = 1 | 2 | 3;
