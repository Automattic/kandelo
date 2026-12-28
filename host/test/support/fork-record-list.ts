import {
  encodeForkImportedGlobalBindings, encodeForkImportedTableBindings, ForkModuleStateRecordKind,
  type ForkImportedGlobalBinding, type ForkImportedTableBinding, type ForkModuleStateRecord,
} from "../../src/fork-module-state";
import { WPK_FORK_IMPORTED_GLOBAL_BINDINGS_OWNER, WPK_FORK_IMPORTED_TABLE_BINDINGS_OWNER } from "../../src/generated/abi";

/** The records of one fork, for tests of what is in them and not of how a program keeps them. */
export class ForkRecordList {
  readonly #records: ForkModuleStateRecord[] = [];

  appendRecord(record: ForkModuleStateRecord): void {
    this.#records.push({ ...record, payload: record.payload.slice() });
  }

  appendModule(activationId: number): void {
    this.appendRecord({ kind: ForkModuleStateRecordKind.Module, activationId, ownerId: 0, payload: new Uint8Array(40).fill(activationId, 0, 32) });
  }

  appendImportedGlobalBindings(bindings: readonly ForkImportedGlobalBinding[]): void {
    this.appendRecord({
      kind: ForkModuleStateRecordKind.ImportedGlobalBindings, activationId: 0,
      ownerId: WPK_FORK_IMPORTED_GLOBAL_BINDINGS_OWNER, payload: encodeForkImportedGlobalBindings(bindings),
    });
  }

  appendImportedTableBindings(bindings: readonly ForkImportedTableBinding[]): void {
    this.appendRecord({
      kind: ForkModuleStateRecordKind.ImportedTableBindings, activationId: 0,
      ownerId: WPK_FORK_IMPORTED_TABLE_BINDINGS_OWNER, payload: encodeForkImportedTableBindings(bindings),
    });
  }

  recordsUnderWay(): number {
    return 1;
  }

  records(): ForkModuleStateRecord[] {
    return this.#records;
  }
}
