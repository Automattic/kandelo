/**
 * What the package does not give to its users.
 *
 * `NodeComputer` and `BrowserComputer` have what somebody needs who runs
 * Kandelo in an application of their own. Behind each is much more: what our
 * pages, tools and tests use. This gives it to them. The package
 * does not export this file, so all of it can change at any time.
 */
import type { BrowserComputer, BrowserComputerInternals } from "./browser/computer";
import type { ComputerInternals } from "./computer-internals";
import type { NodeComputer, NodeComputerInternals } from "./node/computer";

const known = new WeakMap<object, ComputerInternals<any>>();

/** For the constructors of the two classes. */
export function setInternals(computer: object, its: ComputerInternals<any>): void {
  known.set(computer, its);
}

export function internals(computer: BrowserComputer): BrowserComputerInternals;
export function internals(computer: NodeComputer): NodeComputerInternals;
export function internals(computer: object): ComputerInternals<any>;
export function internals(computer: object): ComputerInternals<any> {
  const its = known.get(computer);
  if (its === undefined) throw new TypeError("not a computer, or one of another copy of this module");
  return its;
}
