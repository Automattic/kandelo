/**
 * SDK tool delegation (Node host only): run a guest's SDK compiler, archiver
 * or symbol lister as the build machine's native SDK tool.
 *
 * The guest SDK driver (`kandelo-cc`, crates/kandelo-cc/src/delegate/client.rs)
 * connects to this machine-local service before it does anything else. When
 * the operator enabled delegation for the program it was started as, the
 * service starts the native driver's supervisor (`kandelo-cc delegate`,
 * crates/kandelo-cc/src/delegate/supervisor.rs), which maps the command's
 * guest paths onto the host-backed mounts or refuses. A refusal, or no
 * service at all, means the tool runs in the guest exactly as it would have.
 *
 * The guest process stays a real guest process with its pid: its parent
 * waits for it, it relays the native tool's output to its own descriptors,
 * forwards the signals it receives, and exits the way the tool exited.
 *
 * Trust boundary: a delegated tool acts with the host user's permissions on
 * the host-backed mounts, not with the guest's credentials, and any guest
 * process can ask. What a guest can obtain is what running a listed
 * program inside the guest would compute, executed natively: the five SDK
 * tool modes of the native driver, with every path confined to the mounts.
 * See docs/sdk-guide.md, "Running SDK tools natively".
 */
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, mkdirSync, realpathSync, rmSync, symlinkSync, writeFileSync, chmodSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, posix } from "node:path";
import type { Readable, Writable } from "node:stream";

import type { HostTcpConnection, HostTcpService } from "./networking/host-tcp-service";
import { MAX_VFS_FILE_RANGE_BYTES } from "./vfs/file-range";
import type { VfsDirEntrySnapshot } from "./vfs/vfs";

/** The service address and port the guest driver asks (delegate/mod.rs). */
export const SDK_TOOL_DELEGATION_ADDRESS = "192.0.2.1";
export const SDK_TOOL_DELEGATION_PORT = 7024;
const PROTOCOL_VERSION = "1";

const FRAME = {
  open: 1, stdin: 2, stdinEof: 3, signal: 4,
  accept: 16, refuse: 17, stdout: 18, stderr: 19, exit: 20,
} as const;
const MAX_FRAME_PAYLOAD = 4 * 1024 * 1024;
/** Output is sent in frames no larger than this. */
const OUTPUT_FRAME_BYTES = 64 * 1024;

/** Driver names whose tool may run natively, by the tool they select. */
const DELEGABLE_NAMES: Record<string, string> = {
  cc: "cc", c89: "cc", c99: "cc", clang: "cc", "wasm32posix-cc": "cc",
  "c++": "c++", "clang++": "c++", "wasm32posix-c++": "c++",
  "wasm32posix-ar": "ar", "wasm32posix-ranlib": "ranlib", "wasm32posix-nm": "nm",
};

/**
 * The SDK driver programs a Kandelo SDK image installs in /usr/bin that
 * select a delegable tool. Programs missing from an image are skipped.
 */
export const SDK_DRIVER_PROGRAMS: readonly string[] = [
  "cc", "c89", "c99", "c++", "clang", "clang++",
  "wasm32posix-cc", "wasm32posix-c++", "wasm32posix-ar", "wasm32posix-ranlib", "wasm32posix-nm",
].map((name) => `/usr/bin/${name}`);

/** Request fields a guest may send; the service adds the rest. */
const GUEST_FIELDS = new Set(["version", "name", "program", "cwd", "umask", "rlimit-cpu", "rlimit-fsize", "arg", "env"]);

/** Guest signal numbers (Linux numbering) the guest may forward, by name. */
const FORWARDED_SIGNALS: Record<number, NodeJS.Signals> = {
  1: "SIGHUP", 2: "SIGINT", 3: "SIGQUIT", 10: "SIGUSR1", 12: "SIGUSR2", 15: "SIGTERM",
};
/** Guest numbers for the signals the supervisor reports by name. */
const GUEST_SIGNAL_NUMBERS: Record<string, number> = {
  HUP: 1, INT: 2, QUIT: 3, ILL: 4, TRAP: 5, ABRT: 6, BUS: 7, FPE: 8, KILL: 9, USR1: 10,
  SEGV: 11, USR2: 12, PIPE: 13, ALRM: 14, TERM: 15, XCPU: 24, XFSZ: 25, SYS: 31,
};

