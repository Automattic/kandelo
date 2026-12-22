// Messages between the kernel Worker and the Worker supervisor
// (host/src/worker-supervisor.ts), over the MessageChannel the host joins
// them with. docs/in-thread-kernel.md "The Worker supervisor" describes the
// design.
//
// WHY JavaScript: Worker creation, ports and termination are host Worker
// management, which only the JavaScript hosts can do (Implementation
// Language Contract). The kernel lock's semantics stay in Rust; the
// supervisor only calls the kernel's lock-observer exports.

import type { DirectKernelPreparation } from "./kernel-worker";

/** In-thread kernel identity of a supervised Worker, from its init's or grouped launch's `direct`. */
export interface SupervisedWorkerDirect {
  /** The Worker's owner id: its thread's kernel lock identity. */
  owner: number;
  /** Web Lock the Worker holds while it can run kernel code. */
  lifeLock: string;
}

export type KernelToSupervisorMessage =
  /** What spares and the supervisor's own lock observer instantiate. */
  | { type: "prepare"; preparation: DirectKernelPreparation }
  /**
   * Start (or take a spare for) Worker `id` and give it `port`, the Worker's
   * end of its channel from the kernel Worker. Its init and every later
   * kernel message arrive on that channel, never through the supervisor
   * (`KernelPortMessage`).
   */
  | { type: "create"; id: number; port: MessagePort; direct?: SupervisedWorkerDirect }
  /**
   * Worker `id` was created without its in-thread kernel identity and is
   * about to receive it: a grouped Worker is created with a preparation and
   * gets its init in a later launch message. Sent before that launch.
   */
  | { type: "attach"; id: number; direct: SupervisedWorkerDirect }
  /** Terminate Worker `id` once it holds no kernel lock. */
  | { type: "terminate"; id: number }
  /** The machine is shutting down: end the spare Workers; answered by `disposed`. */
  | { type: "dispose" };

export type SupervisorToKernelMessage =
  /** Worker `id` posted `message`. */
  | { type: "message"; id: number; message: unknown }
  | { type: "error"; id: number; message: string; name?: string; stack?: string }
  | { type: "exit"; id: number; code: number }
  /** The terminate requested for `id` finished. */
  | { type: "terminated"; id: number; code: number }
  /** Every spare Worker has ended (the answer to `dispose`). */
  | { type: "disposed" };

/**
 * A process Worker's own message to the supervisor, never relayed: it holds
 * its life lock now (see `holdWorkerLifeLock`).
 */
export interface LifeLockHeldMessage {
  type: "kandelo_life_lock_held";
}

export function isLifeLockHeldMessage(value: unknown): value is LifeLockHeldMessage {
  return typeof value === "object" && value !== null
    && (value as { type?: unknown }).type === "kandelo_life_lock_held";
}

/**
 * [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] A process
 * Worker's own message to the supervisor, never relayed: every instance it
 * held on a shared memory has been collected, so ending it now cannot crash
 * the page (wasm-instance-retention.ts). It follows the terminal fence.
 */
export interface InstancesDrainedMessage {
  type: "kandelo_instances_drained";
}

export function isInstancesDrainedMessage(value: unknown): value is InstancesDrainedMessage {
  return typeof value === "object" && value !== null
    && (value as { type?: unknown }).type === "kandelo_instances_drained";
}

/**
 * The supervisor's first message to a Worker it starts or takes from its
 * spares: the Worker's end of its channel from the kernel Worker. The init
 * and every later kernel message arrive on `port`; the Worker's own messages
 * still go to its parent, the supervisor, which relays them in order with
 * the Worker's error and exit.
 *
 * WHY a channel of its own: a realm that receives a process init holds that
 * process's `WebAssembly.Memory` until it collects the message, and the
 * supervisor allocates so little that it rarely collects. On
 * JavaScriptCore every such memory keeps its whole maximum (1 GiB) reserved
 * until each of its objects in every realm is collected, so the memories of
 * processes long ended stayed reserved in the supervisor until no new
 * process memory could be constructed (`fork: Out of memory` while a
 * WordPress machine started). Elsewhere a memory held this way keeps its
 * pages allocated until the supervisor collects it. Over this channel the
 * supervisor never receives a process memory.
 */
export interface KernelPortMessage {
  type: "kandelo_kernel_port";
  port: MessagePort;
}

export function isKernelPortMessage(value: unknown): value is KernelPortMessage {
  return typeof value === "object" && value !== null
    && (value as { type?: unknown }).type === "kandelo_kernel_port";
}

/** The browser supervisor's first message (it runs in the process Worker entry). */
export interface BrowserSupervisorInit {
  type: "kandelo_worker_supervisor";
  workerEntryUrl: string;
  port: MessagePort;
}

export function isBrowserSupervisorInit(value: unknown): value is BrowserSupervisorInit {
  return typeof value === "object" && value !== null
    && (value as { type?: unknown }).type === "kandelo_worker_supervisor";
}
