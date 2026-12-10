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
const PORTS = "/usr/share/kandelo/rust-sdk/crates";
const PRIVATE = `${PROJECT}/target/kandelo-sdk-crates`;

/** What the guest's Cargo says on stderr when it uses the ports. */
export const RUST_CRATE_PORT_NOTICES = [
  `Kandelo: using the SDK's port of libc 0.2.185 for Cargo.lock's 0.2.191 (${PORTS}/libc)`,
  `Kandelo: using the SDK's port of psm 0.1.21 (crates.io source patched by ${PORTS}/patches/psm-0.1.21.patch)`,
  `Kandelo: ports listed in ${PRIVATE}/ports.txt`,
  "Kandelo: KANDELO_RUST_SDK_CRATES=0 uses the crates.io copies instead",
];

/**
 * Build the rust-crate-port-fixtures project with the guest's Cargo: its
 * Cargo.lock selects registry libc 0.2.191 and psm 0.1.21, which the SDK's
 * Cargo entry point replaces with its Kandelo ports from a private lockfile
 * (crates/kandelo-rustc/src/sdk_crates.rs). The project's Cargo.lock must not
 * change; the build names the ports on stderr and in ports.txt, and
 * `cargo tree` shows them.
 */
export async function exerciseRustCratePorts(host: GuestHost, env: string[]) {
  const lockfile = async () => {
    const bytes = await host.readFileFromVfs(`${PROJECT}/Cargo.lock`);
    if (bytes === null) throw new Error("the crate-port project has no Cargo.lock");
    return new TextDecoder().decode(bytes);
  };
  const cargo = async (id: string, args: string[]) => {
    console.info("[Rust crate ports]", id);
    const { exit } = await host.spawnFromVfs("/usr/bin/cargo", ["cargo", ...args], {
      uid: 1000, gid: 1000, cwd: PROJECT, env, ownedJob: { id, timeoutMs: 600_000 },
    });
    void exit.catch(() => {});
    const result = await readRustCompilerJob(host, id, 630_000);
    console.info("[Rust crate ports]", id, result);
    if (result.exitCode !== 0 || result.status !== "completed") {
      throw new Error(`${id}: ${JSON.stringify(result)}`);
    }
    return result;
  };
  const before = await lockfile();
  const result = await cargo("rust-crate-ports", ["run", "--offline", "--locked", "-j1"]);
  if (!result.stdout.includes("CRATE PORTS OK")) {
    throw new Error(`rust-crate-ports: ${JSON.stringify(result)}`);
  }
  const record = await host.readFileFromVfs(`${PRIVATE}/ports.txt`);
  if (record === null) throw new Error(`the build left no ${PRIVATE}/ports.txt`);
  const tree = await cargo("rust-crate-ports-tree", ["tree", "--offline", "--locked"]);
  const after = await lockfile();
  if (after !== before) throw new Error("the SDK's Cargo changed the project's Cargo.lock");
  return { result, record: new TextDecoder().decode(record), tree };
}

/** The rows ports.txt must hold, without the psm patch's digest. */
export const RUST_CRATE_PORT_RECORD = [
  `libc\t0.2.191\t0.2.185\t${PORTS}/libc\t-\n`,
  `psm\t0.1.21\t0.1.21\t${PORTS}/patches/psm-0.1.21.patch\t`,
];

/** What `cargo tree` shows for the ported crates. */
export const RUST_CRATE_PORT_TREE = [
  `libc v0.2.185 (${PORTS}/libc)`,
  `psm v0.1.21 (${PRIVATE}/psm-0.1.21)`,
];

/** The files a crate-port fixture ZIP must hold. */
export const RUST_CRATE_PORT_FIXTURE_FILES = [
  "Cargo.lock", "src/main.rs", ".cargo/config.toml",
  "vendor/libc-0.2.191/Cargo.toml", "vendor/psm-0.1.21/Cargo.toml",
];
