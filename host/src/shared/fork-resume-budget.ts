/**
 * The fork-resume generator's memory budget, re-exported by
 * `shared/runtime-memory-profile.ts`. Its own module because the generator Worker
 * (`program/node/fork-resume-service-worker.ts`) runs from TypeScript source on
 * Node, which loads only imports that name their files.
 */
import {
  KANDELO_FORK_RESUME_MODULE_BASE_BYTES,
  KANDELO_FORK_RESUME_MODULE_BYTES_PER_MAP_BYTE,
  KANDELO_FORK_RESUME_MODULE_INITIAL_PAGES,
  KANDELO_FORK_RESUME_MODULE_MAX_PAGES,
} from "../generated/abi.ts";

const WASM_PAGE_SIZE = 65536;

/** The fork-resume generator's ceiling before its share for the resume map. */
export const FORK_RESUME_GENERATOR_BASE_BYTES = KANDELO_FORK_RESUME_MODULE_BASE_BYTES;

/**
 * The fork-resume generator memory's declared ceiling, in 64 KiB pages, for
 * programs whose resume maps total `mapBytes`. One per kernel, in the
 * kernel's generator Worker (`program/fork-resume-service.ts`), started when a
 * Worker first needs it (a forking parent sealing its capture, or a resume
 * that misses its Worker's cache) and kept for the kernel's life. The memory is private, but its maximum is still a declared
 * ceiling, so `shared/runtime-memory-profile.ts` budgets it
 * (`declaredComputerReservationBytes`).
 *
 * The generator keeps the encoded map, a small index of it and each
 * function's type: up to 4 bytes per map byte. The rest covers generating, whose working set grows
 * with the largest function body on the stack, measured at 100 to 190 bytes
 * per body byte (peaks of 8.8 MB for bash and 31.5 MB for an 11 MB CPython
 * build over every site), so 64 MiB covers bodies up to about 300 KB, the
 * largest in rustc. Each frame on the stack adds only a few bytes per byte of
 * its generated code. A larger body makes the generator trap, and the host
 * reports the trap with its memory use. The program's own size does not
 * count: the generator reads it through `fr_read` instead of holding it.
 *
 * Provisional: 64 MiB is a starting value for both profiles, not a
 * measurement of what a constrained host can afford
 * (docs/plans/2026-12-18-on-demand-fork-resume-design.md, "Risks and open
 * questions").
 */
export function forkResumeGeneratorMaxPages(mapBytes: number): number {
  if (!Number.isSafeInteger(mapBytes) || mapBytes < 0) {
    throw new Error(`invalid resume map size: ${mapBytes}`);
  }
  const needed = Math.ceil((FORK_RESUME_GENERATOR_BASE_BYTES + KANDELO_FORK_RESUME_MODULE_BYTES_PER_MAP_BYTE * mapBytes) / WASM_PAGE_SIZE);
  return Math.min(
    KANDELO_FORK_RESUME_MODULE_MAX_PAGES,
    Math.max(KANDELO_FORK_RESUME_MODULE_INITIAL_PAGES, needed),
  );
}