/** The guest SDK the native SDK must match (docs/filesystem-layout.md). */
const GUEST_SDK_DIR = "/usr/lib/kandelo/wasm32posix";
const GUEST_CLANG_RESOURCE_PARENT = "/usr/lib/llvm/lib/clang";

const S_IFMT = 0o170000;
const S_IFDIR = 0o040000;
const S_IFREG = 0o100000;
const S_IFLNK = 0o120000;

export interface SdkToolDelegationOptions {
  /**
   * Guest paths of the SDK driver programs whose runs may be delegated, for
   * example `/usr/bin/cc`. Each name must select an SDK compile, link,
   * archive or symbol tool (`cc`, `c89`, `c99`, `clang`, `c++`, `clang++`,
   * `wasm32posix-{cc,c++,ar,ranlib,nm}`).
   */
  programs: readonly string[];
  /** The build machine's SDK driver: kandelo-cc built for this host. */
  driver: string;
  /**
   * Environment for the native SDK (default: this process's). It chooses
   * the native LLVM (`WASM_POSIX_LLVM_DIR`, `LLVM_BIN` or `PATH`); the guest
   * decides everything a guest tool would have read from its own.
   */
  env?: Readonly<Record<string, string | undefined>>;
  /** Called once per request with what was decided and why. */
  onDecision?: (decision: SdkToolDecision) => void;
}

export interface SdkToolDecision {
  pid: number;
  /** The driver name the guest ran (argv[0]'s basename). */
  name: string;
  args: readonly string[];
  delegated: boolean;
  /** Why the tool ran in the guest; absent when delegated. */
  reason?: string;
  /** How the native tool ended, once it has. */
  exit?: { status: number } | { signal: string };
}

export interface SdkToolDelegationMount {
  mountPoint: string;
  hostPath: string;
  readonly?: boolean;
}

/** What the service needs from its NodeKernelHost. */
export interface SdkToolDelegationHost {
  serveHostTcp(address: string, port: number, accept: (connection: HostTcpConnection) => void): Promise<HostTcpService>;
  readDirFromVfs(path: string): Promise<VfsDirEntrySnapshot[] | null>;
  readFileRangeFromVfs(path: string, offset: number, length: number): Promise<Uint8Array | null>;
}

/** Validate operator options before the machine boots. */
export function validateSdkToolDelegationOptions(options: SdkToolDelegationOptions): void {
  if (!Array.isArray(options.programs) || options.programs.length === 0) {
    throw new Error("sdkToolDelegation.programs must list at least one guest program");
  }
  for (const program of options.programs) {
    if (typeof program !== "string" || !program.startsWith("/") || program.includes("\0")) {
      throw new Error(`sdkToolDelegation.programs: ${JSON.stringify(program)} is not an absolute guest path`);
    }
    if (!(posix.basename(program) in DELEGABLE_NAMES)) {
      throw new Error(`sdkToolDelegation.programs: ${program} does not name a delegable SDK tool`);
    }
  }
  if (typeof options.driver !== "string" || !options.driver.startsWith("/")) {
    throw new Error("sdkToolDelegation.driver must be an absolute host path to the native SDK driver");
  }
}

interface PreparedSdk {
  /** Real guest path of each listed program, by driver name. */
  programs: Map<string, Set<string>>;
  /** Supervisor request fields the service adds to every request. */
  fields: [string, string][];
}

export class SdkToolDelegationService {
  private service?: HostTcpService;
  private prepared?: Promise<PreparedSdk>;
  private readonly work: string;
  private readonly running = new Set<Run>();
  private closed = false;

  private constructor(
    private readonly host: SdkToolDelegationHost,
    private readonly options: SdkToolDelegationOptions,
    private readonly mounts: readonly SdkToolDelegationMount[],
  ) {
    this.work = mkdtempSync(join(tmpdir(), "kandelo-sdk-delegation-"));
  }

