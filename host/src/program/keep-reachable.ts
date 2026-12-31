/**
 * Hold objects that must stay reachable although no code reads them again.
 *
 * WHY a module variable is not enough: production bundles drop a variable
 * that is only ever written, together with what it held. The bundler is
 * right to, because garbage collection is not something a program can
 * observe through that variable. An unbundled development server keeps the
 * variable, so the loss appears only in the built app. It silently ended the
 * instance drain's registry (program/wasm-instance-retention.ts), and with it every
 * report the drain waits for.
 *
 * What is held here hangs off `globalThis`, where any code in the realm could
 * read it, so no correct bundler or engine may drop it.
 *
 * WHY JavaScript: it holds JavaScript objects against the JavaScript
 * engine's garbage collector (Implementation Language Contract).
 */
const KEPT = Symbol.for("kandelo.keepReachable");

const kept = ((globalThis as { [KEPT]?: Map<string, unknown> })[KEPT] ??= new Map());

/**
 * Keep `value` reachable for this realm's life, or until the next call for
 * `slot`. `undefined` lets go of what the slot held.
 */
export function keepReachable(slot: string, value: unknown): void {
  if (value === undefined) kept.delete(slot);
  else kept.set(slot, value);
}

/** @internal What `slot` holds, for tests. */
export function keptReachable(slot: string): unknown {
  return kept.get(slot);
}
