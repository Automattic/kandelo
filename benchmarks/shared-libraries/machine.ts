/**
 * One measured machine, the same for Node and the browsers: it runs programs
 * from its file system and times them from the host.
 *
 * WHY TypeScript: it drives the hosts' own APIs, in the page and in Node.
 */
export interface MachineHost {
  spawnFromVfs(path: string, argv: string[], options?: object): Promise<{ pid: number; exit: Promise<number> }>;
  getWasmModuleCacheStats(): Promise<unknown>;
  getMemoryGroupUsage(): Promise<readonly { backing: { allocatedBytes: number } | null }[]>;
  destroy(): Promise<void>;
}

/** How a GL measurement starts its programs: only the memory group that has
 * the GPU can draw. */
export const GPU_LAUNCH = {
  memoryGroup: { create: { name: "display", memoryBytes: 1 << 30, gpu: true, mode: 0o777 }, joinExisting: true },
};

export interface TimedRun {
  /** Host milliseconds from the spawn request to the program's first output. */
  ready: number;
  exit: number;
  code: number;
  output: string;
}

export class MeasuredMachine {
  #output = "";
  #onReady: (() => void) | undefined;

  /** Set before the first program starts. */
  launch: object | undefined;

  constructor(readonly host: () => MachineHost) {}

  readonly write = (data: Uint8Array): void => {
    this.#output += new TextDecoder().decode(data);
    if (this.#output.includes("ready ")) {
      this.#onReady?.();
      this.#onReady = undefined;
    }
  };

  async run(argv: string[]): Promise<TimedRun> {
    this.#output = "";
    const start = performance.now();
    let ready = NaN;
    this.#onReady = () => { ready = performance.now() - start; };
    const { exit } = await this.host().spawnFromVfs(argv[0]!, argv, this.launch);
    const code = await exit;
    return { ready, exit: performance.now() - start, code, output: this.#output };
  }

  /** Bytes of guest memory that the machine's memory groups hold. */
  async groupMemory(): Promise<number> {
    const groups = await this.host().getMemoryGroupUsage();
    return groups.reduce((total, { backing }) => total + (backing?.allocatedBytes ?? 0), 0);
  }

  /** Start a program that keeps running, and wait until its main has run. */
  async hold(path: string): Promise<void> {
    this.#output = "";
    const running = new Promise<void>((resolve) => { this.#onReady = resolve; });
    const { exit } = await this.host().spawnFromVfs(path, [path, "hold"], this.launch);
    await Promise.race([running, exit.then((code) => { throw new Error(`${path} ended with ${code}: ${this.#output}`); })]);
  }
}