  static async start(
    host: SdkToolDelegationHost,
    options: SdkToolDelegationOptions,
    mounts: readonly SdkToolDelegationMount[],
  ): Promise<SdkToolDelegationService> {
    validateSdkToolDelegationOptions(options);
    const service = new SdkToolDelegationService(host, options, mounts);
    try {
      service.service = await host.serveHostTcp(
        SDK_TOOL_DELEGATION_ADDRESS, SDK_TOOL_DELEGATION_PORT, (connection) => service.accept(connection),
      );
    } catch (error) {
      service.removeWork();
      throw error;
    }
    return service;
  }

  /** Stop answering, kill native tools still running, remove the SDK copy. */
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    this.service?.close();
    for (const run of this.running) run.kill();
    await Promise.allSettled([...this.running].map((run) => run.finished));
    this.removeWork();
  }

  private removeWork(): void {
    rmSync(this.work, { recursive: true, force: true });
  }

  private accept(connection: HostTcpConnection): void {
    if (this.closed) { connection.abort(); return; }
    const run = new Run(connection, this);
    this.running.add(run);
    void run.serve().finally(() => this.running.delete(run));
  }

  /** @internal */
  decide(decision: SdkToolDecision): void {
    try { this.options.onDecision?.(decision); } catch { /* the operator's callback */ }
  }

  /** @internal The SDK facts every request needs, gathered on first use. */
  prepare(): Promise<PreparedSdk> {
    this.prepared ??= this.prepareSdk();
    return this.prepared;
  }

  /** @internal */
  get driver(): string { return this.options.driver; }

  /** @internal */
  get operatorEnv(): Record<string, string> {
    const env: Record<string, string> = {};
    for (const [key, value] of Object.entries(this.options.env ?? process.env)) {
      if (value !== undefined) env[key] = value;
    }
    return env;
  }

  private async prepareSdk(): Promise<PreparedSdk> {
    const programs = new Map<string, Set<string>>();
    for (const program of this.options.programs) {
      const real = await resolveGuestPath(this.host, program);
      if (real === null) continue; // Not in this machine's image: nothing to match.
      const name = posix.basename(program);
      if (!programs.has(name)) programs.set(name, new Set());
      programs.get(name)!.add(real);
    }

    // The native SDK compiles against a copy of the guest's own sysroot and
    // glue, so both tools read the same headers and libraries.
    const sdk = join(this.work, "sdk");
    const sysroot = join(sdk, "sysroot");
    const glue = join(sdk, "glue");
    for (const [guest, host] of [[`${GUEST_SDK_DIR}/sysroot`, sysroot], [`${GUEST_SDK_DIR}/glue`, glue]] as const) {
      if (!await copyGuestTree(this.host, guest, host)) {
        throw new Error(`the guest has no SDK at ${guest}`);
      }
    }

    // Clang's own headers: the same version on both sides, named by the
    // guest path in everything the tool writes.
    const versions = (await this.host.readDirFromVfs(GUEST_CLANG_RESOURCE_PARENT) ?? [])
      .filter((entry) => (entry.mode & S_IFMT) === S_IFDIR);
    if (versions.length !== 1) {
      throw new Error(`the guest SDK has ${versions.length} clang resource directories in ${GUEST_CLANG_RESOURCE_PARENT}`);
    }
    const guestResource = `${GUEST_CLANG_RESOURCE_PARENT}/${versions[0]!.name}`;
    const nativeResource = realpathSync(await this.nativeResourceDir());
    if (basename(nativeResource) !== versions[0]!.name) {
      throw new Error(
        `the native clang (${nativeResource}) is not the guest SDK's clang ${versions[0]!.name}`,
      );
    }

    const tmp = join(this.work, "tmp");
    mkdirSync(tmp, { recursive: true });
    const fields: [string, string][] = [];
    for (const mount of this.mounts) {
      fields.push(["mount", `${mount.readonly ? "ro" : "rw"} ${mount.mountPoint} ${mount.hostPath}`]);
    }
    const real = (path: string) => realpathSync(path);
    fields.push(["sdk-root", `${GUEST_SDK_DIR}/sysroot ${real(sysroot)}`]);
    fields.push(["sdk-root", `${GUEST_SDK_DIR}/glue ${real(glue)}`]);
    fields.push(["sdk-sysroot", real(sysroot)]);
    fields.push(["sdk-glue", real(glue)]);
    fields.push(["translate", `${nativeResource} ${guestResource}`]);
    fields.push(["tmpdir", real(tmp)]);
    for (const [key, value] of Object.entries(this.operatorEnv)) {
      if (!key.includes("=") && !key.includes("\0") && !value.includes("\0")) {
        fields.push(["tool-env", `${key}=${value}`]);
      }
    }
    return { programs, fields };
  }

  private nativeResourceDir(): Promise<string> {
    return new Promise((resolve, reject) => {
      const child = spawn(this.options.driver, ["-print-resource-dir"], {
        env: { ...this.operatorEnv, WASM_POSIX_INVOKED_AS: "wasm32posix-cc" },
        stdio: ["ignore", "pipe", "pipe"],
      });
      let out = "";
      let err = "";
      child.stdout!.on("data", (chunk: Buffer) => { out += chunk.toString(); });
      child.stderr!.on("data", (chunk: Buffer) => { err += chunk.toString(); });
      child.on("error", reject);
      child.on("close", (code) => {
        const dir = out.trim();
        if (code === 0 && dir.startsWith("/")) resolve(dir);
        else reject(new Error(`cannot find the native clang's resource directory: ${err.trim() || `exit ${code}`}`));
      });
    });
  }
}

