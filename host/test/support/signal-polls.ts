/**
 * Runs the cases of fixtures/signal-polls.c on a machine. Node and browser
 * tests share them; the browser page imports this file, so it uses no Node
 * module.
 */
import { memoryGroupOfPages } from "./memory-group";

export const CASES = [
  "alarm", "interval", "siglongjmp", "fork-in-handler", "fork-in-thread", "thread", "recursion", "stop",
  "reset", "terminal",
] as const;

/** Where the image has the program, and in which kind of memory it runs. */
export const LAYOUTS = ["memory32", "memory64", "grouped"] as const;
export type Layout = typeof LAYOUTS[number];
export const pathOf = (layout: Layout): string => `/bin/signal-polls-${layout}`;

/** What this needs of a `NodeComputer` or a `BrowserComputer`. */
interface Machine {
  spawn(path: string, argv: string[], options: {
    memoryGroup?: ReturnType<typeof memoryGroupOfPages>; pty?: boolean;
  }): Promise<{ pid: number; exit: Promise<number> }>;
  ptyWrite(pid: number, data: Uint8Array): void;
}

/** Hears what the cases say, and types into the terminal of one. */
export class Cases {
  #output = "";
  #machine: Machine | undefined;
  readonly #decoder = new TextDecoder();

  readonly onOutput = (_pid: number, bytes: Uint8Array): void => { this.#output += this.#decoder.decode(bytes); };
  readonly onPtyOutput = (pid: number, bytes: Uint8Array): void => {
    const before = this.#output.includes("READY");
    this.onOutput(pid, bytes);
    if (!before && this.#output.includes("READY")) this.#machine!.ptyWrite(pid, Uint8Array.of(3));
  };

  async run(machine: Machine, layout: Layout, name: string): Promise<{ status: number; output: string }> {
    this.#output = "";
    this.#machine = machine;
    const run = await machine.spawn(pathOf(layout), ["signal-polls", name], {
      pty: name === "terminal",
      ...(layout === "grouped" ? { memoryGroup: memoryGroupOfPages(4096, { maximumProcesses: 4, maximumTasks: 8 }) } : {}),
    });
    const status = await run.exit;
    return { status, output: this.#output };
  }
}
