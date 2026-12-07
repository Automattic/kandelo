// Fail a kgpu test run loudly when it would load a stale GPU executor.
//
// WHY: Node resolves `kandelo_gpu_executor32.wasm` through
// `local-binaries/source-only-v1/` first (binary-resolver.ts), and
// `crates/gpu-executor/build-wasm.sh` refreshes only the ambient
// `local-binaries/` copy. `./run.sh test` runs `xtask verify-fresh`, which
// catches both, but a direct `npx vitest run test/kgpu-*.test.ts` does not,
// and would then test yesterday's executor (slice 5 Task 2's concern).
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { resolveBinary } from '../../src/binary-resolver';

/** The checks' inputs, replaceable by a test of the checks themselves. */
export interface FreshnessProbe {
  /** Throws if the ambient build is missing or stale (`--verify-fresh`). */
  verify(): void;
  /** The executor Node resolves. */
  resolved(): string;
}

const realProbe = (root: string): FreshnessProbe => ({
  verify: () => {
    execFileSync('bash', [join(root, 'crates/gpu-executor/build-wasm.sh'), '--verify-fresh'], { cwd: root, stdio: 'pipe' });
  },
  resolved: () => resolveBinary('kandelo_gpu_executor32.wasm'),
});

export function assertFreshGpuExecutor(root: string, probe: FreshnessProbe = realProbe(root)): void {
  const ambient = join(root, 'local-binaries/kandelo_gpu_executor32.wasm');
  try {
    probe.verify();
  } catch {
    throw Error(`${ambient} is missing or stale for this source tree; rebuild it with `
      + 'scripts/dev-shell.sh bash crates/gpu-executor/build-wasm.sh');
  }
  const resolved = probe.resolved();
  if (!readFileSync(resolved).equals(readFileSync(ambient))) {
    throw Error(`${resolved}, the executor Node loads, differs from the freshly built ${ambient}; re-project it with `
      + "scripts/dev-shell.sh bash -c 'cargo run -q -p xtask --target \"$(rustc -vV | sed -n \"s/^host: //p\")\" -- bootstrap kernel'");
  }
}