/** Resolve symlinks in a guest rootfs path; `null` if it does not exist. */
async function resolveGuestPath(host: SdkToolDelegationHost, path: string): Promise<string | null> {
  let pending = path.split("/").filter((part) => part !== "");
  const resolved: string[] = [];
  let links = 0;
  while (pending.length > 0) {
    const part = pending.shift()!;
    if (part === ".") continue;
    if (part === "..") { resolved.pop(); continue; }
    const parent = `/${resolved.join("/")}`;
    const entry = (await host.readDirFromVfs(parent))?.find((candidate) => candidate.name === part);
    if (entry === undefined) return null;
    if ((entry.mode & S_IFMT) === S_IFLNK && entry.target !== undefined) {
      if (++links > 40) return null;
      const target = entry.target.split("/").filter((p) => p !== "");
      if (entry.target.startsWith("/")) resolved.length = 0;
      pending = [...target, ...pending];
      continue;
    }
    resolved.push(part);
  }
  return `/${resolved.join("/")}`;
}

const COPY_CHUNK = MAX_VFS_FILE_RANGE_BYTES;

/** Copy a guest rootfs directory tree to a host directory. */
async function copyGuestTree(host: SdkToolDelegationHost, guest: string, destination: string): Promise<boolean> {
  const entries = await host.readDirFromVfs(guest);
  if (entries === null) return false;
  mkdirSync(destination, { recursive: true });
  const files: { guest: string; host: string; size: number; mode: number }[] = [];
  const directories: [string, string][] = [];
  for (const entry of entries) {
    const from = `${guest}/${entry.name}`;
    const to = join(destination, entry.name);
    switch (entry.mode & S_IFMT) {
      case S_IFDIR: directories.push([from, to]); break;
      case S_IFLNK: symlinkSync(entry.target ?? "", to); break;
      case S_IFREG: files.push({ guest: from, host: to, size: entry.size, mode: entry.mode & 0o777 }); break;
      default: break; // Devices and sockets have no place in an SDK.
    }
  }
  // A few reads in flight: each is a round trip to the kernel worker.
  let next = 0;
  await Promise.all(Array.from({ length: 8 }, async () => {
    while (next < files.length) {
      const file = files[next++]!;
      const parts: Uint8Array[] = [];
      for (let offset = 0; offset < file.size;) {
        const bytes = await host.readFileRangeFromVfs(file.guest, offset, Math.min(COPY_CHUNK, file.size - offset));
        if (bytes === null || bytes.byteLength === 0) break;
        parts.push(bytes);
        offset += bytes.byteLength;
      }
      const data = Buffer.concat(parts);
      if (data.byteLength !== file.size) throw new Error(`the guest SDK file ${file.guest} changed while it was copied`);
      writeFileSync(file.host, data);
      chmodSync(file.host, file.mode);
    }
  }));
  for (const [from, to] of directories) await copyGuestTree(host, from, to);
  return true;
}

