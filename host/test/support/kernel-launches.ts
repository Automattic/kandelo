import type { PreparedExecBackend, PreparedExecLaunchRequest, PreparedProgram } from "../../src/exec-target";
import { PreparedExecTargetError } from "../../src/exec-target";
import { PROGRAM_CONTROL } from "../../src/generated/abi";
import { retryKernelEntryResult } from "../../src/kernel-entry-retry";
import type { CentralizedKernelWorker } from "../../src/kernel-worker";
import type { ProcessMetadataEntry } from "../../src/process-metadata-entry";
import { encodeProgramRecords, type ProgramRecord } from "../../src/program-records";

/** A program that is ready to take the place of another. */
export interface Replacement {
  /** The kernel committed it. Must not yield before the old image is marked. */
  start(): Promise<unknown>;
}

interface Launch {
  readonly pid: number;
  program?: PreparedProgram;
  place?: PreparedExecBackend;
  replacement?: Replacement;
}

/**
 * Does the host's part of the programs that a kernel launches, for a fixture
 * that makes and starts their Workers itself. `exec` prepares a program that
 * replaces a member of a memory group, or refuses it with a negated errno.
 */
export function kernelLaunches(
  kernel: () => CentralizedKernelWorker,
  exec: (request: PreparedExecLaunchRequest) => Promise<number | Replacement>,
) {
  const { effects: EFFECT, facts: FACT } = PROGRAM_CONTROL;
  const launches = new Map<number, Launch>();
  const firsts = new Map<number, PromiseWithResolvers<PreparedExecLaunchRequest & { readonly secureExec: boolean }>>();

  const report = (facts: Partial<ProgramRecord>[] = []): void =>
    kernel().programReport(encodeProgramRecords(facts), (effects) => { effects.forEach(perform); });

  const answer = (kind: number, program: number, step: () => Promise<void>): void => {
    // Effects are performed before their kernel entry is over.
    void Promise.resolve().then(step).then(() => 0, (error) => {
      if (error instanceof PreparedExecTargetError) return error.errno;
      throw error;
    }).then((a) => report([{ kind, program, a }]));
  };

  const prepare = async (launch: Launch, request: number, target: number, memoryGroup: number): Promise<void> => {
    const { pid } = launch;
    const program = launch.program = await kernel().prepareProgram(pid, request, target, memoryGroup !== 0);
    if (firsts.has(pid)) return;
    launch.place = await kernel().prepareGroupedExec(pid, request, target);
    const { reservation: groupedExec } = launch.place;
    const prepared = await exec({ ...program, pid, groupedExec, memoryGroup });
    if (typeof prepared === "number") throw new PreparedExecTargetError("the fixture refuses it", -prepared);
    launch.replacement = prepared;
  };

  function perform({ kind, program, task: pid, a, b, c }: ProgramRecord): void {
    const launch = launches.get(program);
    const first = firsts.get(pid);
    if (kind === EFFECT.tryImage) {
      answer(FACT.imageTried, program, () => kernel().bindMemoryGroupProgram(pid, b, a));
    } else if (kind === EFFECT.prepare) {
      const started: Launch = { pid };
      launches.set(program, started);
      answer(FACT.prepared, program, () => prepare(started, b, a, c));
    } else if (kind === EFFECT.start) {
      launches.delete(program);
      if (first) first.resolve({ ...launch!.program!, pid, memoryGroup: a, secureExec: b === 1 });
      else void launch!.replacement!.start();
    } else if (kind === EFFECT.drop) {
      launches.delete(program);
      void launch?.place?.rollback();
      first?.reject(new Error(`The kernel refused the program: errno ${b}`));
    } else {
      throw new Error(`This fixture cannot do effect ${kind}`);
    }
  }

  return {
    /** `CentralizedKernelCallbacks.onLaunch`. */
    onLaunch: () => report(),
    /** Launch the file `path` for process `pid`. Resolves once the kernel
     * committed it. */
    async first(pid: number, path: string, argv: ProcessMetadataEntry[], env: ProcessMetadataEntry[] = []) {
      const waiting = Promise.withResolvers<PreparedExecLaunchRequest & { readonly secureExec: boolean }>();
      firsts.set(pid, waiting);
      try {
        const request = await retryKernelEntryResult(() => kernel().launchFirst(pid, path, argv, env));
        if (request < 0) throw new Error(`The kernel refused the request: errno ${-request}`);
        report();
        return await waiting.promise;
      } finally {
        firsts.delete(pid);
      }
    },
  };
}
