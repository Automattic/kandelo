import { describe, expect, it, vi } from "vitest";
import { KmsRegistry } from "../src/dri/kms-registry.js";

describe("KmsRegistry", () => {
  it("uses exact file and grant identity independently of presenter PID", () => {
    const kms = new KmsRegistry();
    expect(kms.isMasterFile(1n)).toBe(false);
    expect(kms.setMaster(7, 1n, 1n)).toBe(true);
    expect(kms.isMasterFile(1n)).toBe(true);
    expect(kms.isMasterFile(2n)).toBe(false);
    expect(kms.dropMaster(2n, 1n)).toBe(false);
    expect(kms.dropMaster(1n, 2n)).toBe(false);
    expect(kms.isMasterFile(1n)).toBe(true);
    expect(kms.dropMaster(1n, 1n)).toBe(true);
    expect(kms.isMasterFile(1n)).toBe(false);
    expect(kms.setMaster(7, 1n, 1n)).toBe(false);
    expect(kms.setMaster(8, 1n, 2n)).toBe(true);
    expect(kms.dropMaster(1n, 1n)).toBe(false);
    expect(kms.getMasterPid()).toBe(8);
  });

  it("reports each master pid change, and a retired process's pid, once", () => {
    const kms = new KmsRegistry();
    const changes = vi.fn();
    kms.onMasterPidChange = changes;
    kms.setMaster(7, 1n, 1n);
    kms.setMaster(7, 1n, 1n);
    kms.retirePresenter(9);
    kms.retirePresenter(7);
    kms.setMaster(8, 2n, 2n);
    kms.dropMaster(2n, 2n);
    expect(changes.mock.calls).toEqual([[7], [null], [8], [null]]);
  });
});
