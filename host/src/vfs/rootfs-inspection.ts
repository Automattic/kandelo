import { AnswerReader } from "../machine-request";
import { StorageMemoryBudget, StorageMetadataMap } from "./storage-memory-budget";

/** Decode copied kernel metadata; this module owns no filesystem state. */
export function decodeInspectionResourceLimits(
  bytes: Uint8Array,
  budget = new StorageMemoryBudget(),
): StorageMetadataMap<string, number> {
  const reader = new AnswerReader(bytes);
  const temporary = budget.reserve(bytes.byteLength * 2);
  let resources: StorageMetadataMap<string, number> | undefined;
  try {
    resources = new StorageMetadataMap<string, number>(budget);
    while (!reader.done) resources.set(reader.text(), reader.number());
    return resources;
  } catch (error) { resources?.dispose(); throw error; }
  finally { temporary.release(); }
}
