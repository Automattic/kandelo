import { bytesToHex, hexToBytes } from "@noble/hashes/utils.js";
import type { CentralizedKernelWorker } from "../kernel-worker";
import { ERRNO } from "../generated/abi";
import { InvalidOverlayActivationError, OverlayActivationControlPair, sameOverlayActivationIdentity,
  UnconfirmedOverlayActivationError } from "./overlay-generation-activation";
import type { OverlayActivationRecord } from "./overlay-activation-codec";
import { LiveFilesystemCompactor } from "./overlay-generation-selection";
import type { PersistentOverlayStorage } from "./overlay-storage";

type Slot = "legacy" | "g0" | "g1";
type PairFile = "checkpoint" | "log";
export type StandaloneKifsJournalFile = `${Slot}.${PairFile}` | "activation0" | "activation1";
export const STANDALONE_KIFS_JOURNAL_DIRECTORY_SUFFIX = ".redo.d";

export interface StandaloneKifsJournalFiles {
  open(file: StandaloneKifsJournalFile, create: boolean): Promise<PersistentOverlayStorage | null>;
  flushDirectory?(): void;
}

interface JournalPair {
  checkpoint: PersistentOverlayStorage;
  log: PersistentOverlayStorage;
}

// 2026-11-30: The entry adapters supply only these ingress operations so
// generation maintenance does not hold the worker itself across awaits.
type JournalKernel = Pick<CentralizedKernelWorker, "overlayActivationCodec" | "configureKifsV3Root"
  | "loadConfiguredRootfs" | "kifsCompactionNeeded" | "rotateKifsJournal">;

async function openPair(files: StandaloneKifsJournalFiles, slot: Slot, create: boolean): Promise<JournalPair> {
  const checkpoint = await files.open(`${slot}.checkpoint`, create && slot !== "legacy");
  if (checkpoint === null) throw new Error(`Standalone KIFS journal checkpoint is absent (${slot})`);
  try {
    const log = await files.open(`${slot}.log`, create);
    if (log === null) throw new Error(`Standalone KIFS redo log is absent (${slot})`);
    return { checkpoint, log };
  } catch (error) {
    try { checkpoint.close(); } catch (closeError) {
      throw new AggregateError([error, closeError], "Failed to open standalone KIFS journal pair");
    }
    throw error;
  }
}

function closePair(pair: JournalPair, report: (error: unknown) => void): void {
  for (const storage of [pair.log, pair.checkpoint]) {
    try { storage.close(); } catch (error) { report(error); }
  }
}

function empty(storage: PersistentOverlayStorage): void {
  if (storage.len() === 0) return;
  storage.truncate(0);
  storage.flush();
}

function journalSlot(record: OverlayActivationRecord | null): Slot {
  if (record === null) return "legacy";
  if (record.slot === "legacy" || record.slot === "g0" || record.slot === "g1") return record.slot;
  throw new Error("Invalid standalone KIFS journal slot");
}

async function assertNoSuccessors(files: StandaloneKifsJournalFiles): Promise<void> {
  for (const slot of ["g0", "g1"] as const) {
    for (const kind of ["checkpoint", "log"] as const) {
      const unanchored = await files.open(`${slot}.${kind}`, false);
      if (unanchored === null) continue;
      unanchored.close();
      throw new Error("Standalone KIFS journal generation exists without activation authority");
    }
  }
}

async function retireBootstrapLog(files: StandaloneKifsJournalFiles): Promise<void> {
  const log = await files.open("legacy.log", false);
  if (log === null) return;
  try {
    if (log.len() > 0) log.truncate(0);
    // 2026-11-30: A failed flush can leave the truncation visible. Retry the
    // flush even when the next attempt sees an empty bootstrap log.
    log.flush();
  } finally { log.close(); }
}

