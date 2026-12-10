// Image-declared dock buttons that replace a machine's foreground program.
//
// The capability is declared in the VFS image (`/etc/kandelo/demo.json` →
// `dockActions`) and executed here. A display machine's command is a
// long-lived foreground program (ScummVM, DOOM) that owns the machine's
// terminal and a single-owner display device, so running another command
// means ending that program first. This does it the way a person at the
// terminal would: Ctrl+C, which the kernel's PTY line discipline turns into
// SIGINT for the foreground process group, then the new command once the
// shell's prompt is back. The prompt is the evidence the old program exited
// and released its devices; without it the action fails rather than typing
// into a program that is still running.
//
// The command is the image author's `restart` string, never user input.

import type { DemoDockCommandConfig } from "./demo-config";
import type { KernelHost } from "./kernel-host";

export type DockActionPhase = "stopping" | "starting" | "done";

export interface RunDemoDockActionOptions {
  terminalPath?: string;
  /** The display the action's program draws on, as its pane shows it.
   * A KMS program starts in the machine's memory group
   * (`launchesInMemoryGroup`); a framebuffer one stays ordinary. Default:
   * framebuffer. */
  display?: "kms" | "framebuffer";
  /**
   * Awaited before the next step, so a caller can attach to the terminal in
   * `starting` and see the command's first line of output.
   */
  onPhase?: (phase: DockActionPhase) => void | Promise<void>;
  /** How long the foreground program has to exit after Ctrl+C. */
  stopTimeoutMs?: number;
  /**
   * End the foreground program another way than Ctrl+C. A program that puts
   * its terminal in raw mode to read the keyboard (fbDOOM does) turns off the
   * line discipline's signal keys, so Ctrl+C reaches it as a keypress and it
   * keeps running, as it would on any Unix terminal. A pane that knows which
   * process owns its display passes a stop that ends that process instead.
   */
  stop?: () => Promise<void>;
}

export async function runDemoDockAction(
  host: KernelHost,
  action: DemoDockCommandConfig,
  options: RunDemoDockActionOptions = {},
): Promise<void> {
  const { onPhase = () => {}, stopTimeoutMs = 10_000, stop } = options;
  if (options.terminalPath !== undefined && options.terminalPath !== "/dev/pts/0" && !stop) {
    throw new Error("A non-primary activity terminal requires its own stop handler");
  }
  // The KMS display serves GL and dumb buffers only to members of the
  // machine's memory group (Rust GPU slice 6 ruling H6). On the machine's
  // own terminal the replacement starts in the group in its own right
  // (`startMachineProgram`), so the shell a user lands in when it exits
  // stays ordinary (maintainer ruling 2026-12-02). An Activity's terminal
  // was started in the group as a whole; refuse before stopping anything if
  // it was not, rather than replace a working program with one that cannot
  // draw.
  const terminal = options.terminalPath ?? "/dev/pts/0";
  const kms = options.display === "kms";
  const machineTerminal = kms && terminal === "/dev/pts/0";
  if (kms && !machineTerminal) {
    const grouped = host.terminalMemoryGroup(terminal);
    if (grouped !== true) {
      throw new Error(
        `This computer runs KMS display programs only in its memory group, `
        + `and the terminal ${terminal} ${grouped === null ? "is not running" : "was not started in it"}.`,
      );
    }
  }
  await onPhase("stopping");
  if (stop) await stop();
  else if (!machineTerminal) await host.interruptShellForeground({ timeoutMs: stopTimeoutMs });
  if (machineTerminal) {
    // Ends whatever still runs on the terminal (a program that ignored the
    // stop, or the shell left after it exited) and starts the replacement.
    await host.startMachineProgram(action.restart, {
      memoryGroup: true,
      beforeWrite: () => onPhase("starting"),
    });
  } else {
    // Like the machine's own command, the restart is usually a long-lived
    // foreground program: resolve on the PTY write, not on a later prompt.
    await host.dispatchShellCommand(action.restart, {
      ...(options.terminalPath === undefined ? {} : { path: options.terminalPath }),
      beforeWrite: () => onPhase("starting"),
    });
  }
  await onPhase("done");
}

