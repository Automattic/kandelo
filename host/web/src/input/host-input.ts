/**
 * Events at the host's keyboard and pointer as the kernel takes them
 * (`shared::host_input_wire`). What they mean is decided in Rust, in
 * `runtime_core::input`.
 */
import { HOST_INPUT_WIRE } from "../../../src/generated/abi.js";

const { kinds: KIND, keyFlags: KEY, pointerFlags: POINTER, headerBytes, maxTextBytes } = HOST_INPUT_WIRE;
const encoder = new TextEncoder();

/** A record without values. */
export function hostInputRecord(kind: number, flags = 0): Uint8Array {
  const record = new Uint8Array(headerBytes);
  const header = new DataView(record.buffer);
  header.setUint32(0, kind, true);
  header.setUint32(4, flags, true);
  return record;
}

/** A key by its position and value (`KeyboardEvent.code` and `key`). A text
 *  longer than any key's name is sent as unknown. */
export function hostKeyRecord(flags: number, position: string, value: string): Uint8Array {
  const texts = [position, value].map((text) => {
    const bytes = encoder.encode(text);
    return bytes.byteLength > maxTextBytes ? new Uint8Array(0) : bytes;
  });
  const length = texts[0].byteLength + texts[1].byteLength;
  const record = new Uint8Array(headerBytes + ((length + 3) & ~3));
  record.set(hostInputRecord(KIND.key, flags));
  const header = new DataView(record.buffer);
  texts.forEach((text, i) => header.setUint32(8 + i * 4, text.byteLength, true));
  record.set(texts[0], headerBytes);
  record.set(texts[1], headerBytes + texts[0].byteLength);
  return record;
}

/** Press or release a key, by its position, that no DOM event is for. */
export function hostKeyPress(position: string, down: boolean): Uint8Array {
  return hostKeyRecord(down ? KEY.down : 0, position, "");
}

function numbersRecord(kind: number, flags: number, numbers: readonly number[]): Uint8Array {
  const record = hostInputRecord(kind, flags);
  const header = new DataView(record.buffer);
  numbers.forEach((number, i) => header.setFloat32(8 + i * 4, number, true));
  return record;
}

/** Where the pointer is on a screen, or how far it moved (`relative`), in any
 *  unit that `width` and `height` share. */
export interface HostPointerPosition {
  x: number;
  y: number;
  width: number;
  height: number;
  relative?: boolean;
  /** The event is for something else than the screen. */
  outside?: boolean;
}

export function hostPointerRecord(
  event: { type: string; buttons: number },
  { x, y, width, height, relative = false, outside = false }: HostPointerPosition,
): Uint8Array {
  // The three buttons' flags are their bits in `buttons`.
  const flags = (event.buttons & (POINTER.left | POINTER.right | POINTER.middle))
    | (event.buttons !== 0 ? POINTER.anyButton : 0)
    | (event.type === "pointerdown" || event.type === "mousedown" ? POINTER.down : 0)
    | (relative ? POINTER.relative : 0)
    | (outside ? POINTER.outside : 0);
  return numbersRecord(KIND.pointer, flags, [x, y, width, height]);
}

/** The host lost the pointer: no release will come. */
export function hostPointerLost(): Uint8Array {
  return hostInputRecord(KIND.pointerLost);
}

export function hostWheelRecord(e: Pick<WheelEvent, "deltaX" | "deltaY" | "deltaMode">): Uint8Array {
  return numbersRecord(KIND.wheel, e.deltaMode === 1 ? HOST_INPUT_WIRE.wheelLines : 0, [e.deltaX, e.deltaY]);
}

function valuesRecord(kind: number, values: readonly number[]): Uint8Array {
  const record = hostInputRecord(kind);
  const header = new DataView(record.buffer);
  values.forEach((value, i) => header.setInt32(8 + i * 4, value, true));
  return record;
}

/** Events of another machine's evdev devices: device (0 keyboard, 1 pointer),
 *  type, code and value of each. */
export function evdevRecords(...events: ReadonlyArray<readonly [0 | 1, number, number, number]>): Uint8Array {
  const records = new Uint8Array(events.length * headerBytes);
  events.forEach((event, i) => records.set(valuesRecord(KIND.evdev, event), i * headerBytes));
  return records;
}

/** The range of the absolute axes that `evdevRecords` positions use. */
export function evdevRangeRecord(width: number, height: number): Uint8Array {
  return valuesRecord(KIND.evdevRange, [width, height]);
}
