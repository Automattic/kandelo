import type { HostFileOffset } from "./types";

// WHY: PlatformIO implementations are host callbacks. Capture the numeric
// operations used to validate their results before any callback can replace a
// writable global and make an inexact offset appear safe.
const intrinsicBigInt = BigInt;
const intrinsicNumber = Number;
const intrinsicNumberIsSafeInteger = Number.isSafeInteger;
const MIN_I64 = -(1n << 63n);
const MAX_I64 = (1n << 63n) - 1n;
const MIN_SAFE_INTEGER = intrinsicBigInt(Number.MIN_SAFE_INTEGER);
const MAX_SAFE_INTEGER = intrinsicBigInt(Number.MAX_SAFE_INTEGER);

function offsetError(
  code: "EINVAL" | "EOVERFLOW",
  message: string,
): Error & { code: string } {
  const error = new Error(`${code}: ${message}`) as Error & { code: string };
  error.code = code;
  return error;
}

function exactI64(value: HostFileOffset): bigint {
  if (typeof value === "number") {
    if (!intrinsicNumberIsSafeInteger(value)) {
      throw offsetError(
        "EOVERFLOW",
        "file offset is not exactly representable",
      );
    }
    return intrinsicBigInt(value);
  }
  if (value < MIN_I64 || value > MAX_I64) {
    throw offsetError("EOVERFLOW", "file offset is outside signed i64");
  }
  return value;
}

/** Validate a positioned-I/O offset, which must name a non-negative byte. */
export function checkedHostFilePosition(
  value: HostFileOffset,
): HostFileOffset {
  const exact = exactI64(value);
  if (exact < 0n) {
    throw offsetError("EINVAL", "negative positioned I/O offset");
  }
  return value;
}

/**
 * Node's synchronous read API supports bigint positions but rejects the
 * signed-i64 maximum even though the native pread operation can address it.
 */
export function hostFilePositionForNodeRead(
  value: HostFileOffset,
  length: number,
): HostFileOffset {
  const checked = checkedHostFilePosition(value);
  if (
    length > 0
    && typeof checked === "bigint"
    && checked === MAX_I64
  ) {
    throw offsetError(
      "EOVERFLOW",
      "Node read API cannot represent the file offset",
    );
  }
  return checked;
}

/**
 * Narrow an offset only for a backend API whose position contract is a
 * JavaScript safe integer.
 */
function hostFileOffsetToSafeNumber(
  value: HostFileOffset,
): number {
  const exact = exactI64(value);
  if (exact < MIN_SAFE_INTEGER || exact > MAX_SAFE_INTEGER) {
    throw offsetError(
      "EOVERFLOW",
      "backend cannot represent the file offset exactly",
    );
  }
  return intrinsicNumber(exact);
}

/** Narrow a non-negative positioned-I/O offset for a number-only backend. */
export function hostFilePositionToSafeNumber(
  value: HostFileOffset,
): number {
  const checked = checkedHostFilePosition(value);
  return hostFileOffsetToSafeNumber(checked);
}
