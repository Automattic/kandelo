/** The first `count` little-endian u64 values of a record the kernel wrote. */
export function readRecordFields(record: Uint8Array, count: number): number[] {
  const view = new DataView(record.buffer, record.byteOffset, count * 8);
  return Array.from({ length: count }, (_, index) => {
    const value = Number(view.getBigUint64(index * 8, true));
    if (!Number.isSafeInteger(value)) throw new RangeError("kernel record is outside the supported address range");
    return value;
  });
}
