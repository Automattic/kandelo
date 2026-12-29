import {
  CHANNEL_RESULT_CONTRACTS,
  CHANNEL_RESULT_DEFAULT_KIND,
  type ChannelResultKind,
} from "./generated/abi";

export type ChannelScalarValue = number | bigint;

/**
 * Remove only the canonical extension that carried a guest-width unsigned
 * value through the physical i64 channel slot.
 *
 * wasm32 libc may zero-extend typed arguments or sign-extend values that pass
 * through `long`. Both encodings preserve the same low u32. Any other high
 * word would be a lossy alias and is rejected.
 */
export function canonicalGuestUnsignedScalar(
  raw: bigint,
  pointerWidth: 4 | 8,
  field: string,
): bigint {
  const physical = BigInt.asUintN(64, raw);
  if (pointerWidth === 8) return physical;
  if (pointerWidth !== 4) {
    throw new RangeError(`${field} has an unsupported guest width`);
  }
  const low = BigInt.asUintN(32, physical);
  const signExtended = BigInt.asUintN(64, BigInt.asIntN(32, low));
  if (physical !== low && physical !== signExtended) {
    throw new RangeError(`${field} is not canonically extended from wasm32`);
  }
  return low;
}

export function channelResultKind(syscallNr: number): ChannelResultKind {
  return CHANNEL_RESULT_CONTRACTS[syscallNr]
    ?? CHANNEL_RESULT_DEFAULT_KIND;
}
