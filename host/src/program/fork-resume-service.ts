/**
 * The kernel's fork resume generator Worker and its clients.
 *
 * One Worker per kernel generates the code that resumes an on-demand fork
 * program's saved stack (docs/plans/2026-12-18-on-demand-fork-resume-design.md,
 * "Shared generator"). It runs in its own Worker, not the kernel worker's,
 * so that generating a resume never delays another process's syscalls, and
 * it is one per kernel, not one per process Worker, so that a kernel holds
 * one generator memory and one index of each program however many of its
 * processes fork.
 *
 * A process or thread Worker connects at its first need: it makes a
 * `MessageChannel` and a small shared response buffer, and sends one end of
 * the channel and the buffer to the kernel worker (`fork_resume_connect`),
 * which starts the generator Worker if none runs and hands both on. Every
 * later message goes straight to the generator over the channel. A Worker
 * that needs a module posts its stack and waits on the response buffer, as
 * it waits for a syscall; the generator answers with the module's bytes, or
 * asks for a program it does not hold.
 *
 * A forking parent also posts its stack when it seals its capture
 * (`prepare`), before its fork syscall, and does not wait. The generator
 * then works while the kernel starts the child's Worker, and keeps the
 * bytes, so the parent's own resume and the child's find them.
 *
 * The same Worker names the frames of a stack that a program captures of itself
 * (`program/wasm-stack-capture.ts`), which is the same need: the program waits, no other
 * process must, and one Wasm memory serves the whole computer.
 *
 * WHY TypeScript: this file only carries stacks and bytes between Workers.
 * Generation is the Rust generator's (`program/fork-resume-generator.ts`); what to
 * resume is decided by the program's frames.
 */
import type { ProgramBytes } from "../shared/program-bytes.ts";
import { resumeCodeChecks } from "./retirement-checks.ts";
import type {
  ForkResumeGeneratorProgram,
  ForkResumeGeneratorSite,
} from "./fork-resume-generator.ts";

/** Response buffer words (`Int32Array` indices). */
export const FORK_RESUME_STATE = 0;
export const FORK_RESUME_STATUS = 1;
export const FORK_RESUME_LENGTH = 2;
export const FORK_RESUME_SEQUENCE = 3;
/** Set by the kernel worker when it cannot serve the channel; the window
 * then holds why. */
const REFUSED = 4;
/** Bytes before the response window. */
export const FORK_RESUME_HEADER_BYTES = 32;
/**
 * The response window: a module up to this long comes back in one answer;
 * a longer one is copied into a buffer of its own size (`fetch`). Fixed, so
 * no buffer declares a growable maximum (JavaScriptCore charges declared
 * maxima).
 */
export const FORK_RESUME_RESPONSE_WINDOW = 128 * 1024;
export const FORK_RESUME_RESPONSE_BYTES = FORK_RESUME_HEADER_BYTES + FORK_RESUME_RESPONSE_WINDOW;

export const FORK_RESUME_STATE_WAITING = 1;
export const FORK_RESUME_STATE_DONE = 2;
/** The window holds the module. */
export const FORK_RESUME_STATUS_MODULE = 0;
/** The window holds the key of a program the generator needs. */
export const FORK_RESUME_STATUS_NEED = 1;
/** The window holds an error message. */
export const FORK_RESUME_STATUS_ERROR = 2;
/** The module is `FORK_RESUME_LENGTH` bytes, more than the window holds. */
export const FORK_RESUME_STATUS_LARGE = 3;
/** The window holds the place of the first site of each part the generator
 * cuts the stack into, `FORK_RESUME_LENGTH` bytes of u32. */
export const FORK_RESUME_STATUS_SPLIT = 4;

/** How long a waiting Worker sleeps before it checks the generator is alive. */
const LIVENESS_MS = 1000;

/** The kernel worker's word of generator failures (`Int32Array` index). */
const STATUS_FAILURES = 0;
/** Bytes of the kernel worker's status buffer. */
export const FORK_RESUME_STATUS_BYTES = 4;

