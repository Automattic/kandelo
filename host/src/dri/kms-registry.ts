/**
 * The host's record of which process holds DRM master on card0, as the
 * kernel grants and releases it (`host_kms_set_master`,
 * `host_kms_drop_master`). Presentation is not here: every machine shows
 * KMS scanout through kgpu display records, which the GPU worker applies.
 * The kernel worker publishes the master pid to the panes' stats (slot 8),
 * which the app reads before it hands the display to another program.
 */
export class KmsRegistry {
  private masterPid: number | null = null;
  /** Told each time the master's pid changes, with the new one (null when
   * there is none). The kernel worker publishes it to the panes' stats at
   * once, since its stats are otherwise written only after a vblank, and no
   * vblank follows a master that exits (Rust GPU slice 6 Task 8). */
  onMasterPidChange: ((pid: number | null) => void) | null = null;
  private masterFileId: bigint | null = null;
  private masterLeaseId = 0n;
  private lastMasterLeaseId = 0n;

  setMaster(pid: number, fileId: bigint, leaseId: bigint): boolean {
    const max = 0xffff_ffff_ffff_ffffn;
    if (typeof fileId !== "bigint" || typeof leaseId !== "bigint"
        || fileId <= 0n || fileId > max || leaseId <= 0n || leaseId > max) {
      throw new Error("Invalid DRM master identity");
    }
    if (leaseId < this.lastMasterLeaseId
        || (leaseId === this.lastMasterLeaseId
          && (this.masterFileId !== fileId || this.masterLeaseId !== leaseId))) return false;
    if (leaseId > this.lastMasterLeaseId) this.lastMasterLeaseId = leaseId;
    this.#setMasterPid(pid);
    this.masterFileId = fileId;
    this.masterLeaseId = leaseId;
    return true;
  }

  /** A late release receipt must not clear a renewed grant. */
  dropMaster(fileId: bigint, leaseId: bigint): boolean {
    if (this.masterFileId !== fileId || this.masterLeaseId !== leaseId) return false;
    this.#setMasterPid(null);
    this.masterFileId = null;
    this.masterLeaseId = 0n;
    return true;
  }

  isMasterFile(fileId: bigint | null | undefined): boolean {
    return fileId != null && this.masterFileId === fileId;
  }
  getMasterFileId(): bigint | null { return this.masterFileId; }
  getMasterLeaseId(): bigint { return this.masterLeaseId; }

  /** The master pid is presentation metadata, not authority, and cannot
   * outlive its process. Retiring one process does not close inherited fds,
   * so the grant itself stays until the kernel drops it. */
  retirePresenter(pid: number): void { if (this.masterPid === pid) this.#setMasterPid(null); }
  getMasterPid(): number | null { return this.masterPid; }

  #setMasterPid(pid: number | null): void {
    if (this.masterPid === pid) return;
    this.masterPid = pid;
    this.onMasterPidChange?.(pid);
  }
}
