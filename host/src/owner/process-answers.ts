/** What a computer's owner can learn of its processes: the types, and how to
 * read them from the kernel's answers (`computer_request_wire`). */
import { AnswerReader, joinPieces } from "../shared/request-record";

/** One process of the computer. */
export interface ProcessSnapshot {
  pid: number;
  ppid: number;
  /** The effective user and group. */
  uid: number;
  gid: number;
  /** How many bytes it has mapped. */
  vsizeBytes: number;
  /** How many bytes its WebAssembly memory has. Missing for a program in a
   * memory group, whose memory belongs to the group. */
  memoryBytes?: number;
  /** As `ps` shows it. The kernel says `R`, or `T` for one that is stopped. */
  state: "R" | "Z" | "S" | "D" | "T" | "I";
  /** The last part of the program's name, or `[kernel]`. */
  comm: string;
  /** The arguments with spaces between them. */
  cmdline: string;
}

type Argument = number | bigint;
type SixArguments = [Argument, Argument, Argument, Argument, Argument, Argument];

/** One system call that a program made. */
export interface SyscallTraceEvent {
  /** When, on the kernel's `CLOCK_MONOTONIC`, in milliseconds. */
  t: number;
  pid: number;
  /** Its number. */
  nr: number;
  /** The six arguments as the program passed them. */
  args: SixArguments;
  /** The call as text, with what its pointers led to. */
  decoded?: string;
}

/** How often a system call was served in the thread that made it (`direct`),
 * and how often in the kernel Worker (`fallback`). */
export interface DirectSyscallCount {
  nr: number;
  direct: number;
  fallback: number;
}

function* records(pieces: readonly Uint8Array[]): Generator<AnswerReader> {
  const reader = new AnswerReader(joinPieces(pieces));
  while (!reader.done) yield reader;
}

export function readProcesses(pieces: readonly Uint8Array[]): ProcessSnapshot[] {
  return Array.from(records(pieces), (record) => {
    const [pid, ppid, uid, gid] = [record.word(), record.word(), record.word(), record.word()];
    const state = String.fromCharCode(record.word()) as ProcessSnapshot["state"];
    const vsizeBytes = record.number();
    const memoryBytes = record.number() || undefined;
    const comm = record.text();
    const cmdline = record.text().replace(/\0/g, " ").trimEnd() || `[${comm}]`;
    return { pid, ppid, uid, gid, vsizeBytes, memoryBytes, state, comm, cmdline };
  });
}

export function readSyscallTrace(pieces: readonly Uint8Array[]): SyscallTraceEvent[] {
  return Array.from(records(pieces), (record) => {
    const t = record.number() / 1e6;
    const [pid, nr] = [record.word(), record.word()];
    const args = Array.from({ length: 6 }, () => record.signed()) as SixArguments;
    return { t, pid, nr, args, decoded: record.text() };
  });
}

export function readSyscallCounts(pieces: readonly Uint8Array[]): DirectSyscallCount[] {
  return Array.from(records(pieces), (record) =>
    ({ nr: record.word(), direct: record.word(), fallback: record.word() }));
}
