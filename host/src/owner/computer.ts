// What `NodeComputer` and `BrowserComputer` have in common for people who use
// the package. Each member here is a promise to them: add one only if somebody
// outside needs it. All else is behind `internals()`.
import type { HostDiagnostic } from "../shared/host-diagnostic";
import { DEVICE_GROUPS as KERNEL_DEVICE_GROUPS } from "../generated/abi";
import { internals } from "./internals";
import type { HttpRequest, HttpResponse } from "../networking/in-kernel-http";
import type { GuestTcpConnection } from "../networking/host-tcp-service";
import type { LazyFiles, SavedComputer, StartOptions } from "./start-options";
import type { VfsDirEntrySnapshot } from "../vfs/vfs";

/** The options that mean the same on both hosts. */
export interface ComputerOptions {
  /** How many programs of the largest size may run at once (default: 4). What
   * they may use together follows from it. */
  maxWorkers?: number;
  /**
   * How large the memory of one program may become, in bytes. A program gets what
   * it declares, up to this. Its memory starts smaller and grows on demand, in
   * steps of 64 KiB, so a limit between two steps is the lower one.
   *
   * The default on Node.js is just under 4 GiB, the most that there is. In a
   * browser it is what the engine can bear: 1 GiB, or 256 MiB in WebKit, which
   * reserves all of it at once. There, `onHostDiagnostic` hears of a limit that
   * was cut to this.
   */
  maxProgramMemoryBytes?: number;
  /**
   * Who may open the keyboard, the pointer, the clipboard, the sound and the
   * screen at the start: root and the members of `DEVICE_GROUPS`, or every
   * program. With `"everyone"` a program of any user can read what is typed and
   * pasted, passwords too. Root can change it later with `chmod`.
   *
   * The default is `"groups"`.
   */
  deviceAccess?: "groups" | "everyone";
  /** Called when a process writes to its standard output. */
  onStdout?: (pid: number, data: Uint8Array) => void;
  /** Called when a process writes to its standard error. */
  onStderr?: (pid: number, data: Uint8Array) => void;
  /** Called for messages of Kandelo itself that are no output of a program. */
  onHostDiagnostic?: (diagnostic: HostDiagnostic) => void;
}

/**
 * The IDs of the groups whose members may open the devices of the person who
 * uses the computer, for `SpawnOptions.groups`. An administrator of the computer
 * can give a device another group; `stat -c '%g %G' /dev/dsp` says which it has.
 */
export const DEVICE_GROUPS: {
  /** The keyboard, the pointer and the clipboard. */
  readonly input: number;
  /** The sound. */
  readonly audio: number;
  /** The screen. */
  readonly video: number;
} = KERNEL_DEVICE_GROUPS;

/** How to run a program. */
export interface SpawnOptions {
  env?: string[];
  cwd?: string;
  /** Initial real/effective user ID for the process. */
  uid?: number;
  /** Initial real/effective group ID for the process. */
  gid?: number;
  /**
   * The process's other groups, at most 32. It has none without this: the
   * computer's `/etc/group` is for programs such as `login`, which read it.
   * A user other than root needs those of `DEVICE_GROUPS` for the keyboard, the
   * pointer, the clipboard, the sound and the screen.
   */
  groups?: readonly number[];
  /**
   * All of the program's input, or `"open"` if `appendStdinData` and
   * `setStdinData` will give it. Without it, the program finds the end of its
   * input at once. Not for a program with a terminal, which reads that.
   */
  stdin?: Uint8Array | "open";
  /**
   * Run the program on a terminal. Somebody must listen to it (`onPtyOutput`):
   * once 64 KiB of its output are unread, the program waits.
   */
  pty?: boolean;
  /** The terminal's first size, which the program finds when it starts. */
  ptyCols?: number;
  ptyRows?: number;
}

/** All names of `Options`, which the compiler checks. */
export type Names<Options> = Readonly<Record<keyof Options, true>>;

export const COMPUTER_OPTIONS: Names<ComputerOptions> = {
  maxWorkers: true, maxProgramMemoryBytes: true, deviceAccess: true, onStdout: true, onStderr: true, onHostDiagnostic: true,
};
export const SPAWN_OPTIONS: Names<SpawnOptions> = {
  env: true, cwd: true, uid: true, gid: true, groups: true, stdin: true, pty: true, ptyCols: true, ptyRows: true,
};
export const START_OPTIONS: Names<StartOptions<unknown>> = {
  from: true, kernel: true, lazyFiles: true, nosuid: true, savedComputer: true,
};
export const LAZY_FILES: Names<LazyFiles> = { urlBase: true, assetDirectory: true };
export const SAVED_COMPUTER: Names<SavedComputer> = { name: true, mustExist: true };

/** The two arguments of a constructor, for our own code that has all options in
 * one object. */
export function splitOptions<Public extends object, Internal extends object>(
  all: Public & Internal, names: Names<Public>,
): [Public, Internal] {
  const entries = Object.entries(all), known = (name: string) => Object.hasOwn(names, name);
  return [
    Object.fromEntries(entries.filter(([name]) => known(name))) as Public,
    Object.fromEntries(entries.filter(([name]) => !known(name))) as Internal,
  ];
}

