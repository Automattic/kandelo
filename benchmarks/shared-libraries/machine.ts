/**
 * One measured machine, the same for Node and the browsers: it runs programs
 * from its file system and times them from the host.
 *
 * WHY TypeScript: it drives the hosts' own APIs, in the page and in Node.
 */
export interface MachineHost {
  spawnFromVfs(path: string, argv: string[]): Promise<{ pid: number; exit: Promise<number> }>;
  getWasmModuleCacheStats(): Promise<unknown>;
  destroy(): Promise<void>;
}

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
    const { exit } = await this.host().spawnFromVfs(argv[0]!, argv);
    const code = await exit;
    return { ready, exit: performance.now() - start, code, output: this.#output };
  }

  /** Start a program that keeps running, and wait until its main has run. */
  async hold(path: string): Promise<void> {
    this.#output = "";
    const running = new Promise<void>((resolve) => { this.#onReady = resolve; });
    const { exit } = await this.host().spawnFromVfs(path, [path, "hold"]);
    await Promise.race([running, exit.then((code) => { throw new Error(`${path} ended with ${code}: ${this.#output}`); })]);
  }
}
