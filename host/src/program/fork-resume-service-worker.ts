/**
 * The generator Worker's side of the kernel's fork resume generator
 * (`program/fork-resume-service.ts`): the generator, the modules it generated
 * lately, and the connected Workers. Engine-neutral: the Worker entries
 * (`program/node/fork-resume-service-worker.ts`, `-browser.ts`) pass it their
 * messages.
 */
import {
  FORK_RESUME_HEADER_BYTES,
  FORK_RESUME_LENGTH,
  FORK_RESUME_SEQUENCE,
  FORK_RESUME_STATE,
  FORK_RESUME_STATE_DONE,
  FORK_RESUME_STATUS,
  FORK_RESUME_STATUS_ERROR,
  FORK_RESUME_STATUS_LARGE,
  FORK_RESUME_STATUS_MODULE,
  FORK_RESUME_STATUS_NEED,
  FORK_RESUME_STATUS_SPLIT,
  forkResumePart,
  forkResumeShapeKey,
  type CapturedStack,
  type ForkResumeClientMessage,
  type ForkResumeServiceControl,
} from "./fork-resume-service.ts";
import type { ProgramBytes } from "../shared/program-bytes.ts";
import { startReader, type Reader } from "./wasm-reader.ts";
import { RetirementChecksRewriter, type ResumeCodeChecks } from "./retirement-checks.ts";
import { ForkResumeGenerator, type ForkResumeGeneratorSite } from "./fork-resume-generator.ts";

/** A module, or where the generator cuts the stack, or why it failed. */
type Generated = Uint8Array<ArrayBuffer> | readonly number[] | Error;
type Answer = Generated | { readonly need: string };

/** One connected Worker, as the generator Worker serves it. */
interface Client {
  readonly words: Int32Array;
  readonly window: Uint8Array;
  /** A module too long for the window, kept for the client's `fetch`. */
  large: { readonly sequence: number; readonly bytes: Uint8Array } | undefined;
}

/**
 * The generator Worker's side: the generator, the modules it generated
 * lately, and the connected Workers. Engine-neutral: the Worker entries
 * (`fork-resume-service-worker-*.ts`) pass it their messages.
 */
export class ForkResumeService {
  /** At most this many modules, and this many bytes of them, kept. */
  static readonly MODULES = 32;
  static readonly MODULE_BYTES = 32 * 1024 * 1024;
  #generator: ForkResumeGenerator | undefined;
  /** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Set on an engine
   * that needs retirement checks. */
  #retirementChecks: RetirementChecksRewriter | undefined;
  /** Generated modules, or the failure generating them, least recently used first. */
  readonly #modules = new Map<string, Generated>();
  #moduleBytes = 0;

  #readerModule: WebAssembly.Module | undefined;
  /** Kept, as a memory that is dropped counts until it is collected. */
  #reader: Reader | undefined;
  /** What the reader reads now. */
  #file: Uint8Array | undefined;
  /** The program whose names and lines the reader has. */
  #described: string | undefined;

  /** Handle a message from the kernel worker. */
  control(message: ForkResumeServiceControl): void {
    if (message.type === "init") {
      if (this.#generator !== undefined) throw new Error("fork resume generator Worker initialized twice");
      this.#generator = new ForkResumeGenerator(message.generator);
      this.#readerModule = message.reader;
      this.#retirementChecks = message.retirementChecks
        && new RetirementChecksRewriter(message.retirementChecks);
    } else if (message.type === "connect") {
      const client: Client = {
        words: new Int32Array(message.response, 0, FORK_RESUME_HEADER_BYTES / 4),
        window: new Uint8Array(message.response, FORK_RESUME_HEADER_BYTES),
        large: undefined,
      };
      message.port.addEventListener("message", (event: MessageEvent<ForkResumeClientMessage>) => {
        this.#serve(client, event.data);
      });
      message.port.start();
    }
  }

  /** The generator's memory maximum in pages, for diagnostics and tests. */
  get maximumPages(): number {
    return this.#generator?.maximumPages ?? 0;
  }

  #require(): ForkResumeGenerator {
    if (this.#generator === undefined) throw new Error("fork resume generator Worker is not initialized");
    return this.#generator;
  }

  #answer(client: Client, sequence: number, status: number, bytes: Uint8Array): void {
    const length = Math.min(bytes.byteLength, client.window.byteLength);
    client.window.set(bytes.subarray(0, length));
    this.#finish(client, sequence, status, length);
  }

