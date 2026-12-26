/**
 * Events at the host's keyboard as the kernel takes them
 * (`shared::host_input_wire`). What a key means is decided in Rust, in
 * `runtime_core::input::keyboard`.
 */
import { HOST_INPUT_WIRE } from "../generated/abi.js";

const encoder = new TextEncoder();

/** One record. A text longer than any key's name is sent as unknown. */
export function hostInputRecord(kind: number, flags = 0, texts: readonly [string, string] = ["", ""]): Uint8Array {
  const [first, second] = texts.map((text) => {
    const bytes = encoder.encode(text);
    return bytes.byteLength > HOST_INPUT_WIRE.maxTextBytes ? new Uint8Array(0) : bytes;
  });
  const { headerBytes } = HOST_INPUT_WIRE;
  const length = first.byteLength + second.byteLength;
  const record = new Uint8Array(headerBytes + ((length + 3) & ~3));
  const header = new DataView(record.buffer);
  [kind, flags, first.byteLength, second.byteLength].forEach((word, i) => header.setUint32(i * 4, word, true));
  record.set(first, headerBytes);
  record.set(second, headerBytes + first.byteLength);
  return record;
}

/** A key named by its position (`KeyboardEvent.code`) that no DOM event is for. */
export function hostKeyRecord(code: string, down: boolean): Uint8Array {
  return hostInputRecord(HOST_INPUT_WIRE.kinds.key, down ? HOST_INPUT_WIRE.keyFlags.down : 0, [code, ""]);
}
