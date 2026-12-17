import { KERNEL_TMPFS_OWNED_PREFIXES } from "./vfs/default-mounts";

/** Where the build's workspace appears inside the guest. */
export const GUEST_BUILD_WORKSPACE = "/build";

export interface GuestBuildInput {
  /** Absolute, normalized guest path the host directory appears at. */
  guestPath: string;
  /** Absolute host directory, mounted read-only. */
  hostPath: string;
}

export interface GuestBuildRequest {
  /** Absolute host directory mounted read-write at /build. */
  workspace: string;
  /** Read-only inputs, typically dependency install prefixes. */
  inputs?: readonly GuestBuildInput[];
  /** Command to run; argv[0] is an absolute path inside the guest. */
  argv: readonly string[];
  /** Guest working directory. Defaults to /build. */
  cwd?: string;
  /** Additional environment; may not replace the base keys. */
  env?: Readonly<Record<string, string>>;
  /** Exported as SOURCE_DATE_EPOCH for reproducible tool output. */
  sourceDateEpoch: number;
  /** Wall-clock limit for the whole command. */
  timeoutMs: number;
  /**
   * Run the guest's SDK compiler, linker and archiver as this native SDK
   * driver (kandelo-cc built for the build machine) whenever every path they
   * use is on the workspace or an input. Off when absent. See
   * docs/sdk-guide.md, "Running SDK tools natively".
   */
  delegateSdkTools?: { driver: string };
}

export interface GuestBuildMount {
  mountPoint: string;
  hostPath: string;
  readonly: boolean;
  /**
   * Nothing on the host writes the mount while the command runs, so the
   * host filesystem can report exact append outcomes (O_APPEND writes).
   */
  exclusiveNativeWriters?: boolean;
}

export interface GuestBuildPlan {
  mounts: GuestBuildMount[];
  argv: string[];
  cwd: string;
  env: string[];
  timeoutMs: number;
  /** The native SDK driver, when SDK tool delegation is on. */
  sdkDriver?: string;
}

// WHY HOME and TMPDIR live on the workspace: /tmp and /root belong to the
// in-kernel tmpfs, which is stored in the kernel's linear memory. A large
// build's scratch objects there compete with every file the machine holds;
// on the workspace mount they are ordinary host files.
//
// WHY KANDELO_CC_DEFER_FORK_INSTRUMENTATION: the guest SDK instruments a
// fork-capable program when it links it, so the program runs as linked.
// A package build instead hands its programs to install_local_binary, which
// instruments them with the recipe's fork settings and refuses a fork
// profile for a program that is already instrumented. Deferring keeps
// those programs as the cross SDK leaves them (docs/sdk-guide.md).
function baseEnvironment(sourceDateEpoch: number): Array<[string, string]> {
  return [
    ["PATH", "/usr/bin:/bin"],
    ["HOME", `${GUEST_BUILD_WORKSPACE}/.home`],
    ["TMPDIR", `${GUEST_BUILD_WORKSPACE}/.tmp`],
    ["LC_ALL", "C"],
    ["TZ", "UTC0"],
    ["SOURCE_DATE_EPOCH", String(sourceDateEpoch)],
    ["KANDELO_CC_DEFER_FORK_INSTRUMENTATION", "1"],
  ];
}

function requireAbsolute(label: string, path: string): void {
  if (!path.startsWith("/")) {
    throw new Error(`${label} must be an absolute path: ${path}`);
  }
}

function requireNormalizedGuestPath(label: string, path: string): void {
  requireAbsolute(label, path);
  const parts = path.split("/").slice(1);
  if (
    path === "/" ||
    path.endsWith("/") ||
    parts.some((part) => part === "" || part === "." || part === "..")
  ) {
    throw new Error(`${label} must be a normalized guest path: ${path}`);
  }
}

function isUnder(path: string, prefix: string): boolean {
  return path === prefix || path.startsWith(`${prefix}/`);
}

