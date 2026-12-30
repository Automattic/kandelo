import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

/**
 * programs/rust/spawn-demo built twice: against the ordinary Kandelo std,
 * which keeps its fork fallback, and against std built with
 * `--cfg kandelo_spawn_only`, which has none. Shared by the Node test and
 * the browser spec so both hosts run the same bytes.
 */
export interface RustSpawnDemo {
  readonly forkFallback: string;
  readonly spawnOnly: string;
  cleanup(): void;
}

export const RUST_SPAWN_DEMO_GUEST_PATH = "/usr/bin/kandelo-spawn-demo";

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), "../../..");
const TARGET = "wasm32-unknown-kandelo-std";

export function buildRustSpawnDemo(): RustSpawnDemo {
  const buildRoot = mkdtempSync(join(tmpdir(), "kandelo-rust-spawn-"));
  const cleanup = (): void => rmSync(buildRoot, { recursive: true, force: true });
  try {
    const build = (name: string, env: NodeJS.ProcessEnv): string => {
      const targetDir = join(buildRoot, name);
      execFileSync("bash", [join(REPO_ROOT, "sdk/bin/wasm32-kandelo-cargo"), "build", "--release"], {
        cwd: join(REPO_ROOT, "programs/rust/spawn-demo"),
        env: { ...process.env, ...env, CARGO_TARGET_DIR: targetDir },
        stdio: "pipe",
        maxBuffer: 64 * 1024 * 1024,
      });
      return join(targetDir, TARGET, "release", "kandelo-spawn-demo.wasm");
    };
    return {
      forkFallback: build("fork-fallback", {}),
      // A separate sysroot: the cfg changes std, and the shared sysroot
      // would otherwise be rebuilt for every other Rust test.
      spawnOnly: build("spawn-only", {
        KANDELO_RUST_DIR: join(homedir(), ".kandelo", "rust-spawn-only"),
        RUSTFLAGS: "--cfg kandelo_spawn_only",
      }),
      cleanup,
    };
  } catch (error) {
    cleanup();
    throw error;
  }
}
