export interface BorrowedVforkWorkspaceLayout {
  readonly scratchAddress: number;
  readonly scratchBytes: number;
}

interface ScratchReservation {
  readonly address: number;
  readonly size: number;
  readonly previousCursor: number;
}

function checkedEnd(address: number, bytes: number, label: string): number {
  if (
    !Number.isSafeInteger(address)
    || address <= 0
    || !Number.isSafeInteger(bytes)
    || bytes < 0
    || address > Number.MAX_SAFE_INTEGER - bytes
  ) {
    throw new RangeError(`${label} is not an exact guest-memory range`);
  }
  return address + bytes;
}

function alignUp(value: number, alignment: number, label: string): number {
  if (
    !Number.isSafeInteger(alignment)
    || alignment <= 0
    || (alignment & (alignment - 1)) !== 0
  ) {
    throw new RangeError(`${label} has invalid alignment ${alignment}`);
  }
  const aligned = Math.ceil(value / alignment) * alignment;
  if (!Number.isSafeInteger(aligned) || aligned < value) {
    throw new RangeError(`${label} alignment overflows guest memory`);
  }
  return aligned;
}

/**
 * A vfork child's own scratch memory in the address space it shares.
 *
 * WHY: reference codecs use nested scratch reservations, which must not touch
 * the suspended parent's memory. The host reserves this range before the child
 * Worker starts; this class never grows Memory or allocates a mapping.
 */
export class BorrowedVforkWorkspace {
  private readonly scratchEnd: number;
  private scratchCursor: number;
  private readonly scratchReservations: ScratchReservation[] = [];

  constructor(
    private readonly memory: WebAssembly.Memory,
    private readonly layout: BorrowedVforkWorkspaceLayout,
    private readonly label = "borrowed vfork workspace",
  ) {
    this.scratchEnd = checkedEnd(
      layout.scratchAddress,
      layout.scratchBytes,
      `${label} scratch`,
    );
    if (this.scratchEnd > memory.buffer.byteLength) {
      throw new RangeError(`${label} exceeds shared WebAssembly.Memory`);
    }
    this.scratchCursor = layout.scratchAddress;
  }

  readonly allocateScratch = (size: number): number => {
    if (!Number.isSafeInteger(size) || size <= 0) {
      throw new RangeError(`${this.label} scratch size is invalid`);
    }
    const previousCursor = this.scratchCursor;
    const address = alignUp(
      previousCursor,
      16,
      `${this.label} scratch allocation`,
    );
    const end = checkedEnd(address, size, `${this.label} scratch allocation`);
    if (end > this.scratchEnd) {
      throw new RangeError(
        `${this.label} scratch allocation exceeds `
          + `${this.layout.scratchBytes} admitted bytes`,
      );
    }
    new Uint8Array(this.memory.buffer, address, size).fill(0);
    this.scratchReservations.push({ address, size, previousCursor });
    this.scratchCursor = end;
    return address;
  };

  readonly deallocateScratch = (address: number, size: number): void => {
    const reservation = this.scratchReservations.pop();
    if (
      !reservation
      || reservation.address !== address
      || reservation.size !== size
    ) {
      if (reservation) this.scratchReservations.push(reservation);
      throw new Error(`${this.label} scratch release is not LIFO-exact`);
    }
    new Uint8Array(this.memory.buffer, address, size).fill(0);
    this.scratchCursor = reservation.previousCursor;
  };

  /** Whether `address` lies in this workspace's scratch range. */
  ownsScratch(address: number): boolean {
    return (
      address >= this.layout.scratchAddress && address < this.scratchEnd
    );
  }

  /** Prove that the child gave all of it back. */
  assertAttachComplete(): void {
    if (this.scratchReservations.length !== 0) {
      throw new Error(
        `${this.label} retained ${this.scratchReservations.length} `
          + "scratch reservation(s) after attach",
      );
    }
    if (this.scratchCursor !== this.layout.scratchAddress) {
      throw new Error(`${this.label} scratch cursor did not return to its base`);
    }
  }
}
