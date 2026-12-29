// Host callers supply text. Guest exec and spawn supply byte strings that
// must survive the trip through the host and into the replacement image.
export type ProcessMetadataEntry = string | Uint8Array;

const encoder = new TextEncoder();

export function processMetadataBytes(value: ProcessMetadataEntry): Uint8Array {
  return typeof value === "string" ? encoder.encode(value) : value;
}