/** What the kernel worker sends the generator Worker. */
export type ForkResumeServiceControl =
  | {
      readonly type: "init";
      readonly generator: WebAssembly.Module;
      /** The kernel's reader of Wasm files (`wasm-reader.ts`). */
      readonly reader: WebAssembly.Module;
      /** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Adds retirement
       * checks to generated code (`program/retirement-checks.ts`). */
      readonly retirementChecks?: WebAssembly.Module;
    }
  | { readonly type: "connect"; readonly port: MessagePort; readonly response: SharedArrayBuffer };

/** A stack that a program captured, to make a packet of. */
export interface CapturedStack {
  /** Names the program, of which `program` is the bytes. */
  readonly key: string;
  /** What the engine says of the stack. */
  readonly text: string;
  /** Whether each frame of Wasm is the program's, and no library's. */
  readonly known: boolean;
  readonly version: 1 | 2;
  /** At most as many bytes as the response window has. */
  readonly capacity: number;
  readonly maximumFrames: number;
}

/** What a process or thread Worker sends the generator over its channel. */
export type ForkResumeClientMessage =
  | {
      readonly type: "program";
      readonly key: string;
      readonly bytes: Uint8Array;
    }
  | {
      readonly type: "generate";
      readonly sequence: number;
      readonly stack: readonly string[];
      readonly sites: readonly ForkResumeGeneratorSite[];
      readonly continuationSites: boolean;
      /** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Add retirement
       * checks (`resumeCodeChecks` in program/retirement-checks.ts). */
      readonly checks: { readonly wide: boolean } | undefined;
      readonly label: string;
    }
  | {
      readonly type: "prepare";
      readonly stack: readonly string[];
      readonly sites: readonly ForkResumeGeneratorSite[];
      readonly checks: { readonly wide: boolean } | undefined;
      readonly label: string;
    }
  | {
      readonly type: "stack";
      readonly sequence: number;
      readonly stack: CapturedStack;
      /** Left out at first: the service often knows the program. */
      readonly program: ProgramBytes | undefined;
    }
  | { readonly type: "fetch"; readonly sequence: number; readonly buffer: SharedArrayBuffer };

/** What a process or thread Worker sends the kernel worker to connect. */
export interface ForkResumeConnectMessage {
  readonly type: "fork_resume_connect";
  readonly pid: number;
  readonly port: MessagePort;
  readonly response: SharedArrayBuffer;
}

/**
 * The key one generated module is cached by: the stack's programs and its
 * sites, and whether it resumes that stack or holds the sites' functions for
 * a continuation site table. Generated code depends on nothing else (crates/fork-resume reads
 * nothing else from a frame when generating), so one module resumes every
 * stack with this key.
 */
export function forkResumeShapeKey(
  stack: readonly string[],
  sites: readonly ForkResumeGeneratorSite[],
  continuationSites = false,
): string {
  const kind = continuationSites ? "sites " : "";
  return `${stack.join(",")}|${kind}${sites.map(({ program, ordinal, call }) => `${program}:${ordinal}.${call}`).join(" ")}`;
}

/**
 * The part of a stack from site `start` up to `end`, as a stack of its own:
 * its sites name their programs by the order the part reaches them.
 */
export function forkResumePart<Program>(
  programs: readonly Program[],
  sites: readonly ForkResumeGeneratorSite[],
  start: number,
  end: number | undefined,
): { readonly programs: readonly Program[]; readonly sites: readonly ForkResumeGeneratorSite[] } {
  const reached: number[] = [];
  const own = sites.slice(start, end).map(({ program, ordinal, call }) => {
    if (!reached.includes(program)) reached.push(program);
    return { program: reached.indexOf(program), ordinal, call };
  });
  return { programs: reached.map((program) => programs[program]!), sites: own };
}

/** A program a stack crosses, as a client holds it. */
export type ForkResumeClientProgram = ForkResumeGeneratorProgram;