function encodeFrame(kind: number, payload: Uint8Array = new Uint8Array()): Uint8Array {
  const frame = new Uint8Array(5 + payload.byteLength);
  frame[0] = kind;
  new DataView(frame.buffer).setUint32(1, payload.byteLength, true);
  frame.set(payload, 5);
  return frame;
}

function encodeFields(fields: readonly (readonly [string, string])[]): Uint8Array {
  return Buffer.concat(fields.map(([key, value]) => Buffer.from(`${key}=${value}\0`, "utf8")));
}

function decodeFields(bytes: Uint8Array): [string, string][] | null {
  if (bytes.byteLength === 0) return [];
  if (bytes[bytes.byteLength - 1] !== 0) return null;
  const text = new TextDecoder("utf-8", { fatal: true });
  const fields: [string, string][] = [];
  let start = 0;
  for (let i = 0; i < bytes.byteLength; i++) {
    if (bytes[i] !== 0) continue;
    let field: string;
    try { field = text.decode(bytes.subarray(start, i)); } catch { return null; }
    const split = field.indexOf("=");
    if (split <= 0) return null;
    fields.push([field.slice(0, split), field.slice(split + 1)]);
    start = i + 1;
  }
  return fields;
}

/** Reads frames from the guest's half of the connection. */
class FrameReader {
  private buffer = new Uint8Array(0);
  private readonly reader: ReadableStreamDefaultReader<Uint8Array>;
  constructor(stream: ReadableStream<Uint8Array>) { this.reader = stream.getReader(); }

  /** The next frame, or `null` at the end of the stream. Throws on a malformed one. */
  async next(): Promise<{ kind: number; payload: Uint8Array } | null> {
    for (;;) {
      if (this.buffer.byteLength >= 5) {
        const length = new DataView(this.buffer.buffer, this.buffer.byteOffset).getUint32(1, true);
        if (length > MAX_FRAME_PAYLOAD) throw new Error("oversized frame");
        if (this.buffer.byteLength >= 5 + length) {
          const kind = this.buffer[0]!;
          const payload = this.buffer.slice(5, 5 + length);
          this.buffer = this.buffer.subarray(5 + length);
          return { kind, payload };
        }
      }
      const { value, done } = await this.reader.read();
      if (done) {
        if (this.buffer.byteLength !== 0) throw new Error("truncated frame");
        return null;
      }
      const joined = new Uint8Array(this.buffer.byteLength + value.byteLength);
      joined.set(this.buffer);
      joined.set(value, this.buffer.byteLength);
      this.buffer = joined;
    }
  }

  cancel(): void { void this.reader.cancel().catch(() => {}); }
}

/** One guest request, from OPEN to the native tool's EXIT. */
class Run {
  readonly finished: Promise<void>;
  private resolveFinished!: () => void;
  private readonly writer: WritableStreamDefaultWriter<Uint8Array>;
  private sending: Promise<void> = Promise.resolve();
  private supervisor?: ChildProcess;
  /** The native tool's process group, once it runs. */
  private toolGroup?: number;
  private pendingSignals: NodeJS.Signals[] = [];
  private ended = false;

  constructor(private readonly connection: HostTcpConnection, private readonly owner: SdkToolDelegationService) {
    this.finished = new Promise((resolve) => { this.resolveFinished = resolve; });
    this.writer = connection.writable.getWriter();
  }

  /** Send one frame, after every frame sent before it. */
  private send(kind: number, payload?: Uint8Array): Promise<void> {
    this.sending = this.sending.then(() => this.writer.write(encodeFrame(kind, payload))).catch(() => {});
    return this.sending;
  }

  private async sendOutput(kind: number, data: Uint8Array): Promise<void> {
    for (let offset = 0; offset < data.byteLength; offset += OUTPUT_FRAME_BYTES) {
      await this.send(kind, data.subarray(offset, offset + OUTPUT_FRAME_BYTES));
    }
  }

