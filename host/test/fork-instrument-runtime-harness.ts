import { FORK_SAVE_BUFFER_SIZE } from "../src/process-memory";
import { ForkCoreMachine, type TestMappings } from "./support/fork-core-fixture";
import {
  buildForkActivationStateImports,
  ForkActivationRegistry,
  forkActivationRegistrationFromInstance,
} from "../src/fork-activation-registry";
import { ContinuationAllocationError, readLinkedFrameFormat } from "../src/fork-continuation";
import type { ForkCore } from "../src/fork-core";
import {
  buildForkExceptionImports,
  ForkExceptionBroker,
  forkExceptionProviderFromInstance,
  type ForkExceptionProvider,
} from "../src/fork-exception-provider";
import {
  computeForkModuleTemplateIdSync,
  readForkModuleStateRoot,
} from "../src/fork-module-state";
import { ForkProcessContinuationCoordinator } from "../src/fork-process-continuation";
import { forkResumeSourceFromInstance } from "../src/fork-resume-catalog";
import { RESUME_MAP_IMPORTS } from "../src/program-extensions";
import {
  createForkUnwindTag,
  FORK_UNWIND_TAG_IMPORT_NAME,
  isForkUnwindException,
} from "../src/fork-unwind-transport";

export interface SingleActivationForkRuntimeOptions {
  readonly module: WebAssembly.Module;
  readonly moduleBytes: ArrayBufferView;
  readonly memory: WebAssembly.Memory;
  readonly label: string;
  /** Refuse to map this many bytes. */
  readonly refuses?: (bytes: number) => boolean;
}

const PAGE = 65_536;
/** Where the thread's system call channel would be. The page below it holds the word that names its saved stack. */
const CHANNEL = 2 * PAGE;
/** `channel - FORK_SAVE_BUFFER_SIZE`, which the kernel reads too. */
const ANCHOR = CHANNEL - FORK_SAVE_BUFFER_SIZE;

let machine: ForkCoreMachine | undefined;

/** A program's mappings, from the page behind its channel on. */
class Mappings implements TestMappings {
  readonly mapped = new Map<number, number>();

  constructor(
    private readonly memory: WebAssembly.Memory,
    private readonly refuses: (bytes: number) => boolean,
  ) {}

  allocate(bytes: number): number {
    if (this.refuses(bytes)) throw new ContinuationAllocationError(12, bytes, "this test has no memory for it");
    let address = CHANNEL;
    for (const [at, size] of [...this.mapped].sort(([a], [b]) => a - b)) {
      if (address + bytes <= at) break;
      address = at + size;
    }
    const missing = address + bytes - this.memory.buffer.byteLength;
    if (missing > 0) this.memory.grow(Math.ceil(missing / PAGE));
    new Uint8Array(this.memory.buffer, address, bytes).fill(0);
    this.mapped.set(address, bytes);
    return address;
  }

  deallocate(address: number, bytes: number): void {
    if (this.mapped.get(address) !== bytes) throw new Error(`nothing of ${bytes} bytes is mapped at ${address}`);
    this.mapped.delete(address);
  }
}

/**
 * Production-shaped ABI 43 owner for direct instrumenter tests.
 *
 * WHY: these tests instantiate generated Wasm without a process Worker. They
 * still need the real activation registry, the kernel's side of fork and typed
 * codecs; inert zero stubs would let ABI drift pass while
 * bypassing the ownership protocol the test is supposed to exercise.
 */
export class SingleActivationForkRuntime {
  readonly registry: ForkActivationRegistry;
  readonly coordinator: ForkProcessContinuationCoordinator;
  readonly envImports: Record<string, WebAssembly.ImportValue>;
  /** `kandelo.fork-tables.v1`, served by the same coordinator. */
  readonly extensionImports: WebAssembly.Imports;

