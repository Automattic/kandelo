import { InvalidOverlayActivationError, type OverlayActivationRecord } from "./overlay-activation-codec";
import { digestOverlayStoragePrefix } from "./overlay-generation-seal";
import type { OverlayGenerationFiles, SelectedOverlayGeneration } from "./overlay-generation-selection";

export function createRetirementReceipt(files: OverlayGenerationFiles, source: SelectedOverlayGeneration) {
  const digest = (file: SelectedOverlayGeneration["journal"]) => digestOverlayStoragePrefix(files.sealCodec, file, file.len());
  const receipt = files.activationCodec.retirementReceipt(crypto.getRandomValues(new Uint8Array(32)),
    digest(source.journal), source.index && digest(source.index));
  return { receipt, nonce: files.activationCodec.retirementBinding(receipt) };
}

export async function stageRetirementReceipt(
  files: OverlayGenerationFiles, active: OverlayActivationRecord, seal: Uint8Array, receipt: Uint8Array,
): Promise<void> {
  const target = await files.open(active.slot, "retirement", true);
  if (!target) throw new Error("Cannot stage legacy journal retirement");
  try {
    target.truncate(0);
    target.writeAllAt(0, receipt);
    target.flush();
    if (target.len() !== receipt.length) throw new InvalidOverlayActivationError();
    const saved = new Uint8Array(receipt.length);
    target.readExactAt(0, saved);
    files.activationCodec.retirementDigests(active, seal, saved);
  } finally { target.close(); }
}
