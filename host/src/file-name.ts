/**
 * File names of the host as text.
 *
 * A POSIX file name is bytes. Almost all are UTF-8, and those are ordinary
 * text here. A byte that is not part of UTF-8 becomes the code unit U+DC00 plus
 * the byte, as in Python (`surrogateescape`). No valid text has such a unit
 * alone, so two names stay two, and the bytes can be made again.
 *
 * WHY JavaScript: Node's `fs` is the host's only way to its files, and takes a
 * path as text or as bytes.
 */
const strict = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
const encoder = new TextEncoder();
const ESCAPE = 0xdc00;

/** The length of the UTF-8 sequence that begins with `lead`, if one does. */
function sequenceLength(lead: number): number {
  return lead < 0x80 ? 1 : lead < 0xc2 ? 0 : lead < 0xe0 ? 2 : lead < 0xf0 ? 3 : lead < 0xf5 ? 4 : 0;
}

/** The text of `bytes`, if all of them are UTF-8. */
function wholeText(bytes: Uint8Array): string | undefined {
  try { return strict.decode(bytes); } catch { return undefined; }
}

export function decodeName(bytes: Uint8Array): string {
  const text = wholeText(bytes);
  if (text !== undefined) return text;
  let name = "";
  for (let at = 0; at < bytes.length;) {
    const length = sequenceLength(bytes[at]!);
    // A sequence that ends too early is refused as well.
    const character = length === 0 ? undefined : wholeText(bytes.subarray(at, at + length));
    name += character ?? String.fromCharCode(ESCAPE + bytes[at]!);
    at += character === undefined ? 1 : length;
  }
  return name;
}

export function encodeName(name: string): Uint8Array<ArrayBuffer> {
  if (name.isWellFormed()) return encoder.encode(name);
  const bytes: number[] = [];
  for (const character of name) {
    const unit = character.charCodeAt(0);
    if (character.length === 1 && unit >= ESCAPE + 0x80 && unit <= ESCAPE + 0xff) bytes.push(unit - ESCAPE);
    else bytes.push(...encoder.encode(character));
  }
  return Uint8Array.from(bytes);
}

/** What Node's `fs` is to get for `path`: the text itself, if it can say it. */
export function nativePath(path: string): string | Buffer {
  return path.isWellFormed() ? path : Buffer.from(encodeName(path).buffer);
}