/** The worker holds one exclusive volume lease across selection and rotation. */
export async function bootStandaloneKifsJournal(
  kernel: JournalKernel, files: StandaloneKifsJournalFiles, identity: string, nosuid: boolean,
  mode: "create" | "open", onGeneration: (pair: JournalPair) => void, report: (error: unknown) => void,
): Promise<LiveFilesystemCompactor> {
  const activationCodec = kernel.overlayActivationCodec();
  let decodedControl = false;
  const openControls = () => OverlayActivationControlPair.open({
    activationCodec: { ...activationCodec, decode(bytes) {
      const decoded = activationCodec.decode(bytes);
      decodedControl = true;
      return decoded;
    } },
    open: (replica, create) => files.open(`activation${replica}`, create),
  });
  let controls = await openControls().catch(error => {
    if (mode !== "open" || decodedControl || !(error instanceof InvalidOverlayActivationError)) throw error;
    return null;
  });
  let active: JournalPair;
  let activeRecord: OverlayActivationRecord | null;
  let checksum: OverlayActivationRecord["checksum"];
  try {
    const current = controls?.current ?? null;
    const selected = journalSlot(current);
    if (current !== null && bytesToHex(current.baseDigest) !== identity.toLowerCase()) {
      throw new Error("Standalone KIFS journal authority belongs to a different checkpoint");
    }
    if (mode === "create" && current !== null) {
      throw Object.assign(new Error("Standalone KIFS journal already has an activation record"), { errno: ERRNO.EEXIST });
    }
    if (current === null) await assertNoSuccessors(files);
    active = await openPair(files, selected, mode === "create");
    try {
      if (mode === "create") files.flushDirectory?.();
      const selectedIdentity = selected === "legacy" ? identity : bytesToHex(current!.sealDigest);
      kernel.configureKifsV3Root(active.checkpoint, selectedIdentity, nosuid, { storage: active.log, initialize: mode === "create" });
      checksum = kernel.loadConfiguredRootfs();
      if (current !== null && current.checksum !== checksum) {
        throw new InvalidOverlayActivationError("The KIFS journal and activation record use different checksum formats");
      }
      if (controls === null) {
        // 2026-11-30: A torn first anchor leaves the original pair intact.
        // Verify that pair in Rust before clearing its only possible controls.
        for (const file of ["activation0", "activation1"] as const) {
          const torn = await files.open(file, false);
          if (torn === null) continue;
          try { empty(torn); } finally { torn.close(); }
        }
        controls = await openControls();
      }
      activeRecord = current;
      onGeneration(active);
    } catch (error) {
      closePair(active, report);
      throw error;
    }
  } finally {
    try { controls?.close(); } catch (closeError) { report(closeError); }
  }

  let bootstrapRetirementPending = journalSlot(activeRecord) !== "legacy";
  const rotate = async (authority: OverlayActivationControlPair, proceed: () => boolean) => {
    // 2026-11-30: Anchor the original pair before the first successor exists.
    // A reboot can then distinguish a partially staged pair from an active one.
    let previous = authority.current;
    if (previous === null) {
      files.flushDirectory?.();
      const anchor = authority.next({ slot: "legacy", generation: 0,
        baseDigest: hexToBytes(identity), sealDigest: new Uint8Array(32), checksum });
      try { authority.publish(anchor); }
      catch (error) { throw new UnconfirmedOverlayActivationError(error); }
      activeRecord = anchor;
      previous = anchor;
    }
    const seal = activationCodec.kifsGenerationSeal(previous, crypto.getRandomValues(new Uint8Array(32)));
    const successor = activationCodec.kifsGenerationNext(previous, seal);
    const next = await openPair(files, journalSlot(successor), true);
    let published = false;
    let activated = false;
    try {
      if (!proceed()) return;
      // 2026-11-30: Both controls have selected the predecessor before
      // reusing the inactive slot. Keep every active byte until cutover.
      empty(next.checkpoint);
      empty(next.log);
      files.flushDirectory?.();
      kernel.rotateKifsJournal(next.checkpoint, next.log, bytesToHex(successor.sealDigest), () => {
        published = true;
        authority.publish(successor);
        return true;
      });
      activated = true;
    } catch (error) {
      if (published) throw new UnconfirmedOverlayActivationError(error);
      throw error;
    } finally {
      if (!activated) {
        if (!published) {
          for (const storage of [next.log, next.checkpoint]) {
            try { empty(storage); } catch (error) { report(error); }
          }
        }
        closePair(next, report);
      }
    }

    const retired = active;
    active = next;
    activeRecord = successor;
    onGeneration(next);
    try {
      // 2026-11-30: Keep the seed and the name of its empty redo file so
      // older readers refuse to expose the seed as the active generation.
      empty(retired.log);
      if (previous.slot !== "legacy") empty(retired.checkpoint);
    } catch (error) {
      if (previous.slot === "legacy") bootstrapRetirementPending = true;
      report(error);
    } finally {
      closePair(retired, report);
    }
  };
  return new LiveFilesystemCompactor(async (force, proceed) => {
    if (!force && !bootstrapRetirementPending && !kernel.kifsCompactionNeeded()) return;
    // 2026-11-30: Repair only copies the mounted authority. A failed repair
    // poisons its handles, so reopen them and recheck that exact authority on retry.
    const authority = await openControls();
    try {
      const current = authority.current;
      if (current === null ? activeRecord !== null : activeRecord === null
        || current.sequence !== activeRecord.sequence || !sameOverlayActivationIdentity(current, activeRecord)) {
        throw new InvalidOverlayActivationError("Standalone KIFS journal authority changed while mounted");
      }
      await authority.prepare();
      if (!proceed()) return;
      if (bootstrapRetirementPending) {
        // 2026-11-30: Reopen may have selected a successor after a lost
        // acknowledgement. Reclaim its predecessor only after both copies
        // of the successor authority are durable, including any new name.
        files.flushDirectory?.();
        await retireBootstrapLog(files);
        bootstrapRetirementPending = false;
      }
      if (proceed() && (force || kernel.kifsCompactionNeeded())) await rotate(authority, proceed);
    } finally {
      try { authority.close(); } catch (error) { report(error); }
    }
  }, report);
}
