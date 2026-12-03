import { withRejectingTimeout } from "./timeout";

export interface ProgramWorkload {
  argv: string[];
  cwd: string;
  expectedExit: number;
  expectedStdout?: string;
  timeoutMs: number;
}

export interface ProgramSample {
  round: number;
  variant: string;
  elapsedMs: number;
  exit: number;
  stdout: string;
  stderr: string;
  failure?: string;
}

export interface ProgramRun {
  workload: ProgramWorkload;
  variants: string[];
  rounds: number;
}

export function programOrder<T>(variants: readonly T[], round: number): T[] {
  const shift = round % variants.length;
  const order = [...variants.slice(shift), ...variants.slice(0, shift)];
  if (Math.floor(round / variants.length) % 2) order.reverse();
  return order;
}

export async function measureProgram(
  round: number,
  variant: string,
  workload: ProgramWorkload,
  boot: (stdout: (bytes: Uint8Array) => void, stderr: (bytes: Uint8Array) => void) => {
    ready: Promise<void>;
    run: () => Promise<number>;
    destroy: () => Promise<void>;
  },
): Promise<ProgramSample> {
  const out = new TextDecoder();
  const err = new TextDecoder();
  let stdout = "";
  let stderr = "";
  const guest = boot(
    bytes => { stdout += out.decode(bytes, { stream: true }); },
    bytes => { stderr += err.decode(bytes, { stream: true }); },
  );
  try {
    await withRejectingTimeout(guest.ready, workload.timeoutMs, "Benchmark guest boot timed out");
    const start = performance.now();
    const exit = await withRejectingTimeout(guest.run(), workload.timeoutMs, "Benchmark command timed out");
    const elapsedMs = performance.now() - start;
    stdout += out.decode();
    stderr += err.decode();
    let failure: string | undefined;
    if (exit !== workload.expectedExit) {
      failure = `Expected guest exit ${workload.expectedExit}, got ${exit}`;
    } else if (workload.expectedStdout !== undefined && stdout !== workload.expectedStdout) {
      failure = "Guest stdout differs from expected output";
    }
    return { round, variant, elapsedMs, exit, stdout, stderr, failure };
  } finally {
    await guest.destroy();
  }
}
