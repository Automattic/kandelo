/**
 * SDK tool delegation (Node host only): run a guest's SDK compiler, archiver
 * or symbol lister as the build machine's native SDK tool.
 *
 * The guest's SDK driver connects to this computer-local service before it does
 * anything else. The native driver runs the service
 * (`kandelo-cc delegate --service`, crates/kandelo-cc/src/delegate/service.rs)
 * and decides everything the guest sees. A refusal, or no service at all, means
 * the tool runs in the guest exactly as it would have.
 *
 * WHY TypeScript: only this host has the guest's connections and files. This
 * module passes both to the native service without reading them.
 *
 * Trust boundary: a delegated tool acts with the host user's permissions on
 * the host-backed mounts, not with the guest's credentials, and any guest
 * process can ask; the program list decides which runs are eligible, not
 * who asks. What a guest can obtain is a run of one of the native driver's
 * five SDK tool modes, or of the rustc or Go tools the operator named. The
 * service confines all with an operating system sandbox to the mounts, the SDK copy,
 * its private directory, and the native toolchain. See docs/sdk-guide.md, "Running SDK tools natively".
 */
import { spawn, type ChildProcess } from "node:child_process";
import { connect } from "node:net";
import type { Readable } from "node:stream";
import { Duplex } from "node:stream";

import type { HostTcpConnection, HostTcpService } from "../networking/host-tcp-service";
import { MAX_VFS_FILE_RANGE_BYTES } from "../vfs/file-range";
import type { VfsDirEntrySnapshot } from "../vfs/vfs";

/** The service address and port the guest driver asks (delegate/mod.rs). */
const ADDRESS = "192.0.2.1";
const PORT = 7024;

/** Frame types (`host` in delegate/service.rs). */
const CONFIG = 1, ENTRIES = 2, BYTES = 3, ABSENT = 4;
const READY = 16, LIST = 17, READ = 18, DECISION = 19;

export interface SdkToolDelegationOptions {
  /**
   * Guest paths of the SDK driver programs whose runs may be delegated, for
   * example `/usr/bin/cc`. Each name must select an SDK compile, link,
   * archive or symbol tool. Absent, every such program a Kandelo SDK image
   * has in /usr/bin.
   */
  programs?: readonly string[];
  /** The build machine's SDK driver: kandelo-cc built for this host. */
  driver: string;
  /**
   * Environment for the native SDK (default: this process's). It chooses
   * the native LLVM (`WASM_POSIX_LLVM_DIR`, `LLVM_BIN` or `PATH`) and, if
   * it has them for guests, rustc (`WASM_POSIX_GUEST_RUSTC`) and Go's tools
   * (`WASM_POSIX_GUEST_GO_TOOLS`); the guest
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

/** What the service needs from its NodeComputer. */
export interface SdkToolDelegationHost {
  serveHostTcp(address: string, port: number, accept: (connection: HostTcpConnection) => void): Promise<HostTcpService>;
  readDirFromVfs(path: string): Promise<VfsDirEntrySnapshot[] | null>;
  readFileRangeFromVfs(path: string, offset: number, length: number): Promise<Uint8Array | null>;
}

function encodeFields(fields: readonly (readonly [string, string | number])[]): Buffer {
  return Buffer.from(fields.map(([key, value]) => `${key}=${value}\0`).join(""));
}

function frame(kind: number, ...payload: Uint8Array[]): Buffer {
  const header = Buffer.alloc(5);
  header[0] = kind;
  header.writeUInt32LE(payload.reduce((total, part) => total + part.byteLength, 0), 1);
  return Buffer.concat([header, ...payload]);
}

async function* frames(stream: Readable): AsyncGenerator<{ kind: number; payload: Buffer }> {
  let pending = Buffer.alloc(0);
  for await (const chunk of stream) {
    pending = Buffer.concat([pending, chunk as Buffer]);
    while (pending.length >= 5 && pending.length >= 5 + pending.readUInt32LE(1)) {
      const end = 5 + pending.readUInt32LE(1);
      yield { kind: pending[0]!, payload: pending.subarray(5, end) };
      pending = pending.subarray(end);
    }
  }
}

export class SdkToolDelegationService {
  private listening?: HostTcpService;

  private constructor(
    private readonly host: SdkToolDelegationHost,
    private readonly onDecision: ((decision: SdkToolDecision) => void) | undefined,
    private readonly native: ChildProcess,
    private readonly ended: Promise<void>,
    /** Where the native service takes guest connections, in its private directory. */
    readonly socket: string,
  ) {}