/** One stack to generate for: its programs by first appearance and its sites. */
export interface ForkResumeClientStack {
  readonly programs: readonly ForkResumeClientProgram[];
  readonly sites: readonly ForkResumeGeneratorSite[];
  /** Generate a function per site for the one program's site table instead. */
  readonly continuationSites?: boolean;
}

interface Channel {
  readonly port: MessagePort;
  readonly words: Int32Array;
  readonly window: Uint8Array;
  /** The kernel worker's failure count when this channel connected. */
  readonly failures: number;
  /** Programs sent on this channel. */
  readonly sent: Set<string>;
}

/**
 * A process or thread Worker's side of the generator: connects at its
 * first use, then sends stacks and waits for modules.
 */
export class ForkResumeServiceClient {
  readonly #connect: (port: MessagePort, response: SharedArrayBuffer) => void;
  readonly #status: Int32Array;
  #channel: Channel | undefined;
  #sequence = 0;

  readonly #responseBytes: number;

  /**
   * `connect` hands the generator end of a new channel and its response
   * buffer to the kernel worker. `status` is the kernel worker's status
   * buffer, through which it reports that the generator Worker failed.
   * `responseBytes` sizes the response buffer; the kernel worker accepts
   * only {@link FORK_RESUME_RESPONSE_BYTES}, and tests pass less to reach
   * the fetch path with small modules.
   */
  constructor(
    connect: (port: MessagePort, response: SharedArrayBuffer) => void,
    status: SharedArrayBuffer,
    responseBytes = FORK_RESUME_RESPONSE_BYTES,
  ) {
    this.#connect = connect;
    this.#status = new Int32Array(status);
    this.#responseBytes = responseBytes;
  }

  #open(): Channel {
    if (this.#channel !== undefined) return this.#channel;
    const { port1, port2 } = new MessageChannel();
    // Node: this end never listens, so it must not keep the Worker running
    // after its program has ended.
    (port1 as { unref?: () => void }).unref?.();
    const response = new SharedArrayBuffer(this.#responseBytes);
    const failures = Atomics.load(this.#status, STATUS_FAILURES);
    this.#connect(port2, response);
    this.#channel = {
      port: port1,
      words: new Int32Array(response, 0, FORK_RESUME_HEADER_BYTES / 4),
      window: new Uint8Array(response, FORK_RESUME_HEADER_BYTES),
      failures,
      sent: new Set(),
    };
    return this.#channel;
  }

  #send(channel: Channel, program: ForkResumeClientProgram): void {
    channel.port.postMessage({
      type: "program",
      key: program.key,
      bytes: program.bytes,
    } satisfies ForkResumeClientMessage);
    channel.sent.add(program.key);
  }

  /**
   * Ask for `stack`'s module without waiting, so that it is ready when a
   * resume needs it. Sends the programs this channel has not sent.
   */
  prepare(stack: ForkResumeClientStack, label: string): void {
    const channel = this.#open();
    for (const program of stack.programs) {
      if (!channel.sent.has(program.key)) this.#send(channel, program);
    }
    channel.port.postMessage({
      type: "prepare",
      stack: stack.programs.map(({ key }) => key),
      sites: stack.sites,
      checks: resumeCodeChecks(),
      label,
    } satisfies ForkResumeClientMessage);
  }

  /** Wait for the answer to request `sequence`. */
  #wait(channel: Channel, sequence: number, label: string): void {
    for (;;) {
      if (
        Atomics.load(channel.words, FORK_RESUME_STATE) === FORK_RESUME_STATE_DONE
        && Atomics.load(channel.words, FORK_RESUME_SEQUENCE) === sequence
      ) {
        return;
      }
      if (Atomics.load(channel.words, REFUSED) !== 0) {
        this.#channel = undefined;
        channel.port.close();
        throw new Error(`${label}: ${this.#text(channel)}`);
      }
      if (Atomics.load(this.#status, STATUS_FAILURES) !== channel.failures) {
        // The next request connects to the generator the kernel starts next.
        this.#channel = undefined;
        channel.port.close();
        throw new Error(`${label}: the fork resume generator Worker failed while generating`);
      }
      Atomics.wait(channel.words, FORK_RESUME_STATE, FORK_RESUME_STATE_WAITING, LIVENESS_MS);
    }
  }

