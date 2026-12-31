/** The facts and effects that a host and the kernel exchange about programs;
 * `shared::program_control`. */
import { PROGRAM_CONTROL } from "../generated/abi";

const { fields: FIELD, record_bytes: RECORD_BYTES } = PROGRAM_CONTROL;

/** One fact or effect; `shared::program_control::Record`. */
export interface ProgramRecord {
  kind: number;
  program: number;
  task: number;
  a: number;
  b: number;
  c: number;
}

export function encodeProgramRecords(records: readonly Partial<ProgramRecord>[]): Uint8Array {
  const bytes = new Uint8Array(records.length * RECORD_BYTES);
  const view = new DataView(bytes.buffer);
  records.forEach((record, index) => {
    const at = index * RECORD_BYTES;
    view.setUint32(at + FIELD.kind, record.kind ?? 0, true);
    view.setUint32(at + FIELD.task, record.task ?? 0, true);
    view.setBigUint64(at + FIELD.program, BigInt(record.program ?? 0), true);
    // An exit status can be negative; the kernel hands the same bits back.
    view.setInt32(at + FIELD.a, (record.a ?? 0) | 0, true);
    view.setInt32(at + FIELD.b, (record.b ?? 0) | 0, true);
    view.setInt32(at + FIELD.c, (record.c ?? 0) | 0, true);
  });
  return bytes;
}

export function decodeProgramRecords(bytes: Uint8Array): ProgramRecord[] {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const records: ProgramRecord[] = [];
  for (let at = 0; at < bytes.byteLength; at += RECORD_BYTES) {
    records.push({
      kind: view.getUint32(at + FIELD.kind, true),
      task: view.getUint32(at + FIELD.task, true),
      program: Number(view.getBigUint64(at + FIELD.program, true)),
      a: view.getInt32(at + FIELD.a, true),
      b: view.getInt32(at + FIELD.b, true),
      c: view.getInt32(at + FIELD.c, true),
    });
  }
  return records;
}
