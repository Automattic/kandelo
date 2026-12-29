import { defineConfig } from 'vitest/config';
import base from './vitest.config.ts';

// Prepared-product cases use the normally built/pinned Rust kernel. SDK cases
// compile their own C executables; boundary cases connect that real kernel to
// host transport. Neither needs the unrelated global program-fixture inventory.
export default defineConfig({
  ...base,
  test: { ...base.test, globalSetup: ['test/shared-memory-tool-setup.ts'], include: ['node/test/grouped-sdk-execution.test.ts', 'node/test/grouped-session-runtime.test.ts', 'test/exec-state-tracking.test.ts', 'node/test/group-memory-worker-boundary.test.ts'], maxWorkers: 1 },
});