  #request(channel: Channel, message: (sequence: number) => ForkResumeClientMessage, label: string): number {
    const sequence = ++this.#sequence;
    Atomics.store(channel.words, FORK_RESUME_STATE, FORK_RESUME_STATE_WAITING);
    channel.port.postMessage(message(sequence));
    this.#wait(channel, sequence, label);
    return Atomics.load(channel.words, FORK_RESUME_STATUS);
  }

  #text(channel: Channel): string {
    const length = Math.min(Atomics.load(channel.words, FORK_RESUME_LENGTH), channel.window.byteLength);
    return new TextDecoder().decode(channel.window.slice(0, length));
  }


  /**
   * The module that resumes `stack`, generated or from the generator's cache,
   * or the places where the generator cuts the stack into parts to ask for.
   */
  generate(stack: ForkResumeClientStack, label: string): Uint8Array<ArrayBuffer> | readonly number[] {
    const keys = stack.programs.map(({ key }) => key);
    // Each program may be asked for once, after which the generator holds it.
    for (let asked = 0; asked <= stack.programs.length; asked += 1) {
      const channel = this.#open();
      const status = this.#request(channel, (sequence) => ({
        type: "generate",
        sequence,
        stack: keys,
        sites: stack.sites,
        continuationSites: stack.continuationSites === true,
        checks: resumeCodeChecks(),
        label,
      }), label);
      if (status === FORK_RESUME_STATUS_MODULE) {
        return channel.window.slice(0, Atomics.load(channel.words, FORK_RESUME_LENGTH));
      }
      if (status === FORK_RESUME_STATUS_SPLIT) {
        const bytes = channel.window.slice(0, Atomics.load(channel.words, FORK_RESUME_LENGTH));
        return [...new Uint32Array(bytes.buffer)];
      }
      if (status === FORK_RESUME_STATUS_ERROR) throw new Error(this.#text(channel));
      if (status === FORK_RESUME_STATUS_NEED) {
        const key = this.#text(channel);
        const program = stack.programs.find((candidate) => candidate.key === key);
        if (program === undefined) {
          throw new Error(`${label}: the fork resume generator asked for program ${key}, not on the stack`);
        }
        this.#send(channel, program);
        continue;
      }
      if (status === FORK_RESUME_STATUS_LARGE) {
        const length = Atomics.load(channel.words, FORK_RESUME_LENGTH);
        const buffer = new SharedArrayBuffer(length);
        const fetched = this.#request(channel, (sequence) => ({ type: "fetch", sequence, buffer }), label);
        if (fetched === FORK_RESUME_STATUS_ERROR) throw new Error(this.#text(channel));
        if (fetched !== FORK_RESUME_STATUS_MODULE || Atomics.load(channel.words, FORK_RESUME_LENGTH) !== length) {
          throw new Error(`${label}: the fork resume generator returned a ${length}-byte module inconsistently`);
        }
        return new Uint8Array(buffer).slice();
      }
      throw new Error(`${label}: the fork resume generator answered with status ${status}`);
    }
    throw new Error(`${label}: the fork resume generator kept asking for programs`);
  }

  /** The packet of `kandelo.stack.v1` or `.v2` for a captured stack. */
  namedStack(stack: CapturedStack, program: () => ProgramBytes): Uint8Array {
    for (const bytes of [undefined, program]) {
      const channel = this.#open();
      const status = this.#request(channel, (sequence) => ({
        type: "stack", sequence, stack, program: bytes?.(),
      }), "stack capture");
      if (status === FORK_RESUME_STATUS_MODULE) {
        return channel.window.slice(0, Atomics.load(channel.words, FORK_RESUME_LENGTH));
      }
      if (status !== FORK_RESUME_STATUS_NEED) throw new Error(this.#text(channel));
    }
    throw new Error("stack capture: the generator Worker asked twice for the program");
  }

  /** Close the channel; a later request connects again. */
  close(): void {
    this.#channel?.port.close();
    this.#channel = undefined;
  }
}