  private readonly unwindTag = createForkUnwindTag();
  private instance: WebAssembly.Instance | null = null;
  private exceptionProvider: ForkExceptionProvider | null = null;
  private readonly core: ForkCore;
  private readonly mappings: Mappings;

  constructor(
    private readonly options: SingleActivationForkRuntimeOptions,
  ) {
    const { memory, label } = options;
    this.mappings = new Mappings(memory, options.refuses ?? (() => false));
    this.core = (machine ??= new ForkCoreMachine()).thread(memory, label, { channel: CHANNEL, mappings: this.mappings });
    this.registry = new ForkActivationRegistry(
      memory,
      `${label}: activation registry`,
      this.core,
    );
    this.coordinator = new ForkProcessContinuationCoordinator(
      this.core,
      this.registry,
      `${label}: process continuation`,
    );
    this.coordinator.prepareActivation(0);
    const exceptionBroker = new ForkExceptionBroker(
      this.registry,
      `${label}: exception broker`,
    );
    this.extensionImports = { ...this.coordinator.forkTablesImports(), ...RESUME_MAP_IMPORTS };
    this.envImports = {
      [FORK_UNWIND_TAG_IMPORT_NAME]:
        this.unwindTag as unknown as WebAssembly.ImportValue,
      ...this.coordinator.continuationImports(0),
      ...buildForkActivationStateImports(0, this.registry),
      ...buildForkExceptionImports({
        activationId: 0,
        ptrWidth: 4,
        registry: this.registry,
        broker: exceptionBroker,
        provider: () => {
          if (!this.exceptionProvider) {
            throw new Error(`${label}: exception provider is not registered`);
          }
          return this.exceptionProvider;
        },
      }),
    };
  }

  register(
    instance: WebAssembly.Instance,
    options: { readonly bootstrap?: boolean } = {},
  ): void {
    if (this.instance) {
      throw new Error(`${this.options.label}: activation is already registered`);
    }
    this.instance = instance;
    this.exceptionProvider = forkExceptionProviderFromInstance(0, instance);
    this.coordinator.registerActivation(
      forkActivationRegistrationFromInstance({
        activationId: 0,
        module: this.options.module,
        instance,
        templateId: computeForkModuleTemplateIdSync(this.options.moduleBytes),
        exceptionProvider: this.exceptionProvider,
      }),
      { prefix: readLinkedFrameFormat(this.options.module).fixedPrefixSize },
      forkResumeSourceFromInstance(this.options.module, instance),
    );
    if (options.bootstrap ?? true) this.registry.bootstrapActivation(0);
  }

  beginCapture(): void {
    this.coordinator.beginCapture();
  }

  /** Bytes the fork that is under way has mapped in the program. */
  mappedBytes(): number {
    return [...this.mappings.mapped.values()].reduce((sum, bytes) => sum + bytes, 0);
  }

  /** The memory that was mapped last: after `beginCapture`, the module's first chunk of frames. */
  lastMapping(): number {
    return [...this.mappings.mapped.keys()].at(-1)!;
  }

  /** Where the program's saved stack begins, once it is complete. */
  savedStack(): number {
    return new DataView(this.options.memory.buffer).getUint32(ANCHOR, true);
  }

  /** Go on in a child of `parent`, whose memory and mappings are a copy of its parent's. */
  attachChild(parent: SingleActivationForkRuntime): void {
    for (const [address, bytes] of parent.mappings.mapped) this.mappings.mapped.set(address, bytes);
    const stack = this.savedStack();
    this.coordinator.attachChild({ stack, records: readForkModuleStateRoot(this.options.memory, stack, 4) });
  }

  isForkUnwind(value: unknown): boolean {
    return isForkUnwindException(value, this.unwindTag);
  }

  expectCaptureTransport(invoke: () => unknown): void {
    try {
      invoke();
    } catch (error) {
      if (this.isForkUnwind(error)) return;
      throw error;
    }
    throw new Error(
      `${this.options.label}: capture returned instead of transporting unwind`,
    );
  }
}
