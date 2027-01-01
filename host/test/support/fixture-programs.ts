import type { KernelDriver } from "../../src/kernel/driver";
import type { MemoryGroupLaunch } from "../../src/shared/memory-group-launch";
import { encodeOwnerProgram } from "../../src/shared/owner-program";
import type { ProcessMemories } from "../../src/kernel/process-memories";
import { ProgramRuntime } from "../../src/kernel/program-runtime";
import type { WorkerAdapter } from "../../src/shared/worker-adapter";

/** A program for `launch`: a file of the computer. */
export interface FixtureProgram {
  readonly path: string;
  readonly argv?: string[];
  readonly env?: string[];
  readonly memoryGroup?: MemoryGroupLaunch;
}

/**
 * Runs programs for a fixture that owns its kernel worker, as a kernel worker
 * entry does for a computer. The fixture passes `callbacks` to the kernel and
 * calls `open` once that is initialized.
 */
export function fixturePrograms(kernel: () => KernelDriver, options: {
  readonly adapter: Pick<WorkerAdapter, "createWorker">;
  /** A diagnostic of the host. */
  readonly report: (message: string) => void;
  /** Whether an ended Worker is known to have stopped. A browser cannot tell. */
  readonly terminationProvesQuiescence?: boolean;
  readonly maximumPages?: number;
}) {
  const { adapter, report, terminationProvesQuiescence = true, maximumPages = 2048 } = options;
  let memories: ProcessMemories | undefined, requests = 0;
  const answers = new Map<number, PromiseWithResolvers<number>>();
  const exits = new Map<number, PromiseWithResolvers<number>>();
  const exit = (pid: number): PromiseWithResolvers<number> => {
    let waiting = exits.get(pid);
    if (waiting === undefined) exits.set(pid, waiting = Promise.withResolvers());
    return waiting;
  };
  const runtime: ProgramRuntime = new ProgramRuntime({
    kernel,
    memories: () => memories!,
    hasMemoryGroups: () => true,
    createWorker: (init) => adapter.createWorker(init),
    post(message) {
      if (message.type === "host_diagnostic") report(message.message);
      if (message.type !== "response") return;
      const answer = answers.get(message.requestId)!;
      if (message.error === undefined) answer.resolve(message.result as number);
      else answer.reject(new Error(message.error));
    },
    publishExit: (pid, _image, status) => exit(pid).resolve(status),
    imageFields: () => ({}),
    terminationProvesQuiescence,
    tracing: () => false,
    wantsTestFault: () => false,
    fatal: (error) => report(error.message),
  });
  return {
    runtime,
    callbacks: runtime.callbacks(),
    open(): void {
      memories = runtime.programs.openMemories({ maxTotalBytes: 4 * maximumPages * 65536 });
    },
    /** Resolves to the pid once the program runs. */
    async launch({ path, argv = [path.slice(path.lastIndexOf("/") + 1)], env = [], memoryGroup }: FixtureProgram): Promise<number> {
      const requestId = ++requests;
      const answer = Promise.withResolvers<number>();
      answers.set(requestId, answer);
      await runtime.spawn({
        type: "run_program", requestId, program: path, terminal: false,
        order: encodeOwnerProgram({ argv, env, memoryGroup, maxPages: maximumPages }),
      });
      answers.delete(requestId);
      return answer.promise;
    },
    /** Resolves to the status of `pid` once it has ended. */
    exited: (pid: number): Promise<number> => exit(pid).promise,
    /** End every program. Resolves to whether nothing is left of any. */
    async close(): Promise<boolean> {
      await runtime.closeMemoryGroups();
      return runtime.shutdown();
    },
  };
}