  #finish(client: Client, sequence: number, status: number, length: number): void {
    Atomics.store(client.words, FORK_RESUME_STATUS, status);
    Atomics.store(client.words, FORK_RESUME_LENGTH, length);
    Atomics.store(client.words, FORK_RESUME_SEQUENCE, sequence);
    Atomics.store(client.words, FORK_RESUME_STATE, FORK_RESUME_STATE_DONE);
    Atomics.notify(client.words, FORK_RESUME_STATE);
  }

  #keep(shape: string, module: Generated): void {
    const size = (value: Generated | undefined) => (value instanceof Uint8Array ? value.byteLength : 0);
    this.#moduleBytes -= size(this.#modules.get(shape));
    this.#modules.delete(shape);
    this.#modules.set(shape, module);
    this.#moduleBytes += size(module);
    for (const [key, value] of this.#modules) {
      if (this.#modules.size <= ForkResumeService.MODULES && this.#moduleBytes <= ForkResumeService.MODULE_BYTES) break;
      if (key === shape) continue;
      this.#modules.delete(key);
      this.#moduleBytes -= size(value);
    }
  }

  /**
   * What the generator makes of a stack, from the cache or now; a missing
   * program's key when the generator does not hold one the stack crosses.
   */
  #module(
    stack: readonly string[],
    sites: readonly ForkResumeGeneratorSite[],
    label: string,
    checks: ResumeCodeChecks | undefined,
    continuationSites = false,
  ): Answer {
    const shape = forkResumeShapeKey(stack, sites, continuationSites)
      + (checks === undefined ? "" : checks === "grouped" ? " counted" : " checked");
    const cached = this.#modules.get(shape);
    if (cached !== undefined) {
      this.#modules.delete(shape);
      this.#modules.set(shape, cached);
      return cached;
    }
    const generator = this.#require();
    for (const key of stack) {
      if (!generator.has(key)) return { need: key };
    }
    let module: Generated;
    try {
      module = generator.generate(stack, sites, label, continuationSites);
      // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
      // Generated code repeats the program's own loops, from the program's
      // original bytes, so it needs checks of its own. It is made for any
      // process of the program and imports its channel's address. A failure
      // is a defect in the rewriter or the generator, and the resume that
      // asked reports it.
      if (checks !== undefined && module instanceof Uint8Array) {
        if (this.#retirementChecks === undefined) {
          throw new Error(`${label}: the fork resume generator has no retirement checks rewriter`);
        }
        module = this.#retirementChecks.rewrite(module, checks).bytes ?? module;
      }
    } catch (error) {
      module = error instanceof Error ? error : new Error(String(error));
    }
    this.#keep(shape, module);
    return module;
  }

  /** The packet for a captured stack, or undefined if its program is needed. */
  #namedStack(stack: CapturedStack, program: ProgramBytes | undefined): Uint8Array | undefined {
    if (stack.known && this.#described !== stack.key && program === undefined) return undefined;
    try {
      const { exports, memory, copy } = this.#reader ??= startReader(this.#readerModule!, () => this.#file!);
      if (stack.known && this.#described !== stack.key) {
        this.#described = undefined;
        this.#file = new Uint8Array(program!);
        if (exports.wr_debug(this.#file.byteLength) !== 0) throw new Error("the program's debug information is malformed");
        this.#described = stack.key;
      }
      const text = new TextEncoder().encode(stack.text);
      const at = exports.wr_text(text.byteLength) >>> 0;
      new Uint8Array(memory.buffer).set(text, at);
      const length = exports.wr_stack(
        text.byteLength, stack.known ? 1 : 0, stack.capacity, stack.maximumFrames,
      ) >>> 0;
      return copy(exports.wr_record(), new Uint8Array(length));
    } catch (error) {
      // After a trap its memory is in no known state.
      if (error instanceof WebAssembly.RuntimeError) this.#reader = this.#described = undefined;
      throw error;
    } finally {
      this.#file = undefined;
    }
  }

  #serve(client: Client, message: ForkResumeClientMessage): void {
    if (message.type === "program") {
      this.#generator?.add({ key: message.key, bytes: message.bytes });
    } else if (message.type === "prepare") {
      // Generate now if the generator holds every program; otherwise the
      // resume asks, and generates then.
      const generator = this.#generator;
      if (generator !== undefined && message.stack.every((key) => generator.has(key))) {
        const { stack, sites, label, checks } = message;
        const starts = this.#module(stack, sites, label, checks);
        if (Array.isArray(starts)) {
          starts.forEach((start, index) => {
            const part = forkResumePart(stack, sites, start, starts[index + 1]);
            this.#module(part.programs, part.sites, label, checks);
          });
        }
      }
    } else if (message.type === "generate") {
      let module: Answer;
      try {
        module = this.#module(
          message.stack, message.sites, message.label, message.checks, message.continuationSites,
        );
      } catch (error) {
        module = error instanceof Error ? error : new Error(String(error));
      }
      if (module instanceof Error) {
        this.#answer(client, message.sequence, FORK_RESUME_STATUS_ERROR, new TextEncoder().encode(module.message));
      } else if (!(module instanceof Uint8Array)) {
        if ("need" in module) {
          this.#answer(client, message.sequence, FORK_RESUME_STATUS_NEED, new TextEncoder().encode(module.need));
        } else {
          this.#answer(client, message.sequence, FORK_RESUME_STATUS_SPLIT, new Uint8Array(new Uint32Array(module).buffer));
        }
      } else if (module.byteLength <= client.window.byteLength) {
        client.large = undefined;
        this.#answer(client, message.sequence, FORK_RESUME_STATUS_MODULE, module);
      } else {
        client.large = { sequence: message.sequence, bytes: module };
        this.#finish(client, message.sequence, FORK_RESUME_STATUS_LARGE, module.byteLength);
      }
    } else if (message.type === "stack") {
      try {
        const packet = this.#namedStack(message.stack, message.program);
        if (packet === undefined) this.#finish(client, message.sequence, FORK_RESUME_STATUS_NEED, 0);
        else this.#answer(client, message.sequence, FORK_RESUME_STATUS_MODULE, packet);
      } catch (error) {
        this.#answer(client, message.sequence, FORK_RESUME_STATUS_ERROR,
          new TextEncoder().encode(error instanceof Error ? error.message : String(error)));
      }
    } else if (message.type === "fetch") {
      const large = client.large;
      client.large = undefined;
      if (large === undefined || large.bytes.byteLength !== message.buffer.byteLength) {
        this.#answer(
          client,
          message.sequence,
          FORK_RESUME_STATUS_ERROR,
          new TextEncoder().encode("fork resume generator: fetch without a matching large module"),
        );
        return;
      }
      new Uint8Array(message.buffer).set(large.bytes);
      this.#finish(client, message.sequence, FORK_RESUME_STATUS_MODULE, large.bytes.byteLength);
    }
  }
}
