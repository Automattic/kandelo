import type { ForkModuleStateRecord } from "../../src/program/fork-module-state";

/** The records of one fork, for tests of what is in them and not of how a program keeps them. */
export class ForkRecordList {
  readonly #records: ForkModuleStateRecord[] = [];

  appendRecord(record: ForkModuleStateRecord): void {
    this.#records.push({ ...record, payload: record.payload.slice() });
  }

  records(): ForkModuleStateRecord[] {
    return this.#records;
  }
}
