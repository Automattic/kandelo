import { SIGFPE, SIGILL, SIGSEGV } from "../../src/program/trap-signals";

/**
 * What `fixtures/crash-each-way.c` prints when every crash ends its program.
 *
 * Known gap: a translated program in a memory group checks its addresses
 * itself and traps with `unreachable`, so a bad address is `SIGILL` there.
 */
export function crashEachWayOutput(grouped: boolean): string {
  const badAddress = grouped ? SIGILL : SIGSEGV;
  return ["main", "thread"].flatMap((where) => [
    ["bad pointer", badAddress],
    ["unaligned atomic", badAddress],
    ["stack overflow", SIGSEGV],
    ["divide by zero", SIGFPE],
    ["smallest integer / -1", SIGFPE],
    ["NaN to integer", SIGFPE],
    ["trap", SIGILL],
  ].map(([way, signal]) => `${where}, ${way}: signal ${signal}\n`)).join("");
}
