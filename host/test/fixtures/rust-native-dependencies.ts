import type { OwnedJobRead } from "../../src/kernel/owned-jobs";
import { readRustCompilerJob } from "./rust-guest-job";

interface GuestHost {
  spawn(path: string, argv: string[], options: {
    uid: number; gid: number; cwd: string; env: string[];
    ownedJob: { id: string; timeoutMs: number };
  }): Promise<{ exit: Promise<unknown> }>;
  readOwnedJob(id: string, offset?: number, limit?: number): Promise<OwnedJobRead>;
  releaseOwnedJob(id: string): Promise<void>;
}

/** Compile the real pinned cc crate and its native output on each host. */
export async function exerciseRustNativeDependencies(host: GuestHost, env: string[], expectCompilerStackLimit = false) {
  async function run(id: string, extraEnv: string[], expectedExit: number) {
    console.info("[Rust native dependency]", id);
    const { exit } = await host.spawn("/usr/bin/cargo",
      ["cargo", "run", "--offline", "--locked", "-j1"], {
        uid: 1000, gid: 1000, cwd: "/home/maker/project/ecosystem",
        env: [...env, ...extraEnv], ownedJob: { id, timeoutMs: 600_000 },
      });
    void exit.catch(() => {});
    const result = await readRustCompilerJob(host, id, 630_000);
    console.info("[Rust native dependency]", id, result);
    if (result.exitCode !== expectedExit || result.status !== "completed") {
      throw new Error(`${id}: ${JSON.stringify(result)}`);
    }
    return result;
  }
  // The SDK's Cargo entry point defaults cc's CC, CXX, AR and CXXSTDLIB for
  // Kandelo's target to its own tools (crates/kandelo-rustc/src/sdk_cargo.rs).
  const defaults = await run("native-sdk-defaults", [], expectCompilerStackLimit ? 101 : 0);
  if (expectCompilerStackLimit) {
    if (!defaults.stderr.includes("could not compile `cc` (lib)") ||
        !defaults.stderr.includes("rustc --crate-name cc ") ||
        !defaults.stderr.includes("(exit status: 139)")) {
      throw new Error(`compiler stack boundary changed: ${defaults.stderr}`);
    }
    // The browser caller additionally requires the actual worker stack-limit
    // diagnostic. This result records a failed capability, not native output.
    return { defaults, configured: null };
  }
  if (defaults.stdout !== "cc-rs native execution=42/7\n") {
    throw new Error(`native dependency output did not execute with SDK defaults: ${defaults.stdout}`);
  }
  // A project's own settings still take effect.
  const configured = await run("native-configured-sdk", [
    "CC=wasm32-kandelo-cc", "CXX=wasm32-kandelo-c++", "AR=wasm32-kandelo-ar", "CXXSTDLIB=c++",
  ], 0);
  if (configured.stdout !== "cc-rs native execution=42/7\n") {
    throw new Error(`native dependency output did not execute: ${configured.stdout}`);
  }
  return { defaults, configured };
}
