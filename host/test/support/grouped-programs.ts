/**
 * C programs that check, from the inside, what a memory group promises its
 * programs, and how a test runs one on a machine. Node and browser tests share
 * them; the browser page imports this file, so it uses no Node module.
 */
import type { DestroyProgressEvent } from "../../src/owner/messages";
import type { MemoryGroupLaunch } from "../../src/shared/memory-group-launch";
import type { MemoryGroupUsage } from "../../src/shared/memory-group-usage";
import { memoryGroupOfPages } from "./memory-group";

export interface GroupedProgram {
  readonly name: string;
  /** The rest of its file's name in host/test/fixtures, if not `name`. */
  readonly source?: string;
  readonly flags?: readonly string[];
  readonly args?: readonly string[];
  readonly env?: readonly string[];
  /** What to set to `once` for the whole machine. */
  readonly fault?: string;
  /** What it prints when all is well. */
  readonly prints: readonly string[];
  readonly status?: number;
  /** What to type once a line matches. */
  readonly answers?: readonly (readonly [line: RegExp, text: string])[];
  /** Another program than itself for its execs. */
  readonly target?: { readonly source: string; readonly flags?: readonly string[] };
  /** Pages of its group, and of the address space of a program. */
  readonly groupPages?: number;
  /** How many processes its group may have, and how many threads. */
  readonly processes?: number;
  readonly tasks?: number;
  readonly maximumPages?: number;
  /** Whether `fork` in its group shares pages until one is written. */
  readonly copyOnWrite?: boolean;
  /** `false`: its calls all go to the kernel's Worker, and none runs in its
   * own threads. */
  readonly directSyscalls?: false;
}

/** Where a program finds what it execs. */
export const EXEC_TARGET = "/bin/grouped-exec-target";

const EXEC_READY = [/^exec-ready /, "k"] as const;

const PROGRAMS: readonly GroupedProgram[] = [
  { name: "in-thread", prints: ["grouped-sdk-in-thread PASS"] },
  { name: "epoll", prints: ["grouped-sdk-epoll PASS"] },
  { name: "legacy-mapping", args: ["grouped"], prints: ["grouped-sdk-legacy-mapping PASS"] },
  { name: "grow-churn", prints: ["grouped-sdk-grow-churn PASS 384 512"] },
  { name: "mapping", args: ["grouped"], prints: ["heap-ok", "protection-io-ok", "moving-remap-ok", "grouped-sdk-mapping PASS"] },
  { name: "resident", args: ["grouped"], prints: ["grouped-sdk-resident PASS"] },
  { name: "private-file", args: ["grouped"], prints: ["grouped-sdk-private-file PASS"] },
  { name: "shared-file", prints: ["grouped-sdk-shared-file PASS"] },
  { name: "anonymous-shared", prints: ["grouped-sdk-anonymous-shared PASS"], answers: [[/^anonymous-phase /, "k"]] },
  { name: "fork", args: ["grouped"], prints: ["grouped-fork-child PASS", "grouped-sdk-fork PASS"] },
  { name: "pthread", prints: ["grouped-sdk-pthread PASS tls-init-growth-wait32-wait64-join"] },
  { name: "pthread-fork", prints: ["grouped-sdk-pthread-fork PASS"] },
  { name: "pthread-churn", prints: ["grouped-sdk-pthread-churn PASS 256"] },
  { name: "detached-threads", prints: ["grouped-sdk-detached-threads PASS 512"] },
  { name: "exit-busy-thread", prints: ["grouped-sdk-exit-busy-thread PASS"] },
  { name: "sigchld-wnohang", prints: ["grouped-sdk-sigchld-wnohang PASS"] },
  { name: "fork-refused", prints: ["grouped-sdk-fork-refused PASS"], fault: "KANDELO_TEST_FORK_WORKER_START_FAILURE" },
  // One child after another, each in the room that the last one had.
  { name: "room", prints: ["grouped-sdk-room PASS 25"], groupPages: 512, processes: 2, tasks: 2 },
  // A thread finds no room, and gets some once there is.
  { name: "pthread-rollback", prints: ["grouped-sdk-pthread-rollback PASS"], groupPages: 196 },
  // The kernel writes results in the calling thread, or in its own Worker.
  { name: "copy-on-write-results", prints: ["grouped-sdk-copy-on-write-results PASS"], maximumPages: 2048 },
  { name: "fork-during-calls", prints: ["grouped-sdk-fork-during-calls PASS"] },
  { name: "shared-copy-out", prints: ["grouped-sdk-shared-copy-out PASS"] },
  { name: "copy-on-write-grace", prints: ["grouped-sdk-copy-on-write-grace PASS"] },
  { name: "copy-on-write", args: ["copies"], prints: ["grouped-sdk-copy-on-write PASS copies"] },
  // Programs that are killed while they compute, wait in the kernel, or wait
  // for each other.
  {
    name: "forced-exit",
    prints: ["wait-blocked PASS", "wait-busy PASS", "wait-crash PASS", "grouped-sdk-forced-exit PASS"],
    answers: [[/^blocked-ready /, "k"], [/^busy-ready /, "k"]],
  },
  {
    name: "native-wait-exit",
    prints: ["grouped-sdk-native-wait-exit PASS wait32-wait64-kill-peer-notify"],
  },
  // One program after another in the same place, with threads that compute or
  // wait, and one that ends at once.
  { name: "exec", source: "exec-handoff", args: ["success"], prints: ["grouped-sdk-exec-handoff PASS 16"] },
  {
    name: "exec-with-threads", source: "exec-handoff", flags: ["-DEXEC_OLD_THREADS"], args: ["success"],
    prints: ["grouped-sdk-exec-handoff PASS 16"], answers: [EXEC_READY],
  },
  {
    name: "exec-of-one-that-ends", source: "exec-handoff", flags: ["-DEXEC_OLD_THREADS"], args: ["success"],
    prints: [], status: 173, answers: [EXEC_READY], target: { source: "exec-exit-target" },
  },
  // The engine refuses the new program its Worker, when the old one is gone.
  {
    name: "exec-without-a-worker", source: "exec-handoff", args: ["success"], prints: [], status: 128 + 9,
    env: ["KANDELO_TEST_EXEC_WORKER_CONSTRUCTION_FAILURE=once"],
  },
  // Programs that do not fit: the caller learns of it and goes on.
  {
    name: "exec-of-one-too-large-for-a-process", source: "exec-rollback", args: ["virtual"],
    prints: ["grouped-sdk-exec-rollback PASS 16 virtual"], answers: [[/^exec-returned /, "k"]],
    target: { source: "exec-rollback", flags: [`-Wl,--initial-memory=${256 * 65536}`] }, maximumPages: 160,
  },
  {
    name: "exec-without-room-in-the-group", source: "exec-rollback", args: ["allocation"],
    prints: ["grouped-sdk-exec-rollback PASS 16 allocation"], answers: [[/^exec-returned /, "k"]], groupPages: 196,
  },
];

