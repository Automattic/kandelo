import { readFileSync } from 'node:fs';
import { join } from 'node:path';

interface FreshnessProbe {
  verify(): void;
  resolved(): string;
}

export function assertGpuExecutorFreshness(root: string, probe: FreshnessProbe): void {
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
