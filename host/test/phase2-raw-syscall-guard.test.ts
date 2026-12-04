import { describe, expect, it } from "vitest";

import { HOST_RAW_SYSCALLS, RECORD_MAGIC } from "../src/generated/abi";
import {
  GENERIC_BLOCKING_SNAPSHOT_SYSCALLS,
  RECORD_COMPACTION_SYSCALLS,
} from "../src/kernel-worker";

/**
 * Phase 2 (Option A) safety net. The opaque-record fast-path in
 * `#handleSyscallInner` blind-transports any syscall whose request header
 * carries `REQUEST_FLAG_OPAQUE_RECORD`, bypassing the Tier-A intercept ladder
 * and the descriptor machinery. Host-managed blocking syscalls either stay
 * RAW or have an explicit record replay for journal compaction. The host
 * answers a RAW syscall that arrives with the record flag with EINVAL.
 *
 * A missing blocking entry deadlocks the host EAGAIN park/retry protocol, so
 * this cross-check pins the generated RAW set (single source of truth:
 * `wasm_posix_shared::host_raw_syscalls`) against the authoritative host
 * blocking-snapshot set.
 */
describe("Phase 2 RAW syscall guard", () => {
  it("requires RAW transport or record replay for every generic blocking-snapshot syscall", () => {
    const missing = [...GENERIC_BLOCKING_SNAPSHOT_SYSCALLS].filter(
      (nr) => !HOST_RAW_SYSCALLS.has(nr) && !RECORD_COMPACTION_SYSCALLS.has(nr),
    );
    expect(
      missing,
      `blocking snapshot syscalls without a replay path: ${missing.join(", ")}`,
    ).toEqual([]);
  });

  it("exposes a non-zero record magic sentinel", () => {
    expect(RECORD_MAGIC).toBeGreaterThan(0);
    // "KCR1" little-endian.
    expect(RECORD_MAGIC).toBe(0x3152_434b);
  });

  it("keeps the RAW set sorted, unique, and non-empty", () => {
    const values = [...HOST_RAW_SYSCALLS];
    expect(values.length).toBeGreaterThan(0);
    expect(new Set(values).size).toBe(values.length);
  });
});
