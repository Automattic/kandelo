/**
 * SDK tool delegation (Node host only): run a guest's SDK compiler, archiver
 * or symbol lister as the build machine's native SDK tool.
 *
 * The guest SDK driver (`kandelo-cc`, crates/kandelo-cc/src/delegate/client.rs)
 * connects to this machine-local service before it does anything else. For
 * each connection the service starts the native driver's supervisor
 * (`kandelo-cc delegate`, crates/kandelo-cc/src/delegate/supervisor.rs) and
 * passes the connection's bytes to it and back without reading them. The
 * supervisor decides everything the guest sees: whether the operator listed
 * the program, whether every path maps onto a host-backed mount, and how
 * the tool ran. A refusal, or no service at all, means the tool runs in the
 * guest exactly as it would have.
 *
 * This service provides what only the host can: the connection, a native
 * copy of the guest's SDK read out of the guest filesystem, a private
 * temporary directory and SDK glue cache, the operator's configuration, the
 * supervisor's reports to `onDecision`, and killing native processes when
 * the machine goes away.
 *
 * Trust boundary: a delegated tool acts with the host user's permissions on
 * the host-backed mounts, not with the guest's credentials, and any guest
 * process can ask; the program list decides which runs are eligible, not
 * who asks. What a guest can obtain is a run of one of the native driver's
 * five SDK tool modes, which the supervisor confines with an operating
 * system sandbox to the mounts, the SDK copy, this service's private
 * temporary directory and glue cache, and the native toolchain.
 * See docs/sdk-guide.md, "Running SDK tools natively".
 */
import { execFile, spawn, type ChildProcess } from "node:child_process";
import {
  chmodSync, closeSync, mkdtempSync, mkdirSync, openSync, realpathSync, rmSync, symlinkSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, posix } from "node:path";
import type { Readable } from "node:stream";

import type { HostTcpConnection, HostTcpService } from "./networking/host-tcp-service";
import { MAX_VFS_FILE_RANGE_BYTES } from "./vfs/file-range";
import type { VfsDirEntrySnapshot } from "./vfs/vfs";

/** The service address and port the guest driver asks (delegate/mod.rs). */
export const SDK_TOOL_DELEGATION_ADDRESS = "192.0.2.1";
export const SDK_TOOL_DELEGATION_PORT = 7024;
/**
 * The SDK driver programs a Kandelo SDK image installs in /usr/bin that
 * select a delegable tool. Programs missing from an image are skipped.
 */
export const SDK_DRIVER_PROGRAMS: readonly string[] = [
  "cc", "c89", "c99", "c++", "clang", "clang++", "gcc", "g++",
  "wasm32posix-cc", "wasm32posix-c++", "wasm32posix-ar", "wasm32posix-ranlib", "wasm32posix-nm",
].map((name) => `/usr/bin/${name}`);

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
   * archive or symbol tool (`cc`, `c89`, `c99`, `clang`, `gcc`, `c++`,
   * `clang++`, `g++`, `wasm32posix-{cc,c++,ar,ranlib,nm}`); the native driver checks the list
   * when the service starts.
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

/**
 * Check the shape of operator options before the machine boots. Which
 * programs may be delegated is the native driver's decision: the service
 * asks it when it starts (`kandelo-cc delegate --check-programs`).
 */
export function validateSdkToolDelegationOptions(options: SdkToolDelegationOptions): void {
  if (!Array.isArray(options.programs) || options.programs.length === 0) {
    throw new Error("sdkToolDelegation.programs must list at least one guest program");
  }
  for (const program of options.programs) {
    if (typeof program !== "string" || !program.startsWith("/") || program.includes("\0")) {
      throw new Error(`sdkToolDelegation.programs: ${JSON.stringify(program)} is not an absolute guest path`);
    }
  }
  if (typeof options.driver !== "string" || !options.driver.startsWith("/")) {
    throw new Error("sdkToolDelegation.driver must be an absolute host path to the native SDK driver");
  }
}

/** Ask the native driver whether every listed program may be delegated. */
function checkPrograms(options: SdkToolDelegationOptions, env: Record<string, string>): Promise<void> {
  return new Promise((resolve, reject) => {
    execFile(
      options.driver, ["delegate", "--check-programs", ...options.programs],
      { env: { ...env, WASM_POSIX_INVOKED_AS: "kandelo-cc" } },
      (error, _stdout, stderr) => {
        if (error === null) resolve();
        else reject(new Error(`sdkToolDelegation.programs: ${String(stderr).trim() || error.message}`));
      },
    );
  });
}

/** Configuration fields the service gives every supervisor. */
type SupervisorConfig = [string, string][];

