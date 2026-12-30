import { RESUME_MAP_DECLARATION, RESUME_MAP_MODULE } from "../generated/program-extensions";

/**
 * `kandelo.resume-map.v1`, which a program or side module imports to say which
 * layout its resume map has. The kernel's generator reads the map, so the host
 * has nothing to do for it.
 */
export const RESUME_MAP_IMPORTS: WebAssembly.Imports = {
  [RESUME_MAP_MODULE]: { [RESUME_MAP_DECLARATION]: () => {} },
};

/** A version of the process-owned loader interface (`kandelo.loader.v<N>`). */
export type LoaderVersion = 1 | 2 | 3;
