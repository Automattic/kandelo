/**
 * Entry point of the CI image's guest daemon (`guest-exec-daemon.ts`).
 *
 * The first guest shim of a container starts it, with only
 * `KANDELO_GUEST_SOCKET` in its environment; everything else comes from the
 * configuration file the image carries (`KANDELO_GUEST_CONFIG`, default
 * `/etc/opt/kandelo/guest-daemon.json`). It boots one machine, then serves
 * shims on the socket until it is stopped.
 *
 * `--seed` boots the machine and stops it again. Booting creates each
 * missing `seedFromImage` mount from the image, so a Dockerfile `RUN` of
 * `kandelo-guest-daemon --seed` puts the guest's `/usr/local` in the image
 * layer.
 *
 * WHY TypeScript, not Rust: see guest-exec-daemon.ts.
 */
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { isAbsolute } from "node:path";
import { setFlagsFromString } from "node:v8";

import { GuestExecDaemon } from "./guest-exec-daemon";
import { NodeKernelHost } from "./node-kernel-host";
import { SDK_DRIVER_PROGRAMS } from "./sdk-tool-delegation";

/** `/etc/opt/kandelo/guest-daemon.json`, written when the image is built. */
export interface GuestDaemonConfig {
  /** The guest root image (`.kandelo-disk`). */
  image: string;
  /** The kernel (`kernel.wasm`). */
  kernel: string;
  /** The guest user programs run as. */
  uid: number;
  gid: number;
  /** `NodeKernelHostOptions.maxTotalProcessMemoryBytes`. */
  maxTotalProcessMemoryBytes?: number;
  /**
   * The daemon's own environment, which the shim that starts it leaves
   * empty: HOME, and TMPDIR for the delegation service's private files,
   * which must not be on a directory the guest shares.
   */
  env?: Record<string, string>;
  /**
   * Container directories mounted into the guest at the same path, owned
   * there by `uid`/`gid`. A directory that does not exist is skipped (a
   * Docker build has none of the runner's), unless `seedFromImage` creates
   * it from the image.
   *
   * `exclusiveNativeWriters` lets guest programs append (`>>`, logs,
   * git's reflogs, `$GITHUB_ENV`): the host can report where an append
   * ended only when no native writer races the guest's. In a job container
   * the native writers are the runner between steps and delegated tools
   * writing their own outputs.
   *
   * `nativePermissions` writes the guest's permission bits to the native
   * files too, for a directory that outlives the daemon: a Docker build
   * keeps /usr/local as the next image layer.
   */
  mounts: Array<{ path: string; readonly?: boolean; seedFromImage?: boolean; exclusiveNativeWriters?: boolean; nativePermissions?: boolean }>;
  /** Run the guest's SDK compiler and linker natively (docs/sdk-guide.md). */
  sdkToolDelegation?: {
    /** The native `kandelo-cc`. */
    driver: string;
    /** The native SDK's environment: its LLVM, Binaryen and compiler plugin. */
    env: Record<string, string>;
  };
}

function readConfig(path: string): GuestDaemonConfig {
  const config = JSON.parse(readFileSync(path, "utf8")) as GuestDaemonConfig;
  for (const key of ["image", "kernel"] as const) {
    if (typeof config[key] !== "string" || !isAbsolute(config[key])) {
      throw new Error(`${path}: ${key} must be an absolute path`);
    }
  }
  if (!Number.isInteger(config.uid) || !Number.isInteger(config.gid)) {
    throw new Error(`${path}: uid and gid must be integers`);
  }
  if ("maxWorkers" in config) {
    throw new Error(`${path}: maxWorkers was removed; set maxTotalProcessMemoryBytes, the total live process memory in bytes`);
  }
  if (config.maxTotalProcessMemoryBytes !== undefined
    && (!Number.isSafeInteger(config.maxTotalProcessMemoryBytes) || config.maxTotalProcessMemoryBytes <= 0)) {
    throw new Error(`${path}: maxTotalProcessMemoryBytes must be a positive integer`);
  }
  for (const mount of config.mounts ?? []) {
    if (!isAbsolute(mount.path)) throw new Error(`${path}: mount ${mount.path} must be absolute`);
  }
  return config;
}

