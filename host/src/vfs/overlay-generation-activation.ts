import { InvalidOverlayActivationError,
  type OverlayActivationCodec, type OverlayActivationRecord } from "./overlay-activation-codec";

/** The record in force of the two replicas, without changing them. */
export function selectOverlayActivationReplicas(
  codec: OverlayActivationCodec, copies: readonly (Uint8Array | null)[],
) {
  const replicas: [OverlayActivationRecord | null, OverlayActivationRecord | null] = [null, null];
  let invalid = false;
  for (const replica of [0, 1] as const) {
    const bytes = copies[replica];
    if (!bytes?.length) continue;
    try { replicas[replica] = codec.decode(bytes); }
    catch (error) {
      if (!(error instanceof InvalidOverlayActivationError)) throw error;
      invalid = true;
    }
  }
  return { replicas, current: codec.select(replicas, invalid) };
}
