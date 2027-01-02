/**
 * The CI image's guest daemon: runs the programs native callers ask for in
 * one Kandelo computer.
 *
 * The CI base image (images/ci-base/) installs a native shim
 * (`crates/kandelo-guest-shim`) at every guest program path. Each shim
 * connects to this daemon over a Unix socket and sends `START` with the
 * program's path, argv, environment and working directory; the daemon runs
 * that guest program with `spawn`, relays its standard streams,
 * signals and terminal size, and answers with its exit status. See
 * docs/plans/2026-12-10-kandelo-ci-container-design.md.
 *
 * WHY TypeScript, not Rust: the daemon is a thin service over
 * `NodeComputer`, which exists only as a TypeScript API in a Node process.
 * A Rust daemon would still have to run that Node process and talk to it.
 */
import { createServer, type Server, type Socket } from "node:net";
import { chmodSync, rmSync } from "node:fs";

import {
  FrameKind,
  FrameReader,
  decodeResize,
  decodeSignal,
  decodeStart,
  encodeExit,
  encodeFrame,
  encodePid,
  type GuestExecFrame,
} from "./guest-exec-protocol";

/** What the daemon needs from its computer (`NodeComputer` has all of it). */
export interface GuestExecHost {
  spawn(
    program: string,
    argv: string[],
    options: {
      env: string[];
      cwd: string;
      uid: number;
      gid: number;
      groups?: readonly number[];
      pty?: boolean;
      ptyRows?: number;
      ptyCols?: number;
      stdin?: "open";
    },
  ): Promise<{ pid: number; exit: Promise<number> }>;
  appendStdinData(pid: number, data: Uint8Array): void;
  setStdinData(pid: number, data: Uint8Array): void;
  ptyWrite(pid: number, data: Uint8Array): void;
  ptyResize(pid: number, rows: number, cols: number): void;
  signalProcess(pid: number, signum: number): Promise<boolean>;
}

export interface GuestExecDaemonOptions {
  /** The guest user every program runs as. */
  uid: number;
  gid: number;
  /** That user's other groups, which `login` would give its programs. */
  groups: readonly number[];
  /** One line per session start and end, for the daemon's log. */
  log?: (line: string) => void;
}

const SIGKILL = 9;
/** Output held for a process whose session is not known yet. */
const MAX_UNROUTED_BYTES = 8 << 20;
const MAX_ANCESTRY_DEPTH = 1024;

const decoder = new TextDecoder();
const text = (bytes: Uint8Array) => decoder.decode(bytes);

class Session {
  pid: number | undefined;
  exited = false;
  /** Signals the shim relayed and the kernel delivered. */
  readonly signalled = new Set<number>();
  /** What the shim sent before the program started. */
  readonly early: GuestExecFrame[] = [];

  constructor(readonly socket: Socket, readonly pty: boolean) {}

  send(kind: number, payload?: Uint8Array): void {
    if (!this.socket.destroyed) this.socket.write(encodeFrame(kind, payload));
  }
}

export class GuestExecDaemon {
  private host: GuestExecHost | undefined;
  private server: Server | undefined;
  /** Every session's root pid, live or ended, to its session. */
  private readonly roots = new Map<number, Session>();
  /** Parent of each process the kernel forked or spawned. */
  private readonly parents = new Map<number, number>();
  /** The root a process's output goes to, once found. */
  private readonly routes = new Map<number, number>();
  private readonly unrouted = new Map<number, Array<{ kind: number; data: Uint8Array }>>();
  private unroutedBytes = 0;

  constructor(private readonly options: GuestExecDaemonOptions) {}

  /**
   * Callbacks for the computer's `NodeComputer` options. Output is
   * reported with the pid that wrote it; it goes to the session whose root
   * process is that pid or its ancestor.
   */
  readonly hostCallbacks = {
    onStdout: (pid: number, data: Uint8Array) => this.output(pid, FrameKind.STDOUT, data),
    onStderr: (pid: number, data: Uint8Array) => this.output(pid, FrameKind.STDERR, data),
    onPtyOutput: (pid: number, data: Uint8Array) => this.output(pid, FrameKind.STDOUT, data),
    onProcessEvent: (event: { kind: string; pid: number; ppid?: number }) => {
      if (event.kind !== "spawn" || event.ppid === undefined) return;
      this.parents.set(event.pid, event.ppid);
      this.flushUnrouted();
    },
  };

  attach(host: GuestExecHost): void {
    this.host = host;
  }

