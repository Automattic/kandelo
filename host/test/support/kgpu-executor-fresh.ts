// Fail a kgpu test run loudly when it would load a stale GPU executor.
//
// WHY: Node resolves `kandelo_gpu_executor32.wasm` through
// `local-binaries/source-only-v1/` first (shared/binary-resolver.ts), and
// `crates/gpu-executor/build-wasm.sh` refreshes only the ambient
// `local-binaries/` copy. `./run.sh test` runs `xtask verify-fresh`, which
// catches both, but a direct `npx vitest run test/kgpu-*.test.ts` does not,
// and would then test yesterday's executor (slice 5 Task 2's concern).
import { execFileSync } from 'node:child_process';
import { join } from 'node:path';
import { resolveBinary } from '../../src/shared/binary-resolver';
import { assertGpuExecutorFreshness } from './kgpu-executor-freshness';

export function assertFreshGpuExecutor(root: string): void {
  assertGpuExecutorFreshness(root, {
    verify: () => {
      execFileSync('bash', [join(root, 'crates/gpu-executor/build-wasm.sh'), '--verify-fresh'], { cwd: root, stdio: 'pipe' });
    },
    resolved: () => resolveBinary('kandelo_gpu_executor32.wasm'),
  });
}
