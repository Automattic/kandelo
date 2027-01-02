const text = (value: string) => [value.length, ...new TextEncoder().encode(value)];
const section = (id: number, body: number[]) => [id, body.length, ...body];

/** `(func (export "__abi_version") (result i32) i32.const <abi>)`, with
 * functions that it imports from `module`, a memory of its own, and a stamp of
 * the ABI `contract`; a number stands for 32 such bytes. */
export function programOfAbi(abi: number, { imports = [], module = "env", memory = false, contract }: {
  imports?: string[]; module?: string; memory?: boolean; contract?: number | Uint8Array;
} = {}): Uint8Array {
  return Uint8Array.from([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    ...contract === undefined ? [] : section(0, [...text("kandelo.abi.contract"), ...typeof contract === "number" ? Array(32).fill(contract) : contract]),
    0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f,
    ...imports.length === 0 ? [] : section(2, [imports.length, ...imports.flatMap((name) => [...text(module), ...text(name), 0, 0])]),
    0x03, 0x02, 0x01, 0x00,
    ...memory ? section(5, [0x01, 0x00, 0x01]) : [],
    ...section(7, [0x01, ...text("__abi_version"), 0x00, imports.length]),
    // The number takes two bytes of signed LEB128, so that 64 and more fit.
    0x0a, 0x07, 0x01, 0x05, 0x00, 0x41, (abi & 0x7f) | 0x80, abi >> 7, 0x0b,
  ]);
}