  /** Serve shims on `socketPath`, replacing a socket a dead daemon left. */
  async listen(socketPath: string): Promise<void> {
    rmSync(socketPath, { force: true });
    const server = createServer((socket) => this.accept(socket));
    this.server = server;
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(socketPath, () => {
        server.off("error", reject);
        resolve();
      });
    });
    chmodSync(socketPath, 0o600);
  }

  async close(): Promise<void> {
    const server = this.server;
    this.server = undefined;
    if (server) await new Promise<void>((resolve) => server.close(() => resolve()));
  }

  private accept(socket: Socket): void {
    const reader = new FrameReader();
    let session: Session | undefined;
    socket.on("data", (chunk: Buffer) => {
      let frames: GuestExecFrame[];
      try {
        frames = reader.push(new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength));
      } catch (error) {
        this.log(`bad frame from a shim: ${(error as Error).message}`);
        socket.destroy();
        return;
      }
      for (const frame of frames) {
        if (session === undefined) {
          if (frame.kind !== FrameKind.START) {
            socket.destroy();
            return;
          }
          session = this.start(socket, frame.payload);
        } else {
          this.control(session, frame);
        }
      }
    });
    socket.on("error", () => {});
    socket.on("close", () => {
      // A shim that goes away before its program ends was killed: so is
      // the program, which the shim stood for.
      if (session !== undefined) this.kill(session);
    });
  }

  private start(socket: Socket, payload: Uint8Array): Session | undefined {
    let request;
    try {
      request = decodeStart(payload);
    } catch (error) {
      socket.end(encodeFrame(FrameKind.ERROR, new TextEncoder().encode((error as Error).message)));
      return undefined;
    }
    const session = new Session(socket, request.tty !== null);
    const path = text(request.path);
    const argv = request.argv.map(text);
    const began = Date.now();
    const host = this.requireHost();
    host.spawn(path, argv, {
      env: request.env.map(text),
      cwd: text(request.cwd),
      uid: this.options.uid,
      gid: this.options.gid,
      groups: this.options.groups,
      pty: session.pty,
      ptyRows: request.tty?.rows,
      ptyCols: request.tty?.cols,
      stdin: "open",
    }).then(({ pid, exit }) => {
      // This runs before the program's first output can arrive.
      session.pid = pid;
      this.roots.set(pid, session);
      this.routes.set(pid, pid);
      this.log(`start ${pid} ${path} ${JSON.stringify(argv.slice(1))}`);
      session.send(FrameKind.STARTED, encodePid(pid));
      for (const frame of session.early.splice(0)) this.control(session, frame);
      this.flushUnrouted();
      if (session.socket.destroyed) this.kill(session);
      return exit;
    }).then((status) => {
      session.exited = true;
      const signal = status > 128 && session.signalled.has(status - 128) ? status - 128 : 0;
      this.log(`exit ${session.pid} status ${status}${signal ? ` (signal ${signal})` : ""} after ${Date.now() - began} ms`);
      session.socket.end(encodeFrame(FrameKind.EXIT, encodeExit(status, signal)));
    }).catch((error: Error) => {
      session.exited = true;
      this.log(`cannot run ${path}: ${error.message}`);
      session.socket.end(encodeFrame(FrameKind.ERROR, new TextEncoder().encode(`${path}: ${error.message}`)));
    });
    return session;
  }

  /** The shim is gone. A program that has yet to start hears of it then. */
  private kill(session: Session): void {
    if (session.pid === undefined || session.exited) return;
    void this.requireHost().signalProcess(session.pid, SIGKILL).catch(() => {});
  }

  private control(session: Session | undefined, frame: GuestExecFrame): void {
    if (session === undefined || session.exited) return;
    if (session.pid === undefined) {
      session.early.push(frame);
      return;
    }
    switch (frame.kind) {
      case FrameKind.STDIN:
        this.input(session, frame.payload);
        break;
      case FrameKind.STDIN_EOF:
        this.input(session, null);
        break;
      case FrameKind.SIGNAL: {
        const signal = decodeSignal(frame.payload);
        session.signalled.add(signal);
        void this.requireHost().signalProcess(session.pid, signal).catch(() => {});
        break;
      }
      case FrameKind.RESIZE: {
        const { rows, cols } = decodeResize(frame.payload);
        if (session.pty) this.requireHost().ptyResize(session.pid, rows, cols);
        break;
      }
      default:
        session.socket.destroy();
    }
  }

  /** Bytes for the program's standard input, or `null` for its end. */
  private input(session: Session, data: Uint8Array | null): void {
    const host = this.requireHost();
    if (session.pid === undefined) return;
    if (session.pty) {
      // A terminal's input has no end of file; ^D arrives as a byte.
      if (data !== null) host.ptyWrite(session.pid, data);
    } else if (data === null) {
      host.setStdinData(session.pid, new Uint8Array());
    } else {
      host.appendStdinData(session.pid, data);
    }
  }

  private output(pid: number, kind: number, data: Uint8Array): void {
    const root = this.rootOf(pid);
    if (root === undefined) {
      // Not linked to a session yet: its spawn event or its session's start
      // has not been seen. Hold it, within a bound.
      const held = this.unrouted.get(pid) ?? [];
      held.push({ kind, data: data.slice() });
      this.unrouted.set(pid, held);
      this.unroutedBytes += data.byteLength;
      while (this.unroutedBytes > MAX_UNROUTED_BYTES && this.unrouted.size > 0) {
        const [oldest, chunks] = this.unrouted.entries().next().value!;
        this.unrouted.delete(oldest);
        for (const chunk of chunks) this.unroutedBytes -= chunk.data.byteLength;
        this.log(`dropped output of pid ${oldest}, which belongs to no session`);
      }
      return;
    }
    const session = this.roots.get(root)!;
    // A session's root has ended: its shim is gone, and so is the reader of
    // a background process's output, as for a native program.
    if (!session.exited) session.send(kind, data);
  }

  private rootOf(pid: number): number | undefined {
    const known = this.routes.get(pid);
    if (known !== undefined) return known;
    const chain: number[] = [];
    let current: number | undefined = pid;
    for (let depth = 0; current !== undefined && depth < MAX_ANCESTRY_DEPTH; depth++) {
      const route = this.routes.get(current);
      if (route !== undefined) {
        for (const member of chain) this.routes.set(member, route);
        return route;
      }
      chain.push(current);
      current = this.parents.get(current);
    }
    return undefined;
  }

  private flushUnrouted(): void {
    for (const [pid, chunks] of this.unrouted) {
      if (this.rootOf(pid) === undefined) continue;
      this.unrouted.delete(pid);
      for (const chunk of chunks) {
        this.unroutedBytes -= chunk.data.byteLength;
        this.output(pid, chunk.kind, chunk.data);
      }
    }
  }

  private requireHost(): GuestExecHost {
    if (this.host === undefined) throw new Error("guest exec daemon has no computer attached");
    return this.host;
  }

  private log(line: string): void {
    this.options.log?.(line);
  }
}