export function checkDeviceAccess(access: ComputerOptions["deviceAccess"]): void {
  if (access !== undefined && access !== "groups" && access !== "everyone") {
    throw new Error(`deviceAccess is "groups" or "everyone", not ${JSON.stringify(access)}`);
  }
}

/** Refuse an option that does not exist, instead of ignoring it. */
export function checkNames(what: string, options: object | undefined, names: Readonly<Record<string, true>>): void {
  for (const [name, value] of Object.entries(options ?? {})) {
    if (value !== undefined && !Object.hasOwn(names, name)) throw new TypeError(`${what} has no option "${name}"`);
  }
}

export function checkStart(options: StartOptions<unknown>): void {
  checkNames("start", options, START_OPTIONS);
  checkNames("start({ lazyFiles })", options.lazyFiles, LAZY_FILES);
  checkNames("start({ savedComputer })", options.savedComputer, SAVED_COMPUTER);
}

/** What a computer can do on Node.js and in a browser. */
export abstract class Computer {
  // ── Programs ──

  /**
   * Run a program: a file of the computer, or its bytes, which the computer need
   * not have. Resolves once it has started, with its process ID and how it ends.
   */
  async spawn(
    program: string | ArrayBuffer | Uint8Array, argv: string[], options: SpawnOptions = {},
  ): Promise<{ pid: number; exit: Promise<number> }> {
    checkNames("spawn", options, SPAWN_OPTIONS);
    return internals(this).spawn(program, argv, options);
  }

  /**
   * Send a POSIX signal to `pid`, as another process could. Resolves false if
   * there is no such process.
   */
  signalProcess(pid: number, signum: number): Promise<boolean> { return internals(this).signalProcess(pid, signum); }

  /** Give a process more to read from its standard input, which stays open. */
  appendStdinData(pid: number, data: Uint8Array): void { internals(this).appendStdinData(pid, data); }

  /** Give a process all of its standard input: it ends after these bytes. */
  setStdinData(pid: number, data: Uint8Array): void { internals(this).setStdinData(pid, data); }

  /** Type into the terminal of a process. */
  ptyWrite(pid: number, data: Uint8Array): void { internals(this).ptyWrite(pid, data); }

  ptyResize(pid: number, rows: number, cols: number): void { internals(this).ptyResize(pid, rows, cols); }

  /**
   * Close the terminal of a process, as a person closes its window. The process
   * gets SIGHUP, which ends it unless it handles or ignores the signal.
   */
  ptyClose(pid: number): void { internals(this).ptyClose(pid); }

  /**
   * Hear what the program on the terminal of `pid` writes, also what it wrote
   * since it started. A program that nobody hears waits once 64 KiB are unread.
   * Who does not want the output gives a function that does nothing.
   */
  onPtyOutput(pid: number, callback: (data: Uint8Array) => void): void { internals(this).onPtyOutput(pid, callback); }

  // ── Files ──

  /**
   * Read a regular file of the computer, following symlinks. `null` means that
   * no such file is there. A file that is fetched on demand is fetched first.
   */
  readFileFromVfs(path: string): Promise<Uint8Array | null> { return internals(this).readFileFromVfs(path); }

  /**
   * List a directory of the computer. `null` means that it does not exist.
   * Entries are described without following a final symlink.
   */
  readDirFromVfs(path: string): Promise<VfsDirEntrySnapshot[] | null> { return internals(this).readDirFromVfs(path); }

  /**
   * Create or replace a regular file of the computer. Its directory must exist.
   * The kernel writes it, so running programs see the change; do not write a
   * file that one of them may be using. A saved computer has it on its disk
   * when this resolves.
   */
  writeFileToVfs(path: string, data: Uint8Array, mode?: number): Promise<void> {
    return internals(this).writeFileToVfs(path, data, mode);
  }

  /** Remove a file of the computer. Returns false if there was none. */
  unlinkFileFromVfs(path: string): Promise<boolean> { return internals(this).unlinkFileFromVfs(path); }

  // ── Network ──

  /** Resolves once a program in this computer listens on TCP port `port`. */
  whenListening(port: number): Promise<void> { return internals(this).whenListening(port); }

  /**
   * Connect to the server on `port` in this computer, as a client on
   * 127.0.0.1 would. Rejects if no program listens there.
   */
  connectToGuest(port: number): Promise<GuestTcpConnection> { return internals(this).connectToGuest(port); }

  /**
   * Send an HTTP request to the server on `port` in this computer, and resolve
   * with the response. A page's or an embedder's own network is not reached.
   */
  fetchInKernel(
    port: number, request: HttpRequest, options?: { timeoutMs?: number; maxResponseBytes?: number },
  ): Promise<HttpResponse> {
    return internals(this).fetchInKernel(port, request, {
      timeoutMs: options?.timeoutMs, maxResponseBytes: options?.maxResponseBytes,
    });
  }

  // ── The end ──

  /** End all programs and the computer. */
  destroy(): Promise<void> { return internals(this).destroy(); }

  /** After `destroy`: why the last changes of a saved computer may be lost, or
   * `null` if its disk has them all. */
  getPersistenceShutdownFailure(): string | null { return internals(this).getPersistenceShutdownFailure(); }
}
