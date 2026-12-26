/**
 * The generator Worker's side of the kernel's fork resume generator
 * (`fork-resume-service.ts`): the generator, the modules it generated
 * lately, and the connected Workers. Engine-neutral: the Worker entries
 * (`fork-resume-service-worker-node.ts`, `-browser.ts`) pass it their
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
  forkResumeShapeKey,
  type ForkResumeClientMessage,
  type ForkResumeServiceControl,
} from "./fork-resume-service.ts";
import { RetirementChecksRewriter } from "./retirement-checks.ts";
import { ForkResumeGenerator, type ForkResumeGeneratorSite } from "./fork-resume-generator.ts";

type Answer = Uint8Array<ArrayBuffer> | Error | { readonly need: string };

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
  readonly #modules = new Map<string, Uint8Array<ArrayBuffer> | Error>();
  #moduleBytes = 0;
  /** Programs the generator refused, with why. */
  readonly #refused = new Map<string, string>();

  /** Handle a message from the kernel worker. */
  control(message: ForkResumeServiceControl): void {
    if (message.type === "init") {
      if (this.#generator !== undefined) throw new Error("fork resume generator Worker initialized twice");
      this.#generator = new ForkResumeGenerator(message.generator);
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

  #keep(shape: string, module: Uint8Array<ArrayBuffer> | Error): void {
    const size = (value: Uint8Array | Error | undefined) => (value instanceof Uint8Array ? value.byteLength : 0);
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
   * The module for a stack, from the cache or generated now; a missing
   * program's key when the generator does not hold one the stack crosses.
   */
  #module(
    stack: readonly string[],
    sites: readonly ForkResumeGeneratorSite[],
    label: string,
    checks: { readonly wide: boolean } | undefined,
    continuationSites = false,
  ): Answer {
    const shape = forkResumeShapeKey(stack, sites, continuationSites)
      + (checks === undefined ? "" : " checked");
    const cached = this.#modules.get(shape);
    if (cached !== undefined) {
      this.#modules.delete(shape);
      this.#modules.set(shape, cached);
      return cached;
    }
    const generator = this.#require();
    for (const key of stack) {
      const refused = this.#refused.get(key);
      if (refused !== undefined) return new Error(refused);
      if (!generator.has(key)) return { need: key };
    }
    let module: Uint8Array<ArrayBuffer> | Error;
    try {
      module = generator.generate(stack, sites, label, continuationSites);
      // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
      // Generated code repeats the program's own loops, from the program's
      // original bytes, so it needs checks of its own. It is made for any
      // process of the program and imports its channel's address. A failure
      // is a defect in the rewriter or the generator, and the resume that
      // asked reports it.
      if (checks !== undefined) {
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

  #serve(client: Client, message: ForkResumeClientMessage): void {
    if (message.type === "program") {
      try {
        this.#require().add(
          { key: message.key, module: message.module, bytes: message.bytes },
          `fork resume generator`,
        );
        this.#refused.delete(message.key);
      } catch (error) {
        this.#refused.set(message.key, error instanceof Error ? error.message : String(error));
      }
    } else if (message.type === "prepare") {
      // Generate now if the generator holds every program; otherwise the
      // resume asks, and generates then.
      const generator = this.#generator;
      if (generator !== undefined && message.stack.every((key) => generator.has(key))) {
        this.#module(message.stack, message.sites, message.label, message.checks);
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
        this.#answer(client, message.sequence, FORK_RESUME_STATUS_NEED, new TextEncoder().encode(module.need));
      } else if (module.byteLength <= client.window.byteLength) {
        client.large = undefined;
        this.#answer(client, message.sequence, FORK_RESUME_STATUS_MODULE, module);
      } else {
        client.large = { sequence: message.sequence, bytes: module };
        this.#finish(client, message.sequence, FORK_RESUME_STATUS_LARGE, module.byteLength);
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