/** Check a request and resolve it into exactly what the host will be told. */
export function validateGuestBuildRequest(request: GuestBuildRequest): GuestBuildPlan {
  requireAbsolute("workspace", request.workspace);
  if (request.argv.length === 0 || !request.argv[0].startsWith("/")) {
    throw new Error("argv must name an absolute guest program");
  }
  if (!Number.isSafeInteger(request.sourceDateEpoch) || request.sourceDateEpoch < 0) {
    throw new Error(`sourceDateEpoch must be a non-negative integer: ${request.sourceDateEpoch}`);
  }
  if (!Number.isSafeInteger(request.timeoutMs) || request.timeoutMs <= 0) {
    throw new Error(`timeoutMs must be a positive integer: ${request.timeoutMs}`);
  }

  // WHY exclusive: the workspace is the caller's private copy (under the
  // recipe's work directory), and the caller waits for the run to finish, so
  // no host process writes it meanwhile. Without that guarantee the host
  // filesystem refuses O_APPEND writes (EOPNOTSUPP), because it could not
  // report where an append ended; `>>` in a shell, m4's --debugfile and every
  // build log would fail on /build.
  const mounts: GuestBuildMount[] = [
    {
      mountPoint: GUEST_BUILD_WORKSPACE,
      hostPath: request.workspace,
      readonly: false,
      exclusiveNativeWriters: true,
    },
  ];
  for (const input of request.inputs ?? []) {
    requireNormalizedGuestPath("input guestPath", input.guestPath);
    requireAbsolute("input hostPath", input.hostPath);
    // A mount under a tmpfs prefix would be shadowed by the kernel's tmpfs:
    // the guest would see an empty directory instead of the input. One at
    // exactly /tmp would instead replace the machine's /tmp with a
    // read-only input.
    // Kandelo build images link /var/run -> /run and /var/lock -> /run/lock.
    // Foreign mounts are registered by canonical prefix, so a mount through
    // either alias would be unreachable after guest symlink resolution too.
    const alias = [["/var/run", "/run"], ["/var/lock", "/run/lock"]].find(
      ([path]) => isUnder(input.guestPath, path),
    );
    const canonicalPath = alias === undefined
      ? input.guestPath
      : alias[1] + input.guestPath.slice(alias[0].length);
    const shadow = KERNEL_TMPFS_OWNED_PREFIXES.find((prefix) =>
      isUnder(canonicalPath, prefix)
    );
    if (shadow !== undefined) {
      throw new Error(`${input.guestPath} is under the in-kernel tmpfs at ${shadow}`);
    }
    if (mounts.some((mount) => mount.mountPoint === input.guestPath)) {
      throw new Error(`${input.guestPath} is already mounted`);
    }
    if (isUnder(input.guestPath, GUEST_BUILD_WORKSPACE)) {
      throw new Error(`${input.guestPath} is inside the ${GUEST_BUILD_WORKSPACE} workspace`);
    }
    mounts.push({ mountPoint: input.guestPath, hostPath: input.hostPath, readonly: true });
  }

  const cwd = request.cwd ?? GUEST_BUILD_WORKSPACE;
  requireNormalizedGuestPath("cwd", cwd);

  const env = baseEnvironment(request.sourceDateEpoch);
  const reserved = new Set(env.map(([key]) => key));
  for (const [key, value] of Object.entries(request.env ?? {})) {
    if (reserved.has(key)) {
      throw new Error(`${key} is set by the runner and cannot be replaced`);
    }
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(key) || value.includes("\0")) {
      throw new Error(`invalid environment entry: ${key}`);
    }
    env.push([key, value]);
  }

  const plan: GuestBuildPlan = {
    mounts,
    argv: [...request.argv],
    cwd,
    env: env.map(([key, value]) => `${key}=${value}`),
    timeoutMs: request.timeoutMs,
  };
  if (request.delegateSdkTools !== undefined) {
    requireAbsolute("SDK driver", request.delegateSdkTools.driver);
    plan.sdkDriver = request.delegateSdkTools.driver;
  }
  return plan;
}

export interface GuestBuildCli {
  kernel: string;
  image: string;
  log?: string;
  request: GuestBuildRequest;
}

function integerFlag(flag: string, value: string): number {
  if (!/^[0-9]+$/.test(value)) {
    throw new Error(`${flag} expects a non-negative integer, got ${JSON.stringify(value)}`);
  }
  return Number(value);
}

/** Parse the command line; throws with the offending flag named. */
export function parseGuestBuildArgs(args: readonly string[]): GuestBuildCli {
  const single = new Map<string, string>();
  const inputs: GuestBuildInput[] = [];
  const env: Record<string, string> = {};
  let argv: string[] | undefined;

  for (let i = 0; i < args.length; i++) {
    const flag = args[i];
    if (flag === "--") {
      argv = args.slice(i + 1);
      break;
    }
    if (!flag.startsWith("--")) {
      throw new Error(`expected a flag or -- before the command, got ${JSON.stringify(flag)}`);
    }
    const value = args[i + 1];
    if (value === undefined) throw new Error(`${flag} needs a value`);
    i++;
    switch (flag) {
      case "--kernel":
      case "--image":
      case "--workspace":
      case "--timeout-ms":
      case "--source-date-epoch":
      case "--log":
      case "--delegate-sdk-tools":
        if (single.has(flag)) throw new Error(`${flag} given twice`);
        single.set(flag, value);
        break;
      case "--input": {
        const eq = value.indexOf("=");
        if (eq <= 0 || eq === value.length - 1) {
          throw new Error(`--input expects <guest>=<host>, got ${JSON.stringify(value)}`);
        }
        inputs.push({ guestPath: value.slice(0, eq), hostPath: value.slice(eq + 1) });
        break;
      }
      case "--env": {
        const eq = value.indexOf("=");
        if (eq <= 0) throw new Error(`--env expects K=V, got ${JSON.stringify(value)}`);
        const key = value.slice(0, eq);
        if (key in env) throw new Error(`--env ${key} given twice`);
        env[key] = value.slice(eq + 1);
        break;
      }
      default:
        throw new Error(`unknown flag ${flag}`);
    }
  }

  const required = (flag: string): string => {
    const value = single.get(flag);
    if (value === undefined) throw new Error(`${flag} is required`);
    return value;
  };
  const kernel = required("--kernel");
  const image = required("--image");
  const workspace = required("--workspace");
  const timeoutMs = integerFlag("--timeout-ms", required("--timeout-ms"));
  const sourceDateEpoch = integerFlag("--source-date-epoch", required("--source-date-epoch"));
  if (argv === undefined || argv.length === 0) {
    throw new Error("the guest command must follow --");
  }

  const cli: GuestBuildCli = {
    kernel,
    image,
    request: { workspace, inputs, env, timeoutMs, sourceDateEpoch, argv },
  };
  const log = single.get("--log");
  if (log !== undefined) cli.log = log;
  const driver = single.get("--delegate-sdk-tools");
  if (driver !== undefined) cli.request.delegateSdkTools = { driver };
  return cli;
}