/** The generator Worker as the kernel worker sees it. */
export interface ForkResumeServiceWorker {
  postMessage(message: ForkResumeServiceControl, transfer?: Transferable[]): void;
  /** `failed` is called once if the Worker errors or exits. */
  onFailure(failed: (reason: string) => void): void;
  terminate(): void;
}

/**
 * The kernel worker's handle on its generator Worker: starts it at the
 * first connection, hands it each connecting Worker's channel, and when it
 * fails, tells the waiting Workers (through the status buffer every
 * launched Worker gets) and starts a new one at the next connection.
 */
export class ForkResumeServiceHost {
  readonly #create: (() => ForkResumeServiceWorker) | undefined;
  readonly #generator: () => WebAssembly.Module;
  readonly #reader: () => WebAssembly.Module;
  readonly #retirementChecks: () => WebAssembly.Module | undefined;
  readonly #status = new SharedArrayBuffer(FORK_RESUME_STATUS_BYTES);
  #worker: ForkResumeServiceWorker | undefined;

  /**
   * `create` starts a generator Worker; undefined on a host that has none,
   * whose connections fail. `generator` is the kernel's generator module,
   * `reader` its reader of Wasm files,
   * and `retirementChecks` its rewriter where the engine needs one.
   */
  constructor(
    create: (() => ForkResumeServiceWorker) | undefined,
    generator: () => WebAssembly.Module,
    reader: () => WebAssembly.Module,
    retirementChecks: () => WebAssembly.Module | undefined = () => undefined,
  ) {
    this.#create = create;
    this.#generator = generator;
    this.#reader = reader;
    this.#retirementChecks = retirementChecks;
  }

  /** The status buffer each launched Worker gets (`forkResumeStatus`). */
  get status(): SharedArrayBuffer {
    return this.#status;
  }

  /** Whether a generator Worker runs. */
  get running(): boolean {
    return this.#worker !== undefined;
  }

  /** Hand a Worker's channel to the generator, starting it if needed. */
  connect(message: Pick<ForkResumeConnectMessage, "port" | "response">): void {
    if (this.#create === undefined) {
      refuseForkResumeChannel(message.response, "this host runs no fork resume generator Worker");
      message.port.close();
      return;
    }
    let worker = this.#worker;
    if (worker === undefined) {
      worker = this.#create();
      const started = worker;
      started.onFailure(() => {
        if (this.#worker !== started) return;
        this.#worker = undefined;
        const words = new Int32Array(this.#status);
        Atomics.add(words, STATUS_FAILURES, 1);
        Atomics.notify(words, STATUS_FAILURES);
        started.terminate();
      });
      started.postMessage({
        type: "init",
        generator: this.#generator(),
        reader: this.#reader(),
        retirementChecks: this.#retirementChecks(),
      });
      this.#worker = worker;
    }
    worker.postMessage({ type: "connect", port: message.port, response: message.response }, [message.port]);
  }

  /** Stop the generator Worker. */
  terminate(): void {
    const worker = this.#worker;
    this.#worker = undefined;
    worker?.terminate();
  }
}

/**
 * Refuse the channel whose response buffer is `response`: its Worker's
 * waiting request, and any later one on it, fails with `why`.
 */
export function refuseForkResumeChannel(response: SharedArrayBuffer, why: string): void {
  const words = new Int32Array(response, 0, FORK_RESUME_HEADER_BYTES / 4);
  const window = new Uint8Array(response, FORK_RESUME_HEADER_BYTES);
  const text = new TextEncoder().encode(why).subarray(0, window.byteLength);
  window.set(text);
  Atomics.store(words, FORK_RESUME_LENGTH, text.byteLength);
  Atomics.store(words, REFUSED, 1);
  Atomics.notify(words, FORK_RESUME_STATE);
}
