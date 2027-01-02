import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

/**
 * programs/rust/stacker-demo built with wasm32-kandelo-cargo. Its committed
 * Cargo.lock selects registry libc 0.2.192 and psm 0.1.32; the SDK builds
 * them as its Kandelo ports from a private lockfile. Shared by the Node
 * test and the browser spec so both hosts run the same bytes.
 */
export interface RustStackerDemo {
  readonly program: string;
  /** The project's Cargo.lock before and after the build. */
  readonly lockBefore: string;
  readonly lockAfter: string;
  /** What wasm32-kandelo-cargo printed on stderr while building. */
  readonly buildLog: string;
  /** The build's record of the ports it used. */
  readonly record: string;
  /** Runs wasm32-kandelo-cargo with these arguments in the project. */
  cargo(args: string[]): { stdout: string; stderr: string };
  cleanup(): void;
}

export const RUST_STACKER_DEMO_GUEST_PATH = "/usr/bin/kandelo-stacker-demo";

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), "../../..");
const PROJECT = join(REPO_ROOT, "programs/rust/stacker-demo");
const TARGET = "wasm32-unknown-kandelo-std";

export function buildRustStackerDemo(): RustStackerDemo {
  const buildRoot = mkdtempSync(join(tmpdir(), "kandelo-rust-stacker-"));
  const cleanup = (): void => rmSync(buildRoot, { recursive: true, force: true });
  try {
    const lock = join(PROJECT, "Cargo.lock");
    const lockBefore = readFileSync(lock, "utf8");
    const cargo = (args: string[]) => {
      const run = spawnSync("bash", [join(REPO_ROOT, "sdk/bin/wasm32-kandelo-cargo"), ...args], {
        cwd: PROJECT,
        env: { ...process.env, CARGO_TARGET_DIR: buildRoot },
        encoding: "utf8",
        maxBuffer: 64 * 1024 * 1024,
      });
      if (run.status !== 0) {
        throw new Error(`wasm32-kandelo-cargo ${args.join(" ")} exited ${run.status}\n${run.stderr}`);
      }
      return { stdout: run.stdout, stderr: run.stderr };
    };
    const build = cargo(["build", "--release", "--locked"]);
    return {
      program: join(buildRoot, TARGET, "release", "kandelo-stacker-demo.wasm"),
      lockBefore,
      lockAfter: readFileSync(lock, "utf8"),
      buildLog: build.stderr,
      record: readFileSync(join(buildRoot, "kandelo-sdk-crates", "ports.txt"), "utf8"),
      cargo,
      cleanup,
    };
  } catch (error) {
    cleanup();
    throw error;
  }
}