  private async finish(): Promise<void> {
    this.ended = true;
    await this.sending;
    await this.writer.close().catch(() => {});
  }

  kill(): void {
    if (this.toolGroup !== undefined) {
      try { process.kill(-this.toolGroup, "SIGKILL"); } catch { /* already gone */ }
    }
    if (this.supervisor?.exitCode === null) this.supervisor.kill("SIGKILL");
    this.connection.abort();
  }

  async serve(): Promise<void> {
    const reader = new FrameReader(this.connection.readable);
    const pid = this.connection.peer.pid;
    let name = "";
    let args: string[] = [];
    const refuse = async (reason: string) => {
      this.owner.decide({ pid, name, args, delegated: false, reason });
      await this.send(FRAME.refuse, Buffer.from(reason, "utf8"));
      await this.finish();
    };
    try {
      let open;
      try { open = await reader.next(); } catch { open = null; }
      if (open === null || open.kind !== FRAME.open) {
        this.connection.abort();
        return;
      }
      const fields = decodeFields(open.payload);
      if (fields === null) return await refuse("malformed request");
      args = fields.filter(([key]) => key === "arg").map(([, value]) => value);
      name = fields.find(([key]) => key === "name")?.[1] ?? "";
      const unknown = fields.find(([key]) => !GUEST_FIELDS.has(key));
      if (unknown) return await refuse(`unknown request field ${unknown[0]}`);
      if (fields.find(([key]) => key === "version")?.[1] !== PROTOCOL_VERSION) {
        return await refuse("the guest driver speaks another delegation protocol version");
      }
      const program = fields.find(([key]) => key === "program")?.[1] ?? "";
      let prepared: PreparedSdk;
      try { prepared = await this.owner.prepare(); } catch (error) {
        return await refuse(`delegation is unavailable: ${error instanceof Error ? error.message : String(error)}`);
      }
      const allowed = prepared.programs.get(name);
      if (allowed === undefined) return await refuse(`${name} is not a delegated program`);
      if (!allowed.has(program)) return await refuse(`${program} is not the delegated ${name}`);

      await this.runSupervisor(encodeFields([...fields.filter(([key]) => key !== "version" && key !== "program"), ...prepared.fields]), reader, {
        pid, name, args,
        refuse,
      });
    } catch (error) {
      this.kill();
      this.owner.decide({ pid, name, args, delegated: false, reason: `delegation failed: ${error instanceof Error ? error.message : String(error)}` });
    } finally {
      reader.cancel();
      this.resolveFinished();
    }
  }