  static async start(
    host: SdkToolDelegationHost,
    options: SdkToolDelegationOptions,
    mounts: readonly SdkToolDelegationMount[],
  ): Promise<SdkToolDelegationService> {
    if (!options.driver.startsWith("/")) {
      throw new Error("sdkToolDelegation.driver must be an absolute host path to the native SDK driver");
    }
    if (options.programs?.length === 0) throw new Error("sdkToolDelegation.programs is empty");
    const native = spawn(options.driver, ["delegate", "--service"], {
      env: { ...(options.env ?? process.env), WASM_POSIX_INVOKED_AS: "kandelo-cc" },
      stdio: "pipe",
    });
    let stderr = "";
    native.stderr.on("data", (chunk: Buffer) => { stderr += chunk.toString(); });
    native.stdin.on("error", () => {});
    const ended = new Promise<void>((resolve) => {
      native.once("close", () => resolve());
      native.once("error", (error) => { stderr += error.message; resolve(); });
    });
    native.stdin.write(frame(CONFIG, encodeFields([
      ...(options.programs ?? []).map((program) => ["program", program] as const),
      ...mounts.map((mount) =>
        ["mount", `${mount.readonly ? "ro" : "rw"} ${mount.mountPoint} ${mount.hostPath}`] as const),
    ])));
    const requests = frames(native.stdout);
    const first = await requests.next();
    if (first.done || first.value.kind !== READY) {
      native.kill();
      await ended;
      throw new Error(`sdkToolDelegation: ${stderr.trim() || "the native SDK driver has no delegation service"}`);
    }
    const service = new SdkToolDelegationService(
      host, options.onDecision, native, ended, first.value.payload.toString(),
    );
    void service.answer(requests);
    try {
      service.listening = await host.serveHostTcp(ADDRESS, PORT, (connection) => service.accept(connection));
    } catch (error) {
      await service.close();
      throw error;
    }
    return service;
  }

  /** Stop answering. The native service kills its tools and removes its files. */
  async close(): Promise<void> {
    this.listening?.close();
    this.native.stdin!.end();
    await this.ended;
  }

  private async answer(requests: AsyncIterable<{ kind: number; payload: Buffer }>): Promise<void> {
    for await (const { kind, payload } of requests) {
      if (kind === DECISION) {
        try { this.onDecision?.(JSON.parse(payload.toString())); } catch { /* the operator's callback */ }
      } else {
        const id = payload.subarray(0, 4);
        void this.read(kind, payload.subarray(4)).catch(() => null).then((found) => {
          this.native.stdin!.write(found === null ? frame(ABSENT, id) : frame(found.kind, id, found.bytes));
        });
      }
    }
  }

  private async read(kind: number, payload: Buffer): Promise<{ kind: number; bytes: Uint8Array } | null> {
    if (kind === LIST) {
      const entries = await this.host.readDirFromVfs(payload.toString());
      return entries && { kind: ENTRIES, bytes: encodeFields(entries.flatMap((entry) => [
        ["name", entry.name], ["mode", entry.mode], ["size", entry.size],
        ...(entry.target === undefined ? [] : [["target", entry.target] as const]),
      ] as const)) };
    }
    if (kind !== READ) return null;
    const length = Math.min(payload.readUInt32LE(8), MAX_VFS_FILE_RANGE_BYTES);
    const offset = Number(payload.readBigUInt64LE(0));
    const bytes = await this.host.readFileRangeFromVfs(payload.toString("utf8", 12), offset, length);
    return bytes && { kind: BYTES, bytes };
  }

  private accept(connection: HostTcpConnection): void {
    const socket = connect({ path: this.socket, allowHalfOpen: true });
    const pid = Buffer.alloc(4);
    pid.writeUInt32LE(connection.peer.pid);
    socket.write(pid);
    const { readable, writable } = Duplex.toWeb(socket) as unknown as {
      readable: ReadableStream<Uint8Array>; writable: WritableStream<Uint8Array>;
    };
    // Either end closing early ends the other: a supervisor whose guest is
    // gone kills its tool, and a guest without an answer runs its own.
    connection.readable.pipeTo(writable).catch(() => {});
    readable.pipeTo(connection.writable).catch(() => connection.abort());
  }
}
