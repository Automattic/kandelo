// Host callers supply text. Guest exec and spawn supply byte strings that
// must survive the trip through the host and into the replacement image.
export type ProcessMetadataEntry = string | Uint8Array;

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { ignoreBOM: true });

export function processMetadataBytes(value: ProcessMetadataEntry): Uint8Array {
  return typeof value === "string" ? encoder.encode(value) : value;
}

/** Describe metadata for a host-side diagnostic or test selector. */
export function processMetadataText(value: ProcessMetadataEntry): string {
  return typeof value === "string" ? value : decoder.decode(value);
}

export function copyProcessMetadataEntry(value: ProcessMetadataEntry): ProcessMetadataEntry {
  return typeof value === "string" ? value : value.slice();
}