/**
 * What the action's program says it is doing, read from the machine's
 * terminal output. Preparation can take a while before the next program
 * draws. An ownerless display returns to the terminal, where the script's
 * own output remains visible; a selected stage can show these status lines.
 *
 * The convention is the one Unix tools already use: a program prefixes its
 * status lines with its own name (`scummvm-play: Verifying…`). Only
 * those lines become the status, so a replacement engine's start-up warnings
 * cannot masquerade as progress. A `#` bar ending in a percentage (curl's
 * `--progress-bar`, redrawn with carriage returns) becomes `percent`, which a
 * new status line resets.
 */
export interface DockActionProgress {
  status: string | null;
  percent: number | null;
}

// CSI sequences (colours, cursor moves) and the few two-byte escapes a
// terminal program emits; none of them are text.
const ANSI_ESCAPE = /\x1b\[[0-?]*[ -/]*[@-~]|\x1b[()][A-Za-z0-9]|\x1b[=>]/g;
const PROGRESS_BAR = /^#[#\s]*?(\d{1,3}(?:\.\d+)?)%$/;

/** The command's program name: the basename of its first word. */
export function dockActionProgramName(restart: string): string {
  const program = restart.trim().split(/\s+/, 1)[0] ?? "";
  return program.slice(program.lastIndexOf("/") + 1);
}

export function dockActionProgress(output: string, programName: string): DockActionProgress {
  const prefix = `${programName}: `;
  let status: string | null = null;
  let percent: number | null = null;
  for (const segment of output.replace(ANSI_ESCAPE, "").split(/\r\n|\n|\r/)) {
    const line = segment.trim();
    if (line.startsWith(prefix)) {
      status = line.slice(prefix.length);
      percent = null;
      continue;
    }
    const bar = PROGRESS_BAR.exec(line);
    if (bar) percent = Math.min(100, Number(bar[1]));
  }
  return { status, percent };
}

/** The replacement command must complete its echo before a prompt can end it. */
export function shellCommandEchoed(output: string, command: string): boolean {
  const expected = command.trimEnd();
  if (!expected) return false;
  const lines = output.replace(ANSI_ESCAPE, "").split(/\r?\n/);
  lines.pop();
  return lines.some(line => line.endsWith(expected));
}

/**
 * Whether the shell has printed its prompt again, i.e. the action's command
 * exited instead of becoming the machine's new foreground program.
 *
 * Only the last line counts, and only if nothing redrew it: curl's progress
 * bar is a run of `#` redrawn with carriage returns, and a bar that has
 * reached `#   ` looks exactly like a root prompt's `# ` ending.
 */
export function shellPromptReturned(output: string): boolean {
  const text = output.replace(ANSI_ESCAPE, "");
  const newline = text.lastIndexOf("\n");
  // A subscriber can attach while the previous prompt is still arriving.
  // That partial prompt does not prove the newly dispatched command exited.
  // The command's echoed Enter (or its output) must first complete a line.
  if (newline < 0) return false;
  const lastLine = text.slice(newline + 1);
  return !lastLine.includes("\r")
    && /[$#] $/.test(lastLine)
    && !/^[#\s]*$/.test(lastLine);
}

/**
 * Stream what the machine's shell PTY prints from now on. Output the PTY
 * replays to a new subscriber is history, not progress, so it is skipped.
 * Returns the unsubscribe.
 */
export async function followShellOutput(
  host: KernelHost,
  onText: (text: string) => void,
  terminalPath = "/dev/pts/0",
): Promise<() => void> {
  const pty = await host.attachPty(terminalPath);
  const decoder = new TextDecoder();
  let replayingHistory = true;
  const off = pty.onData((bytes) => {
    if (replayingHistory) return;
    onText(decoder.decode(bytes, { stream: true }));
  });
  replayingHistory = false;
  return () => {
    off();
    pty.close();
  };
}
