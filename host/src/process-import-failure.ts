import { trapProcessWorker } from "./process-trap";

export type TrapImportFailure = (error: unknown) => never;

/** One diagnostic per disposable guest Worker, even across nested Wasm calls. */
export class ProcessImportFailures {
  private firstFailure: { readonly error: unknown } | undefined;

  constructor(
    /** Whether the thread made its exit call. The trap that ends it then is no failure. */
    private readonly hasExited: () => boolean,
  ) {}

  get diagnostic(): { readonly error: unknown } | undefined {
    return this.firstFailure;
  }

  readonly trap: TrapImportFailure = (error) => {
    this.firstFailure ??= { error };
    return trapProcessWorker();
  };

  wrap<T extends CallableFunction>(implementation: T): T {
    const failures = this;
    return function (this: unknown, ...args: unknown[]) {
      let result: unknown;
      try {
        result = Reflect.apply(implementation, this, args);
      } catch (error) {
        if (!failures.diagnostic && failures.hasExited()) return trapProcessWorker();
        return failures.trap(error);
      }
      // A nested Wasm call can trap inside a loader transaction that rolls
      // back and returns an error code. A recorded fault still ends the guest.
      if (failures.diagnostic) return trapProcessWorker();
      return result;
    } as unknown as T;
  }

  wrapModule<T extends Record<string, WebAssembly.ImportValue>>(
    imports: T,
    forwardsException: (name: string) => boolean = () => false,
  ): T {
    const wrapped = { ...imports };
    for (const name in imports) {
      const value = imports[name];
      if (typeof value === "function" && !forwardsException(name)) {
        wrapped[name] = this.wrap(value) as T[typeof name];
      }
    }
    return wrapped;
  }
}
