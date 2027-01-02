/**
 * The requests of whoever owns the computer on their way through the kernel
 * Worker: records to the kernel, piece by piece, and answers back. Only the
 * kernel reads them (`runtime_core::computer_request`).
 */
import { ownerProgramAnswer } from "./exec-target";
import { ERRNO, COMPUTER_REQUEST_WIRE } from "../generated/abi";
import type { KernelEntries, KernelWorkerEntryContext } from "./entries";
import { validateKernelScratchRegionOwnership } from "./scratch";
import { encodeComputerRequest, COMPUTER_REQUEST, ComputerRequestError, type ComputerAnswerListener } from "../shared/request-record";

/** Where the kernel finds the bytes of a program that is no file. */
interface ProgramImages {
  addProgram(image: Uint8Array): bigint;
  dropProgram(handle: bigint): void;
}

/** One that goes on. */
interface Request {
  readonly listener: ComputerAnswerListener;
  /** What the kernel has not yet taken of the record. */
  unsent?: Uint8Array;
  /** This Worker asked, and hears the answer before it does what follows. */
  readonly own: boolean;
}

export class OwnerRequests {
  readonly #entries: KernelEntries;
  readonly #images: () => ProgramImages;
  readonly #requests = new Map<number, Request>();
  #ownRequests = 0;

  constructor(entries: KernelEntries, images: () => ProgramImages) {
    this.#entries = entries;
    this.#images = images;
  }

  /** Pass a request of the page to the kernel, and the pieces of its answer to
   * `listener`. */
  pass(id: number, record: Uint8Array, listener: ComputerAnswerListener): void {
    this.#begin(id, { listener, unsent: record, own: false });
  }

  /** Nobody wants more of the answer to request `id`. */
  end(id: number): void {
    this.#entries.run("end a computer request", ({ instance }) => {
      this.#requests.delete(id);
      (instance.exports.kernel_computer_request_end as (id: number) => void)(id);
      return undefined;
    });
  }

  /** The kernel has more to say about request `id`, or can take more of it. */
  progress(id: number): void {
    this.#entries.run("computer request progress", (entry) => {
      this.#goOn(id, entry, false);
      return undefined;
    });
  }

  /** Ask for this Worker what the computer's owner could ask. */
  ask(kind: number, name: string, values?: readonly number[], body?: Uint8Array): Promise<Uint8Array[]> {
    const all: Uint8Array[] = [];
    return new Promise((resolve, reject) => {
      this.#begin(this.#ownNumber(), {
        unsent: encodeComputerRequest(kind, name, values, body), own: false,
        listener: (pieces, end) => {
          all.push(...pieces);
          if (end === 0) resolve(all);
          else if (end !== undefined) reject(new ComputerRequestError(`computer request failed: ${name} (errno ${end})`, end));
        },
      });
    });
  }

  /**
   * Have the kernel run a program for the computer's owner: the computer's file
   * `path`, or `image`, whose bytes must not change. `made` hears the number of
   * the process. Resolves when the program is about to run, and rejects with why
   * it cannot; then its process is gone.
   */
  runProgram(path: string, image: Uint8Array | undefined, order: Uint8Array, made: (pid: number) => void): Promise<void> {
    const handle = image && this.#images().addProgram(image);
    return new Promise((resolve, reject) => {
      this.#begin(this.#ownNumber(), {
        unsent: encodeComputerRequest(COMPUTER_REQUEST.runProgram, path, [handle ?? 0, order.byteLength], order), own: true,
        listener: ownerProgramAnswer(made, (pid, refusal) => {
          // It is the kernel's from the moment there is a process.
          if (pid === undefined && handle !== undefined) this.#images().dropProgram(handle);
          if (refusal) reject(refusal); else resolve();
        }),
      });
    });
  }

  /** The number of a request of this Worker. The page counts from 1 and does not
   * come this far. */
  #ownNumber(): number {
    return COMPUTER_REQUEST_WIRE.firstHostRequest + (this.#ownRequests++ & 0x7fff_ffff);
  }

  #begin(id: number, request: Request): void {
    this.#entries.run("computer request", (entry) => {
      this.#requests.set(id, request);
      this.#goOn(id, entry, true);
      return undefined;
    });
  }

  /**
   * Hand the kernel what is left of a request, and take what there is of its
   * answer. After a notice the kernel is asked first (`send` is false), and
   * returns 0 if it can take more of the record.
   */
  #goOn(id: number, entry: KernelWorkerEntryContext, send: boolean): void {
    const request = this.#requests.get(id);
    if (request === undefined) return;
    const pieces: Uint8Array<ArrayBuffer>[] = [];
    let end: number | undefined;
    const { scratch, instance } = this.#entries.memory();
    const { region } = validateKernelScratchRegionOwnership(scratch, instance, "computer request scratch");
    const { capacity } = region;
    region.withLease((lease) => {
      for (;;) {
        const piece = send ? request.unsent?.subarray(0, capacity) : undefined;
        let result: number;
        if (piece === undefined) {
          result = lease.invokeKernelExportScoped(entry.scope, "kernel_computer_answer",
            [id, lease.exportPointer(0, capacity), capacity]);
        } else {
          lease.copyFrom(piece, 0, 0, piece.byteLength);
          result = lease.invokeKernelExportScoped(entry.scope, "kernel_computer_request",
            [id, piece.byteLength, lease.exportPointer(0, capacity), capacity]);
          const { unsent } = request;
          request.unsent = unsent!.byteLength > capacity ? unsent!.subarray(capacity) : undefined;
        }
        if (result < 0) {
          if (result !== -ERRNO.EAGAIN) end = -result;
          return;
        }
        send = true;
        const count = result & ~COMPUTER_REQUEST_WIRE.last;
        if (count > 0) pieces.push(lease.copyOut(0, count));
        if (count !== result) {
          end = 0;
          return;
        }
      }
    });
    if (end !== undefined) this.#requests.delete(id);
    if (pieces.length === 0 && end === undefined) return;
    const tell = (): undefined => { request.listener(pieces, end); };
    if (request.own) entry.deferProtocolEffect(tell); else entry.deferObserverEffect(tell);
  }
}
