import type { OwnedJobRead } from "../../src/owned-jobs";
import { readRustCompilerJob } from "./rust-guest-job";

interface GuestHost {
  spawnFromVfs(path: string, argv: string[], options: {
    uid: number; gid: number; cwd: string; env: string[];
    ownedJob: { id: string; timeoutMs: number };
  }): Promise<{ exit: Promise<unknown> }>;
  readOwnedJob(id: string, offset?: number, limit?: number): Promise<OwnedJobRead>;
  releaseOwnedJob(id: string): Promise<void>;
  readFileFromVfs(path: string): Promise<Uint8Array | null>;
}

const PROJECT = "/home/maker/project/ecosystem";

/**
 * Build the rust-crate-port-fixtures project with the guest's Cargo: its
 * Cargo.lock selects registry libc 0.2.191 and psm 0.1.21, which the SDK's
 * Cargo entry point replaces with its Kandelo ports from a private lockfile
 * (crates/kandelo-rustc/src/sdk_crates.rs). The project's Cargo.lock must not change.
 */
export async function exerciseRustCratePorts(host: GuestHost, env: string[]) {
  const lockfile = async () => {
    const bytes = await host.readFileFromVfs(`${PROJECT}/Cargo.lock`);
    if (bytes === null) throw new Error("the crate-port project has no Cargo.lock");
    return new TextDecoder().decode(bytes);
  };
  const before = await lockfile();
  const id = "rust-crate-ports";
  console.info("[Rust crate ports]", id);
  const { exit } = await host.spawnFromVfs("/usr/bin/cargo",
    ["cargo", "run", "--offline", "--locked", "-j1"], {
      uid: 1000, gid: 1000, cwd: PROJECT, env, ownedJob: { id, timeoutMs: 600_000 },
    });
  void exit.catch(() => {});
  const result = await readRustCompilerJob(host, id, 630_000);
  console.info("[Rust crate ports]", id, result);
  const after = await lockfile();
  if (after !== before) throw new Error("the SDK's Cargo changed the project's Cargo.lock");
  if (result.exitCode !== 0 || result.status !== "completed" ||
      !result.stdout.includes("CRATE PORTS OK")) {
    throw new Error(`${id}: ${JSON.stringify(result)}`);
  }
  return { result };
}

/** The files a crate-port fixture ZIP must hold. */
export const RUST_CRATE_PORT_FIXTURE_FILES = [
  "Cargo.lock", "src/main.rs", ".cargo/config.toml",
  "vendor/libc-0.2.191/Cargo.toml", "vendor/psm-0.1.21/Cargo.toml",
];
