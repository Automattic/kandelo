import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");

/** Build through the public Cargo wrapper, including a no-change second build. */
export function buildRustBacktraceFixture(directory: string): string {
  const target = join(directory, "target");
  const program = join(target, "wasm32-unknown-kandelo-std/debug/kandelo-backtrace.wasm");
  // CARGO_PROFILE_DEV_DEBUG=0, which saves disk space, would build the program
  // without the source lines that its Cargo.toml asks for and the tests expect.
  const environment = Object.entries(process.env).filter(([name]) => !name.startsWith("CARGO_PROFILE_"));
  const options = {
    cwd: join(repo, "programs/rust/backtrace"),
    env: {
      ...Object.fromEntries(environment),
      KANDELO_RUST_DIR: join(directory, "sysroot"),
      CARGO_TARGET_DIR: target,
      RUSTFLAGS: `--remap-path-prefix=${repo}=/usr/src/kandelo --remap-path-prefix=${directory}=/usr/src/kandelo-test`,
    },
    maxBuffer: 64 * 1024 ** 2,
  };
  const build = () => execFileSync("bash", [join(repo, "sdk/bin/wasm32-kandelo-cargo"), "build"], options);
  build();
  const digest = () => createHash("sha256").update(readFileSync(program)).digest("hex");
  const first = digest();
  build();
  if (digest() !== first) throw new Error("unchanged Cargo build changed the prepared backtrace artifact");
  return program;
}
