/**
 * What the package does not give to its users.
 *
 * `NodeKernelHost` and `BrowserKernel` have what somebody needs who runs
 * Kandelo in an application of their own. Behind each is a machine with much
 * more: what our pages, tools and tests use. This gives it to them. The package
 * does not export this file, so all of it can change at any time.
 */
import type { BrowserKernel, BrowserMachine } from "./browser-kernel-host";
import type { MachineHost } from "./machine-host";
import type { NodeKernelHost, NodeMachine } from "./node-kernel-host";

const machines = new WeakMap<object, MachineHost<any>>();

/** For the constructors of the two classes. */
export function setMachine(computer: object, machine: MachineHost<any>): void {
  machines.set(computer, machine);
}

export function internals(computer: BrowserKernel): BrowserMachine;
export function internals(computer: NodeKernelHost): NodeMachine;
export function internals(computer: object): MachineHost<any>;
export function internals(computer: object): MachineHost<any> {
  const machine = machines.get(computer);
  if (machine === undefined) throw new TypeError("not a computer, or one of another copy of this module");
  return machine;
}
