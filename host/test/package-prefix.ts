import { execFileSync, type ExecFileSyncOptionsWithStringEncoding } from "node:child_process";
import { dirname, join, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { localBinariesDir } from "../src/shared/binary-resolver";

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), "../..");

function xtask(args: string[], env = process.env): string {
  const options: ExecFileSyncOptionsWithStringEncoding = {
    cwd: REPO_ROOT,
    env,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    // A cold resolve's build log exceeds spawnSync's 1 MiB default buffer.
    maxBuffer: 256 * 1024 * 1024,
  };
  const configured = env.WASM_POSIX_XTASK_BIN;
  if (configured) return execFileSync(configured, args, options).trim();

  const hostTarget = execFileSync("rustc", ["-vV"], { encoding: "utf8" })
    .match(/^host: (\S+)$/m)?.[1];
  if (!hostTarget) throw new Error("could not determine the Rust host target");
  return execFileSync(
    "cargo",
    ["run", "-p", "xtask", "--target", hostTarget, "--quiet", "--", ...args],
    options,
  ).trim();
}

export function resolvePackagePrefix(name: string): string {
  xtask(["build-deps", "resolve", name, "--arch", "wasm32"]);
  return xtask(["build-deps", "--arch", "wasm32", "path", name]);
}

/** Find a built dependency using the cache policy of an already resolved artifact. */
export function packagePrefixForBinary(name: string, binaryPath: string): string {
  // The default binary resolver can choose the local source-only generation
  // even when the caller has not explicitly opted into its strict policy.
  const sourceOnly = binaryPath.startsWith(join(localBinariesDir(), "source-only-v1") + sep);
  const env = sourceOnly
    ? { ...process.env, WASM_POSIX_RESOLUTION_POLICY: "source-only-v1" }
    : process.env;
  return xtask(["build-deps", "--arch", "wasm32", "path", name], env);
}
