import { HOST_PROCESS_FAILURES, WASM_INDIRECT_CALL_TRAPS } from "./generated/abi";

// WHY TypeScript: recognizing an engine's trap message is a host
// observation. Only the JavaScript engine running the Worker sees the error
// text, and its wording differs per engine. What the observation means for
// the guest (the signal) is the kernel's decision: each trap category names
// a Rust `HostProcessFailure` cause, and the signal is read from the
// bindings generated from `runtime_core::host_process_failure::signal`.

export const SIGILL = 4;
export const SIGFPE = 8;
export const SIGKILL = 9;
export const SIGSEGV = 11;

/** A host-observed reason a process ended without the kernel seeing it exit. */
export type HostProcessFailureCause = keyof typeof HOST_PROCESS_FAILURES;

/** The wire value `kernel_mark_process_failed` takes for `cause`. */
export function hostProcessFailureCode(cause: HostProcessFailureCause): number {
  return HOST_PROCESS_FAILURES[cause].cause;
}

/** The cause that `code` stands for on the wire. */
export function hostProcessFailureCause(code: number): HostProcessFailureCause {
  for (const cause of Object.keys(HOST_PROCESS_FAILURES) as HostProcessFailureCause[]) {
    if (HOST_PROCESS_FAILURES[cause].cause === code) return cause;
  }
  throw new Error(`Unknown host process failure ${code}`);
}

/**
 * The signal the kernel records for `cause` when no indirect-call trap was
 * observed. The host reads it only to report the status the kernel records.
 */
export function hostProcessFailureSignal(cause: HostProcessFailureCause): number {
  return HOST_PROCESS_FAILURES[cause].signal;
}

/** The shell-style status (128 + signal) the kernel records for `cause`. */
export function hostProcessFailureExitStatus(cause: HostProcessFailureCause): number {
  return signalExitStatus(hostProcessFailureSignal(cause));
}

export type WasmIndirectCallTrap =
  typeof WASM_INDIRECT_CALL_TRAPS[keyof typeof WASM_INDIRECT_CALL_TRAPS];

const NULL_OR_SIGNATURE_MISMATCH = /\bnull function or function signature mismatch\b/i;
const INDIRECT_CALL_SIGNATURE_MISMATCH = /\b(?:indirect call (?:type|signature) mismatch|call_indirect (?:type mismatch|to a signature that does not match)|function signature mismatch)\b/i;

/** Observe the engine's message while the error still has its Wasm type. */
export function observeWasmIndirectCallTrap(reason: unknown): WasmIndirectCallTrap | undefined {
  if (!(reason instanceof WebAssembly.RuntimeError)) return undefined;
  const [message = ""] = reason.message.split("\n", 1);
  if (NULL_OR_SIGNATURE_MISMATCH.test(message)) {
    return WASM_INDIRECT_CALL_TRAPS.nullOrSignatureMismatch;
  }
  if (INDIRECT_CALL_SIGNATURE_MISMATCH.test(message)) {
    return WASM_INDIRECT_CALL_TRAPS.signatureMismatch;
  }
  return undefined;
}

export type WasmCrashCategory =
  | "memory"
  | "bounds"
  | "stack"
  | "arithmetic"
  | "illegal-instruction";

export interface WasmCrashSignalClassification {
  category: WasmCrashCategory;
  cause: HostProcessFailureCause;
  signum: number;
  signalName: string;
  matched: string;
}

interface TrapPattern {
  category: WasmCrashCategory;
  cause: HostProcessFailureCause;
  patterns: RegExp[];
}

const SIGNAL_NAMES: Readonly<Record<number, string>> = {
  [SIGILL]: "SIGILL",
  [SIGFPE]: "SIGFPE",
  [SIGKILL]: "SIGKILL",
  [SIGSEGV]: "SIGSEGV",
};