/** The programs above that fork, or whose pages the kernel writes after one
 * did, once more in a group that shares pages at fork. */
const COPY_ON_WRITE = ["fork", "pthread-fork", "anonymous-shared", "fork-refused", "room",
  "fork-during-calls", "shared-copy-out", "copy-on-write-grace", "copy-on-write-results"];

export const GROUPED_PROGRAMS: readonly GroupedProgram[] = [
  ...PROGRAMS,
  ...PROGRAMS.filter(({ name }) => COPY_ON_WRITE.includes(name)).map((program) => sharingPages(program)),
  sharingPages(PROGRAMS.find(({ name }) => name === "copy-on-write")!, { args: ["shares"],
    prints: ["grouped-sdk-copy-on-write PASS shares"] }),
  { ...sharingPages(PROGRAMS.find(({ name }) => name === "copy-on-write-results")!),
    name: "copy-on-write-results-in-kernel-worker", directSyscalls: false },
  // No page is left in the group: calls refuse, and lose nothing.
  { name: "copy-on-write-full", copyOnWrite: true, prints: ["grouped-sdk-copy-on-write-full PASS"], groupPages: 640 },
  { name: "copy-on-write-full-in-kernel-worker", source: "copy-on-write-full", copyOnWrite: true, directSyscalls: false,
    prints: ["grouped-sdk-copy-on-write-full PASS"], groupPages: 640 },
];

function sharingPages(program: GroupedProgram, others: Partial<GroupedProgram> = {}): GroupedProgram {
  return { ...program, source: program.source ?? program.name, name: `${program.name}-sharing-pages`, copyOnWrite: true, ...others };
}

/** One that waits for input. */
export const HOLDER: GroupedProgram = { name: "inspection", prints: [] };

/** What a test needs of a `NodeComputer` or a `BrowserComputer`. */
export interface GroupedMachine {
  spawn(path: string, argv: string[], options: {
    memoryGroup?: MemoryGroupLaunch;
    env: string[];
    stdin: "open";
  }): Promise<{ pid: number; exit: Promise<number> }>;
  appendStdinData(pid: number, data: Uint8Array): void;
  getMemoryGroupUsage(): Promise<readonly MemoryGroupUsage[]>;
  enumProcs(): Promise<readonly unknown[]>;
}

export interface GroupedRun {
  readonly status: number;
  readonly stdout: string;
  readonly stderr: string;
}

/** Hears what the programs of a machine say, and answers them. */
export class GroupedConsole {
  #stdout = "";
  #stderr = "";
  #line = "";
  #hear: ((line: string) => void) | undefined;