function log(line: string): void {
  process.stdout.write(`${new Date().toISOString()} ${line}\n`);
}

async function main(): Promise<void> {
  // WHY: every guest process and thread runs in its own Worker, a fresh V8
  // isolate, and V8 compiles a function only when it is first called. A
  // fork child or exec replacement then compiled the host code it needed
  // after it was given its process, about half of each Worker's startup;
  // a configure script or `make install` starts thousands. Compiling
  // eagerly moves that work into Workers kept spare before they are
  // needed. V8 flags are per process, so this is the daemon's choice, not
  // the host library's, and it must come before the host creates a Worker.
  // The shebang that starts the daemon can pass only one argument to node.
  setFlagsFromString("--no-lazy");
  const seedOnly = process.argv.includes("--seed");
  const configPath = process.env.KANDELO_GUEST_CONFIG || "/etc/opt/kandelo/guest-daemon.json";
  const socketPath = process.env.KANDELO_GUEST_SOCKET || "/run/kandelo/guest.sock";
  const config = readConfig(configPath);
  Object.assign(process.env, config.env ?? {});
  if (process.env.TMPDIR) mkdirSync(process.env.TMPDIR, { recursive: true, mode: 0o700 });
  const began = Date.now();

  const mounts = (config.mounts ?? []).filter((mount) => mount.seedFromImage || existsSync(mount.path));
  log(`pid ${process.pid} booting ${config.image} with ${mounts.map((m) => m.path + (m.readonly ? " (ro)" : "")).join(", ") || "no mounts"}`);

  const daemon = new GuestExecDaemon({ uid: config.uid, gid: config.gid, log });
  const delegation = config.sdkToolDelegation;
  const host = new NodeKernelHost({
    rootfsImage: new Uint8Array(readFileSync(config.image)),
    enableTcpNetwork: true,
    maxTotalProcessMemoryBytes: config.maxTotalProcessMemoryBytes,
    extraMounts: mounts.map((mount) => ({
      mountPoint: mount.path,
      hostPath: mount.path,
      readonly: mount.readonly,
      uid: config.uid,
      gid: config.gid,
      seedFromImage: mount.seedFromImage,
      exclusiveNativeWriters: mount.exclusiveNativeWriters,
      nativePermissions: mount.nativePermissions,
    })),
    sdkToolDelegation: delegation === undefined ? undefined : {
      programs: SDK_DRIVER_PROGRAMS,
      driver: delegation.driver,
      env: delegation.env,
      onDecision: (decision) => {
        const exit = decision.exit === undefined ? "" : ` ended ${JSON.stringify(decision.exit)}`;
        log(decision.delegated
          ? `delegated ${decision.pid} ${decision.name} ${JSON.stringify(decision.args)}${exit}`
          : `in guest ${decision.pid} ${decision.name}: ${decision.reason ?? "refused"}`);
      },
    },
    ...daemon.hostCallbacks,
  });
  const kernel = readFileSync(config.kernel);
  await host.init(kernel.buffer.slice(kernel.byteOffset, kernel.byteOffset + kernel.byteLength));
  log(`booted in ${Date.now() - began} ms`);

  if (seedOnly) {
    await host.destroy();
    return;
  }

  daemon.attach(host);
  await daemon.listen(socketPath);
  log(`serving ${socketPath}`);

  let stopping = false;
  const stop = async (signal: string) => {
    if (stopping) return;
    stopping = true;
    log(`stopping on ${signal}`);
    await daemon.close();
    await host.destroy();
    process.exit(0);
  };
  process.on("SIGTERM", () => void stop("SIGTERM"));
  process.on("SIGINT", () => void stop("SIGINT"));
  // The daemon belongs to no terminal; a hangup is not a reason to stop.
  process.on("SIGHUP", () => {});
}

main().catch((error: unknown) => {
  log(`guest daemon failed: ${error instanceof Error ? error.stack ?? error.message : String(error)}`);
  process.exit(1);
});