  private async runSupervisor(
    request: Uint8Array,
    reader: FrameReader,
    context: { pid: number; name: string; args: string[]; refuse: (reason: string) => Promise<void> },
  ): Promise<void> {
    const child = spawn(this.owner.driver, ["delegate"], {
      env: { ...this.owner.operatorEnv, WASM_POSIX_INVOKED_AS: "kandelo-cc" },
      stdio: ["pipe", "pipe", "pipe", "pipe", "pipe"],
    });
    this.supervisor = child;
    const spawned = new Promise<Error | null>((resolve) => {
      child.once("spawn", () => resolve(null));
      child.once("error", (error) => resolve(error));
    });
    const startError = await spawned;
    if (startError !== null) return context.refuse(`cannot start the native SDK driver: ${startError.message}`);
    const exited = new Promise<void>((resolve) => child.once("close", () => resolve()));
    (child.stdio[3] as Writable).end(Buffer.from(request));
    const stdin = child.stdin!;
    stdin.on("error", () => {});

    // Report lines: refuse | accept | pid | exit | signal | error.
    const lines = lineReader(child.stdio[4] as Readable);
    const first = await lines.next();
    if (first === null || !first.startsWith("accept ")) {
      await exited;
      const reason = first?.startsWith("refuse ") ? first.slice(7)
        : first?.startsWith("error ") ? `the native SDK driver failed: ${first.slice(6)}`
          : "the native SDK driver ended without an answer";
      return context.refuse(reason);
    }
    const consume = first === "accept stdin=consume";
    await this.send(FRAME.accept, encodeFields([["stdin", consume ? "consume" : "none"]]));
    if (!consume) stdin.end();

    const pump = async (stream: Readable, kind: number) => {
      for await (const chunk of stream) await this.sendOutput(kind, chunk as Buffer);
    };
    const output = Promise.all([pump(child.stdout!, FRAME.stdout), pump(child.stderr!, FRAME.stderr)]);

    // Frames from the guest: standard input and signals, until it ends.
    let guestGone = false;
    const fromGuest = (async () => {
      for (;;) {
        let frame;
        try { frame = await reader.next(); } catch { frame = null; }
        if (frame === null) {
          // The guest process is gone (killed, or its connection reset)
          // before the tool finished: nothing waits for the tool any more.
          if (!this.ended) { guestGone = true; this.kill(); }
          return;
        }
        if (frame.kind === FRAME.stdin && consume) {
          if (!stdin.writableEnded && !stdin.write(frame.payload)) {
            await new Promise<void>((resolve) => stdin.once("drain", () => resolve()));
          }
        } else if (frame.kind === FRAME.stdinEof) {
          stdin.end();
        } else if (frame.kind === FRAME.signal && frame.payload.byteLength === 4) {
          const signal = FORWARDED_SIGNALS[new DataView(frame.payload.buffer, frame.payload.byteOffset).getUint32(0, true)];
          if (signal === undefined) continue;
          if (this.toolGroup === undefined) this.pendingSignals.push(signal);
          else { try { process.kill(-this.toolGroup, signal); } catch { /* already gone */ } }
        }
      }
    })();

    let outcome: SdkToolDecision["exit"];
    let failure: string | undefined;
    for (let line = await lines.next(); line !== null; line = await lines.next()) {
      if (line.startsWith("pid ")) {
        this.toolGroup = Number(line.slice(4));
        for (const signal of this.pendingSignals.splice(0)) {
          try { process.kill(-this.toolGroup, signal); } catch { /* already gone */ }
        }
      } else if (line.startsWith("exit ")) {
        outcome = { status: Number(line.slice(5)) };
      } else if (line.startsWith("signal ")) {
        outcome = { signal: line.slice(7) };
      } else if (line.startsWith("error ")) {
        failure = line.slice(6);
      }
    }
    await output;
    await exited;
    this.toolGroup = undefined;
    if (guestGone) {
      this.owner.decide({ ...context, delegated: true, exit: { signal: "KILL" } });
      return;
    }
    if (failure !== undefined) {
      await this.sendOutput(FRAME.stderr, Buffer.from(`${context.name}: the native SDK tool failed: ${failure}\n`));
      if (outcome === undefined || ("status" in outcome && outcome.status === 0)) outcome = { status: 1 };
    }
    outcome ??= { status: 1 };
    const exit = new Uint8Array(5);
    if ("signal" in outcome) {
      exit[0] = 1;
      new DataView(exit.buffer).setUint32(1, GUEST_SIGNAL_NUMBERS[outcome.signal] ?? 9, true);
    } else {
      new DataView(exit.buffer).setUint32(1, outcome.status & 0xff, true);
    }
    this.owner.decide({ ...context, delegated: true, exit: outcome });
    await this.send(FRAME.exit, exit);
    await this.finish();
    void fromGuest;
  }
}

/** Newline-terminated lines from a stream; `null` at its end. */
function lineReader(stream: Readable): { next(): Promise<string | null> } {
  let buffer = "";
  const lines: string[] = [];
  let ended = false;
  let wake: (() => void) | undefined;
  stream.setEncoding("utf8");
  stream.on("data", (chunk: string) => {
    buffer += chunk;
    let newline;
    while ((newline = buffer.indexOf("\n")) >= 0) {
      lines.push(buffer.slice(0, newline));
      buffer = buffer.slice(newline + 1);
    }
    wake?.();
  });
  stream.on("end", () => { ended = true; wake?.(); });
  stream.on("error", () => { ended = true; wake?.(); });
  return {
    async next() {
      while (lines.length === 0 && !ended) await new Promise<void>((resolve) => { wake = resolve; });
      return lines.shift() ?? null;
    },
  };
}