  readonly onStdout = (bytes: Uint8Array): void => {
    const text = new TextDecoder().decode(bytes);
    this.#stdout += text;
    const lines = (this.#line + text).split("\n");
    this.#line = lines.pop()!;
    for (const line of lines) this.#hear?.(line);
  };
  readonly onStderr = (bytes: Uint8Array): void => { this.#stderr += new TextDecoder().decode(bytes); };

  /** Start `HOLDER` in `memoryGroup`, which keeps the group while others come
   * and go. Resolves to its pid and exit once it has all that it needs. */
  async hold(machine: GroupedMachine, memoryGroup: MemoryGroupLaunch): Promise<{ pid: number; exit: Promise<number> }> {
    const ready = Promise.withResolvers<void>();
    this.#hear = (line) => { if (line === "inspection-ready") ready.resolve(); };
    const held = await machine.spawn(`/bin/${HOLDER.name}`, [HOLDER.name], { memoryGroup, env: [], stdin: "open" });
    await ready.promise;
    return held;
  }

  /** Run the file `path` for `program`, in `memoryGroup`, or in a memory of
   * its own if that is `null`. */
  async run(
    machine: GroupedMachine, program: GroupedProgram, path: string, memoryGroup: MemoryGroupLaunch | null = groupOf(program),
  ): Promise<GroupedRun> {
    this.#stdout = this.#stderr = this.#line = "";
    const pid = Promise.withResolvers<number>();
    this.#hear = (line) => {
      const answer = program.answers?.find(([asks]) => asks.test(line))?.[1];
      if (answer !== undefined) void pid.promise.then((pid) => machine.appendStdinData(pid, new TextEncoder().encode(answer)));
    };
    const argv = [`grouped-sdk-${program.name}`, ...program.args ?? []];
    // `exec` and its kin tell a first run by its number of arguments.
    if (program.source?.startsWith("exec-")) argv.splice(1, 0, "0");
    const started = await machine.spawn(path, argv, {
      ...(memoryGroup && { memoryGroup }), env: [...program.env ?? []], stdin: "open",
    });
    pid.resolve(started.pid);
    const status = await inTime(program, machine, started.exit);
    this.#hear = undefined;
    return { status, stdout: this.#stdout, stderr: this.#stderr };
  }
}

/** What a program of this file needs at most, on a busy computer too. */
const MOST_MS = 120_000;

/** A program that hangs says nothing by itself, so this asks the kernel. */
async function inTime(program: GroupedProgram, machine: GroupedMachine, exit: Promise<number>): Promise<number> {
  const after = <T>(ms: number, value: T) => new Promise<T>((resolve) => { setTimeout(resolve, ms, value); });
  const status = await Promise.race([exit, after(MOST_MS, undefined)]);
  if (status !== undefined) return status;
  const ask = async (what: string, answer: Promise<unknown>) =>
    `${what}: ${JSON.stringify(await Promise.race([answer, after(5_000, "the kernel does not answer")]),
      (_key, value: unknown) => typeof value === "bigint" ? Number(value) : value)}`;
  throw new Error([`${program.name} did not end within ${MOST_MS} ms`,
    await ask("processes", machine.enumProcs()), await ask("groups", machine.getMemoryGroupUsage())].join("; "));
}

export function groupOf({ groupPages = 2048, processes = 8, tasks = 1024, copyOnWrite }: GroupedProgram): MemoryGroupLaunch {
  return memoryGroupOfPages(groupPages, { maximumProcesses: processes, maximumTasks: tasks, ...(copyOnWrite && { copyOnWrite }) });
}

/** Resolves to whether process `pid` is gone. A host hears of an exit first: its
 * Workers may still be stopping, and the kernel reaps it next. A list of
 * processes would hide a zombie. */
export async function reaped(machine: { readFileFromVfs(path: string): Promise<Uint8Array | null> }, pid: number): Promise<boolean> {
  for (const deadline = Date.now() + 10_000;;) {
    if (await machine.readFileFromVfs(`/proc/${pid}/stat`) === null) return true;
    if (Date.now() > deadline) return false;
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

/** Destroys `machine`. Resolves to whether the Workers of its programs ended by
 * themselves, before the host had to end them. */
export async function endsByItself(machine: {
  subscribeDestroyProgress(hear: (event: DestroyProgressEvent) => void): () => void;
  destroy(): Promise<void>;
}): Promise<boolean> {
  let last: DestroyProgressEvent | undefined;
  machine.subscribeDestroyProgress((event) => { last = event; });
  await machine.destroy();
  // A machine without programs reports nothing.
  return last === undefined || (last.phase === "draining" && last.completed === last.total);
}

/** The groups that are left once `done` accepts them. A program's place goes
 * back just after its exit. */
export async function groupsAfter(
  machine: GroupedMachine, done: (groups: readonly MemoryGroupUsage[]) => boolean,
): Promise<readonly MemoryGroupUsage[]> {
  for (const deadline = Date.now() + 20_000;;) {
    const groups = await machine.getMemoryGroupUsage();
    if (done(groups) || Date.now() > deadline) return groups;
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}
