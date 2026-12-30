/**
 * What the package does not give to its users.
 *
 * `NodeComputer` and `BrowserComputer` have what somebody needs who runs
 * Kandelo in an application of their own. Behind each is a machine with much
 * more: what our pages, tools and tests use. This gives it to them. The package
 * does not export this file, so all of it can change at any time.
 */
import type { BrowserComputer, BrowserMachine } from "./browser/computer";
import type { Machine } from "./machine";
import type { NodeComputer, NodeMachine } from "./node/computer";

const machines = new WeakMap<object, Machine<any>>();

/** For the constructors of the two classes. */
export function setMachine(computer: object, machine: Machine<any>): void {
  machines.set(computer, machine);
}

export function internals(computer: BrowserComputer): BrowserMachine;
export function internals(computer: NodeComputer): NodeMachine;
export function internals(computer: object): Machine<any>;
export function internals(computer: object): Machine<any> {
  const machine = machines.get(computer);
  if (machine === undefined) throw new TypeError("not a computer, or one of another copy of this module");
  return machine;
}