export class SdkToolDelegationService {
  private service?: HostTcpService;
  private prepared?: Promise<SupervisorConfig>;
  private configFile?: Promise<string>;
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
      await checkPrograms(options, service.operatorEnv);
    } catch (error) {
      service.removeWork();
      throw error;
    }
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

  /**
   * Stop answering, kill native tools still running, remove the SDK copy
   * and the glue cache.
   */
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

  /** @internal The configuration every supervisor needs, gathered on first use. */
  prepare(): Promise<SupervisorConfig> {
    this.prepared ??= this.prepareSdk();
    return this.prepared;
  }

  /**
   * @internal A private file holding the encoded configuration, which each
   * supervisor reads as its descriptor 3. A regular file always ends where
   * its bytes do. A stdio socket the host ends with `end()` sometimes never
   * reaches end-of-file on macOS when other children start at the same
   * time: Node reports the stream finished, but its end stays open. In one
   * test starting eight children at a time, about 1 start in 1,000 left its
   * child reading forever; here that was a supervisor, and the guest's
   * compile waiting on it.
   */
  config(): Promise<string> {
    this.configFile ??= this.prepare().then(
      (config) => config,
      // The supervisor refuses with this reason, naming the command.
      (error): SupervisorConfig => [["unavailable", error instanceof Error ? error.message : String(error)]],
    ).then((config) => {
      const path = join(this.work, "config");
      writeFileSync(path, encodeFields(config), { mode: 0o600, flag: "wx" });
      return path;
    });
    return this.configFile;
  }

  /** @internal */
  get driver(): string { return this.options.driver; }

  /** @internal The SDK glue cache this service's links share. */
  get glueCache(): string { return join(this.work, "glue-cache"); }

  /** @internal */
  get operatorEnv(): Record<string, string> {
    const env: Record<string, string> = {};
    for (const [key, value] of Object.entries(this.options.env ?? process.env)) {
      if (value !== undefined) env[key] = value;
    }
    return env;
  }

  private async prepareSdk(): Promise<SupervisorConfig> {
    // The guest program each listed path is, since a guest driver names the
    // program it runs as by its resolved path (/proc/self/exe).
    const fields: SupervisorConfig = [];
    for (const program of this.options.programs) {
      const real = await resolveGuestPath(this.host, program);
      if (real === null) continue; // Not in this machine's image: nothing to match.
      fields.push(["program", `${posix.basename(program)} ${real}`]);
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
    const nativeResource = realpathSync(await this.nativeResourceDir(sysroot, glue));
    if (basename(nativeResource) !== versions[0]!.name) {
      throw new Error(
        `the native clang (${nativeResource}) is not the guest SDK's clang ${versions[0]!.name}`,
      );
    }

    const tmp = join(this.work, "tmp");
    mkdirSync(tmp, { recursive: true });
    // Links reuse the SDK glue objects an earlier link compiled
    // (crates/kandelo-cc/src/glue_cache.rs). The cache is this service's:
    // it holds only what this machine's links compiled, lasts as long as the
    // service, and is removed with its work directory.
    mkdirSync(this.glueCache, { recursive: true });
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
    fields.push(["glue-cache", real(this.glueCache)]);
    for (const [key, value] of Object.entries(this.operatorEnv)) {
      if (!key.includes("=") && !key.includes("\0") && !value.includes("\0")) {
        fields.push(["tool-env", `${key}=${value}`]);
      }
    }
    return fields;
  }

  /**
   * Ask the driver for clang's resource directory, with the SDK it will
   * compile against: the driver checks for a sysroot before it runs clang,
   * and an installed driver has none of its own.
   */
  private nativeResourceDir(sysroot: string, glue: string): Promise<string> {
    return new Promise((resolve, reject) => {
      const child = spawn(this.options.driver, ["-print-resource-dir"], {
        env: {
          ...this.operatorEnv,
          WASM_POSIX_INVOKED_AS: "wasm32posix-cc",
          WASM_POSIX_SYSROOT: sysroot,
          WASM_POSIX_GLUE_DIR: glue,
        },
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
/**
 * The target a symbolic link in the copy of the guest tree `root` gets: the
 * same file inside the copy, spelled relative to the link. A guest link that
 * leads out of the tree would name a different file on the host (the guest
 * resolves it in the guest filesystem), so the copy fails instead.
 */
export function copiedLinkTarget(root: string, link: string, target: string): string {
  const resolved = posix.resolve(posix.dirname(link), target);
  if (resolved !== root && !resolved.startsWith(`${root}/`)) {
    throw new Error(`the guest SDK link ${link} points outside ${root} (to ${target})`);
  }
  return posix.relative(posix.dirname(link), resolved) || ".";
}

async function copyGuestTree(
  host: SdkToolDelegationHost,
  guest: string,
  destination: string,
  root: string = guest,
): Promise<boolean> {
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
      case S_IFLNK: symlinkSync(copiedLinkTarget(root, from, entry.target ?? ""), to); break;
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
  for (const [from, to] of directories) await copyGuestTree(host, from, to, root);
  return true;
}

/** Encode configuration fields as the supervisor reads them (delegate/mod.rs). */
function encodeFields(fields: readonly (readonly [string, string])[]): Uint8Array {
  return Buffer.concat(fields.map(([key, value]) => Buffer.from(`${key}=${value}\0`, "utf8")));
}

/** One guest connection, served by one native supervisor. */
class Run {
  readonly finished: Promise<void>;
  private resolveFinished!: () => void;
  private supervisor?: ChildProcess;
  /** The native tool's process group, while it runs. */
  private toolGroup?: number;

  constructor(private readonly connection: HostTcpConnection, private readonly owner: SdkToolDelegationService) {
    this.finished = new Promise((resolve) => { this.resolveFinished = resolve; });
  }

  kill(): void {
    if (this.toolGroup !== undefined) {
      try { process.kill(-this.toolGroup, "SIGKILL"); } catch { /* already gone */ }
    }
    if (this.supervisor?.exitCode === null) this.supervisor.kill("SIGKILL");
    this.connection.abort();
  }

  async serve(): Promise<void> {
    const pid = this.connection.peer.pid;
    const unanswered = (reason: string) =>
      this.owner.decide({ pid, name: "", args: [], delegated: false, reason });
    try {
      const config = openSync(await this.owner.config(), "r");
      let child: ChildProcess;
      try {
        child = spawn(this.owner.driver, ["delegate"], {
          env: { ...this.owner.operatorEnv, WASM_POSIX_INVOKED_AS: "kandelo-cc" },
          stdio: ["pipe", "pipe", "ignore", config, "pipe"],
        });
      } finally {
        // The child has its own descriptor for the file once spawn returns.
        closeSync(config);
      }
      this.supervisor = child;
      const startError = await new Promise<Error | null>((resolve) => {
        child.once("spawn", () => resolve(null));
        child.once("error", (error) => resolve(error));
      });
      if (startError !== null) {
        // Closing the connection before an answer runs the tool in the guest.
        this.connection.abort();
        unanswered(`cannot start the native SDK driver: ${startError.message}`);
        return;
      }
      const exited = new Promise<number | null>((resolve) => child.once("close", (code) => resolve(code)));

      const [toGuest, fromGuest] = this.relay(child);
      let decided = false;
      let failure: string | undefined;
      const lines = lineReader(child.stdio[4] as Readable);
      for (let line = await lines.next(); line !== null; line = await lines.next()) {
        let report: { group?: number; error?: string } & Partial<Omit<SdkToolDecision, "pid">>;
        try { report = JSON.parse(line); } catch { continue; }
        if (typeof report.group === "number") {
          this.toolGroup = report.group;
        } else if (typeof report.error === "string") {
          failure = report.error;
        } else if (typeof report.delegated === "boolean") {
          decided = true;
          this.owner.decide({
            pid,
            name: report.name ?? "",
            args: report.args ?? [],
            delegated: report.delegated,
            ...(report.reason === undefined ? {} : { reason: report.reason }),
            ...(report.exit === undefined ? {} : { exit: report.exit }),
          });
        }
      }
      const code = await exited;
      this.toolGroup = undefined;
      await toGuest;
      fromGuest.cancel();
      if (!decided && (failure !== undefined || code !== 0)) {
        unanswered(`the native SDK driver failed: ${failure ?? `exit ${code}`}`);
      }
    } catch (error) {
      this.kill();
      unanswered(`delegation failed: ${error instanceof Error ? error.message : String(error)}`);
    } finally {
      this.resolveFinished();
    }
  }

  /**
   * Pass the connection's bytes to the supervisor and back. The supervisor's
   * output is read to its end even once the guest is gone, so it never
   * blocks writing to it.
   */
  private relay(child: ChildProcess): [Promise<void>, { cancel(): void }] {
    const writer = this.connection.writable.getWriter();
    const toGuest = (async () => {
      let open = true;
      for await (const chunk of child.stdout!) {
        if (!open) continue;
        try { await writer.write(chunk as Buffer); } catch { open = false; }
      }
      await writer.close().catch(() => {});
    })();
    const reader = this.connection.readable.getReader();
    const stdin = child.stdin!;
    stdin.on("error", () => {});
    void (async () => {
      try {
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          if (!stdin.write(value)) await new Promise<void>((resolve) => stdin.once("drain", () => resolve()));
        }
      } catch { /* the connection was reset: the supervisor sees its end */ }
      stdin.end();
    })();
    return [toGuest, { cancel: () => { void reader.cancel().catch(() => {}); } }];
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