const TRAP_PATTERNS: TrapPattern[] = [
  {
    category: "arithmetic",
    cause: "arithmeticTrap",
    patterns: [
      /divide by zero/i,
      /division by zero/i,
      /remainder by zero/i,
      /integer overflow/i,
      /integer divide by zero/i,
      // The smallest integer divided by -1, and a float no integer can hold.
      /unrepresentable/i,
      /invalid conversion to integer/i,
      /out of bounds trunc operation/i,
    ],
  },
  {
    category: "memory",
    cause: "memoryFault",
    patterns: [
      /memory access out of bounds/i,
      /out of bounds memory access/i,
      /out-of-bounds memory/i,
      /index out of bounds.*memory/i,
      /memory out of bounds/i,
      /unaligned (?:memory )?access(?:es)?/i,
    ],
  },
  {
    category: "bounds",
    cause: "memoryFault",
    patterns: [
      // Firefox's whole text for memory and call_indirect alike.
      /\bindex (?:is )?out of bounds\b/i,
      /table index (?:is )?outside/i,
      /out of bounds table access/i,
      /out of bounds call_indirect/i,
      /indirect call.*out of bounds/i,
    ],
  },
  {
    category: "illegal-instruction",
    cause: "illegalInstruction",
    patterns: [
      /\bunreachable\b/i,
      /call_indirect.*null/i,
      NULL_OR_SIGNATURE_MISMATCH,
      INDIRECT_CALL_SIGNATURE_MISMATCH,
      /indirect call.*null/i,
      /signature mismatch/i,
      /signature.*does not match/i,
      /type mismatch/i,
      /null function/i,
      /undefined element/i,
      /uninitialized element/i,
    ],
  },
  {
    category: "stack",
    cause: "memoryFault",
    patterns: [
      /maximum call stack/i,
      /call stack size exceeded/i,
      /call stack exhausted/i,
      /stack overflow/i,
      /stack exhausted/i,
      /too much recursion/i,
    ],
  },
];

function crashText(reason: unknown): string {
  if (reason instanceof Error) {
    return reason.stack ? `${reason.message}\n${reason.stack}` : reason.message;
  }
  return String(reason ?? "");
}

export function classifyWasmCrashSignal(reason: unknown): WasmCrashSignalClassification | null {
  const text = crashText(reason);
  if (!text) return null;

  for (const group of TRAP_PATTERNS) {
    for (const pattern of group.patterns) {
      const match = pattern.exec(text);
      if (!match) continue;
      const signum = hostProcessFailureSignal(group.cause);
      return {
        category: group.category,
        cause: group.cause,
        signum,
        signalName: SIGNAL_NAMES[signum] ?? `signal ${signum}`,
        matched: match[0],
      };
    }
  }

  return null;
}

export function signalExitStatus(signum: number): number {
  return 128 + signum;
}

export type ImportFailureTrap = "unreachable" | "stack overflow";

/**
 * How the program ends after `error` stopped one of its imports. The Worker
 * traps with `unreachable` then, so that the program cannot catch it. But an
 * import runs on the program's stack, and when that is full, it is the
 * program that ran out of stack, not the platform that failed.
 */
export function importFailureTrap(error: unknown): ImportFailureTrap {
  // The message alone: a stack trace names functions, not the failure.
  const message = error instanceof Error ? error.message : error;
  return classifyWasmCrashSignal(message)?.category === "stack" ? "stack overflow" : "unreachable";
}

/**
 * What to add to the diagnostic of a failure whose text matches no trap here,
 * or nothing. Engines change their wording, and browsers that no test runs
 * have wording of their own. The program ends either way; this line is how a
 * missing pattern gets noticed.
 */
export function unknownFailureNote(reason: unknown): string {
  if (classifyWasmCrashSignal(reason) !== null) return "";
  return "\nKandelo does not know this failure, so the program ends with SIGSEGV."
    + " If this is an engine's text for a crash, host/src/trap-signals.ts lacks it.";
}

/**
 * The cause to report for a Worker failure: its classified engine trap, or
 * `fallback` when the message names none.
 */
export function classifiedFailureCauseOrFallback(
  reason: unknown,
  fallback: HostProcessFailureCause = "workerLost",
): HostProcessFailureCause {
  return classifyWasmCrashSignal(reason)?.cause ?? fallback;
}

export function classifiedTrapExitStatus(reason: unknown): number | null {
  const classification = classifyWasmCrashSignal(reason);
  return classification ? signalExitStatus(classification.signum) : null;
}
