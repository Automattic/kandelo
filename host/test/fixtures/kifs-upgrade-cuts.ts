import type { CentralizedKernelWorker } from "../../src/kernel-worker";
import { ERRNO } from "../../src/generated/abi";
import { KernelScratchError } from "../../src/kernel-scratch";
import { UnconfirmedOverlayActivationError } from "../../src/vfs/overlay-generation-activation";
import { compactOverlayGeneration, type OverlayGenerationSlot } from "../../src/vfs/overlay-generation-selection";
import type { DiskDirectory } from "../../src/vfs/disk-files";
import type { PersistentOverlayStorage } from "../../src/vfs/overlay-storage";

export const upgradeCuts = ["target-reset", "copying", "trial-complete", "seal-flushed",
  "seal-verified", "first-control-flushed", "both-controls-flushed"] as const;
export type UpgradeCut = typeof upgradeCuts[number];
export const libraryJournalCuts = ["copying", "redo-flushed", "seal-verified",
  "first-control-flushed", "both-controls-flushed"] as const;
type LibraryJournalCut = typeof libraryJournalCuts[number];
export const libraryCheckpointFaults = ["quota", "torn-control", "lost-acknowledgement"] as const;
type LibraryCheckpointFault = typeof libraryCheckpointFaults[number];
const activeCuts = ["data-prefix", "index-prefix", "index-flushed", "first-root-prefix",
  "first-root-flushed", "second-root-prefix", "sync-returned"] as const;
type ActiveCut = typeof activeCuts[number];
const activeBlockBytes = 4096;
const activeIndexPageBytes = 1024;
const tornPrefixBytes = 73;
const sharedBlockPaths = ["/shared-cut-left", "/shared-cut-right"];
export const sharedCutPayload = new TextEncoder().encode("two independently owned files");

export function findActiveBlockOffset(bytes: Uint8Array, value: number): number | undefined {
  // 2026-11-28: Match the test block inside a positioned run. Buffered
  // storage can submit the guest's data and its index together at sync.
  for (let start = 0; start + activeBlockBytes <= bytes.length; start += activeIndexPageBytes) {
    if (bytes[start] === value && bytes.subarray(start, start + activeBlockBytes).every(byte => byte === value)) return start;
  }
  return undefined;
}

export type OwnerAction = "seed" | "seed-sealed" | "verify-deferred" | "retire-interrupted" | "recover-changed" | "quota" | "directory-quota" | "retry" | "recover" | "reopen" | UpgradeCut | `compact-${UpgradeCut}` | "interrupt-writeback" | "retry-writeback" | "verify-retried-writeback" | "verify-writeback" | "compact" | "recover-live" | "confirm-live" | "churn"
  | `active-${ActiveCut}` | "read-active-boundary" | "seed-active-boundary" | "publish-active-boundary" | "inspect-power-boundary" | "inspect-generation-power"
  | "seed-shared-block-cut" | "publish-shared-block-cut" | "inspect-shared-block-cut"
  | `journal-${LibraryJournalCut}` | "journal-init" | "journal-recover" | "journal-reopen"
  | `journal-checkpoint-${LibraryCheckpointFault}` | "journal-checkpoint-retry";

export interface OwnerResult {
  cut?: UpgradeCut | LibraryJournalCut;
  activeCut?: ActiveCut;
  refusedAt?: "append" | "flush";
  volume?: boolean;
  journaled?: boolean;
  generation?: number;
  reclaimed?: string[];
  value?: number;
  retiredFirstFile?: boolean;
  physicalBefore?: number;
  physicalAfter?: number;
}

export interface StorageBoundary {
  phase: string;
  slot?: OverlayGenerationSlot;
  offset?: number;
  length?: number;
  create?: boolean;
}

/** Each call runs in a fresh kernel worker with exclusive storage ownership. */
export async function runUpgradeOwner(
  kernel: CentralizedKernelWorker, files: DiskDirectory, action: OwnerAction,
  reportCut: (message: OwnerResult) => void,
  markAcknowledgement?: (phase: "write" | "sync") => void,
  markStorageBoundary?: (boundary: StorageBoundary) => void,
): Promise<OwnerResult> {
  const reclaimed: string[] = [];
  let publishing = false;
  let refuseSync = false;
  let refusedAt: "append" | "flush" | undefined;
  const quota = (phase: "append" | "flush") => {
    refusedAt = phase;
    throw Object.assign(new Error("injected active-volume quota"), { code: "ENOSPC" });
  };
  const loseOwner = (result: OwnerResult) => {
    reportCut(result);
    // The controller terminates this worker with its storage handles open.
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
    throw new Error("interrupted storage owner resumed");
  };
  const stop = (at: UpgradeCut | LibraryJournalCut) => {
    if (action !== at && action !== `compact-${at}` && action !== `journal-${at}`) return;
    loseOwner({ cut: at });
  };
  const activeCut = activeCuts.find(cut => action === `active-${cut}`);
  let activePhase: "data" | "index" | undefined;
  let rootWrites = 0;
  let stagedVolume: OverlayGenerationSlot | undefined;
  const stopActive = (at: ActiveCut) => {
    if (activeCut === at) loseOwner({ activeCut: at });
  };
  const directoryQuota = action === "directory-quota";
  const publicationFailure = new Error("injected checkpoint activation failure");
  const boundary = (phase: string, edge: "before" | "after", details: Omit<StorageBoundary, "phase"> = {}) =>
    markStorageBoundary?.({ phase: `${phase}.${edge}`, ...details });
  const open = new Map<string, PersistentOverlayStorage>();
  const volumeSlots: string[] = [];
  let volumeCreated: (() => void) | undefined;
  const observed: DiskDirectory = {
    flushNames: files.flushNames === undefined ? undefined : () => {
      if (directoryQuota && publishing) throw Object.assign(new Error("injected directory quota"), { code: "ENOSPC" });
      const phase = publishing ? "candidate-directory-flush" : "directory-flush";
      boundary(phase, "before");
      files.flushNames!();
      boundary(phase, "after");
    },
    async remove(name) {
      await files.remove(name);
      if (action === "retire-interrupted" && name.endsWith(".journal")) loseOwner({ retiredFirstFile: true });
    },
    list: () => {
      if (action === "reopen" || action === "confirm-live") throw new Error("active volume boot enumerated generation slots");
      return files.list();
    },
    async open(name, create) {
      const [slot, file] = (name.includes(".") ? name.split(".") : ["legacy", name]) as [OverlayGenerationSlot, string];
      if ((action === "reopen" || action === "confirm-live") && (file === "journal" || file === "index" || file === "seal")) {
        throw new Error("active volume boot opened a legacy generation file");
      }
      if (file === "volume" && create) { stagedVolume = slot; volumeSlots.push(slot); volumeCreated?.(); }
      if (create) boundary(`${file}-open`, "before", { slot, create });
      const storage = await files.open(name, create);
      if (storage === null) return null;
      open.set(name, storage);
      if (create) boundary(`${file}-open`, "after", { slot, create });
      let wrote = false;
      const operation = (name: "write" | "flush") => {
        // 2026-11-28: Startup also flushes the old activation replicas.
        // Only the candidate's controls can acknowledge new authority.
        const startup = (file === "activation0" || file === "activation1") && !publishing;
        return `${startup ? "startup-" : ""}${file}-${name}`;
      };
      return {
        len: () => storage.len(),
        close: () => { open.delete(name); storage.close(); },
        truncate: length => {
          if (Number(length) === 0 && storage.len() > 0 && (file === "volume" || file === "volume-seal")) {
            reclaimed.push(file);
          }
          boundary(`${file}-truncate`, "before", { slot, length: Number(length) });
          storage.truncate(length);
          boundary(`${file}-truncate`, "after", { slot, length: Number(length) });
        },
        writeAllAt: (offset, bytes) => {
          if (file === "volume-seal") stop("trial-complete");
          if (publishing && file === "activation0" && action === "journal-checkpoint-torn-control") {
            storage.writeAllAt(offset, bytes.subarray(0, 32));
            storage.flush();
            throw publicationFailure;
          }
          if (action === "journal-checkpoint-quota" && file === "volume" && create) {
            storage.writeAllAt(offset, bytes.subarray(0, Math.min(bytes.length, 7)));
            throw Object.assign(new Error("injected journal checkpoint quota"), { code: "ENOSPC" });
          }
          if (action === "quota" && file === "volume" && wrote) {
            throw Object.assign(new Error("injected host quota"), { code: "ENOSPC" });
          }
          if (refuseSync && file === "volume") {
            if (Number(offset) < 8192) throw new Error("attempted a root write before flushing staged changes");
            // Real positioned storage can accept a prefix before refusing growth.
            storage.writeAllAt(offset, bytes.subarray(0, Math.min(bytes.length, 7)));
            quota("append");
          }
          if (activePhase && file === "volume") {
            const root = Number(offset) < 8192;
            let tearAt: number | undefined;
            if (root) {
              rootWrites++;
              if (activeCut === (rootWrites === 1 ? "first-root-prefix" : "second-root-prefix")) tearAt = tornPrefixBytes;
            } else if (activeCut === "data-prefix") {
              const data = findActiveBlockOffset(bytes, 40) ?? findActiveBlockOffset(bytes, 42);
              if (data !== undefined) tearAt = data + tornPrefixBytes;
            } else if (activeCut === "index-prefix" && activePhase === "index"
                && bytes.length >= activeIndexPageBytes && bytes.length % activeIndexPageBytes === 0) {
              // 2026-11-28: This small fixture appends its final index page
              // at the end of the sync run, after any buffered file blocks.
              tearAt = bytes.length - activeIndexPageBytes + tornPrefixBytes;
            }
            if (activeCut && tearAt !== undefined) {
              storage.writeAllAt(offset, bytes.subarray(0, tearAt));
              stopActive(activeCut);
            }
          }
          // 2026-11-28: Use the known operation phase and actual offset.
          // A single positioned call can include both payload and index bytes.
          const phase = activePhase && file === "volume"
            ? Number(offset) < 8192 ? `root-${rootWrites}-write`
              : activePhase === "data" ? "guest-volume-write" : "sync-volume-write"
            : operation("write");
          const details = { slot, offset: Number(offset), length: bytes.length };
          boundary(phase, "before", details);
          storage.writeAllAt(offset, bytes);
          boundary(phase, "after", details);
          wrote = true;
          if (file === "volume") stop("copying");
        },
        readExactAt: (offset, bytes) => {
          storage.readExactAt(offset, bytes);
          if (file === "volume-seal" && wrote) {
            publishing = true;
            stop("seal-verified");
          }
        },
        flush: () => {
          if (refuseSync && file === "volume") quota("flush");
          const phase = activePhase && file === "volume"
            ? rootWrites === 0 ? "payload-flush" : `root-${rootWrites}-flush`
            : operation("flush");
          boundary(phase, "before", { slot });
          storage.flush();
          boundary(phase, "after", { slot });
          if (activePhase === "index" && file === "volume") {
            if (rootWrites === 0) stopActive("index-flushed");
            if (rootWrites === 1) stopActive("first-root-flushed");
          }
          if (file === "volume" && !wrote) stop("target-reset");
          if (file === "volume-seal" && wrote) stop("seal-flushed");
          if (file === "volume-redo" && wrote) stop("redo-flushed");
          if (publishing && wrote && file === "activation0") {
            if (action === "journal-checkpoint-lost-acknowledgement") throw publicationFailure;
            stop("first-control-flushed");
          }
          if (publishing && wrote && file === "activation1") stop("both-controls-flushed");
        },
      };
    },
  };
  if (action === "recover-changed") {
    // The fixture simulates an externally restored journal after activation.
    const different = await files.open("journal", false);
    if (!different) throw new Error("missing interrupted predecessor");
    try { different.writeAllAt(different.len(), Uint8Array.of(111)); different.flush(); }
    finally { different.close(); }
  }
  const quotaUpgrade = action === "quota" || directoryQuota;
  const journalInit = action === "journal-init" || libraryJournalCuts.some(cut => action === `journal-${cut}`);
  const upgrade = journalInit || action === "retry" || quotaUpgrade || upgradeCuts.some(cut => cut === action);
  const seed = action === "seed" || action === "seed-sealed";
  const diagnostics: string[] = [];
  const codecs = { activationCodec: kernel.overlayActivationCodec(), sealCodec: kernel.overlaySealCodec() };
  const boot = await kernel.bootComputerPersistence(observed, codecs, true, !seed && !journalInit,
    message => diagnostics.push(message), upgrade ? "development" : "legacy", () => {}, journalInit);
  let legacy = boot?.active;
  const diskFile = (kind: "volume" | "volume-redo") => {
    const found = [...open].find(([name]) => name.endsWith(`.${kind}`));
    if (found === undefined) throw new Error(`the kernel has no ${kind} open`);
    return found[1];
  };
  /** What the records on the disk name. The kernel holds them open only while they change. */
  const authority = async () => {
    const record = await files.open("activation0", false);
    if (record === null) throw new Error("missing activation record");
    try {
      const bytes = new Uint8Array(record.len());
      record.readExactAt(0, bytes);
      return codecs.activationCodec.decode(bytes);
    } finally { record.close(); }
  };
  try {
    if (action.startsWith("journal-")) {
      if (kernel.rootfsReadFile("/base-file")[0] !== 9) throw new Error("lost the checked base");
      const journaled = kernel.getRootfsJournalEnabled();
      if (action === "journal-init") {
        if (!journaled) throw new Error("journal was not activated");
        kernel.rootfsWriteFile("/library-synced", Uint8Array.of(83), 0o640);
        kernel.syncRootfsPersistence();
      }
      if (action.startsWith("journal-checkpoint-")) {
        if (!journaled) throw new Error("checkpoint requires a journaled save");
        const previousRedo = diskFile("volume-redo");
        const { generation } = await authority();
        const shouldFail = action !== "journal-checkpoint-retry";
        const publicationUncertain = shouldFail && action !== "journal-checkpoint-quota";
        if (shouldFail) {
          kernel.rootfsWriteFile("/library-synced", Uint8Array.of(97), 0o640);
          kernel.syncRootfsPersistence();
        }
        const acknowledgedRedo = new Uint8Array(previousRedo.len());
        previousRedo.readExactAt(0, acknowledgedRedo);
        let rotated = false;
        try {
          await kernel.compactSavedDisk();
          rotated = true;
          if (shouldFail) throw new Error("expected a checkpoint failure");
        } catch (error) {
          if (action === "journal-checkpoint-quota") {
            if ((error as NodeJS.ErrnoException).code !== "ENOSPC") throw error;
          } else if (!shouldFail || !(error instanceof UnconfirmedOverlayActivationError)
              || error.cause !== publicationFailure) {
            throw error;
          } else {
            try {
              kernel.rootfsWriteFile("/library-synced", Uint8Array.of(98), 0o640);
              throw new Error("unexpected write after uncertain publication");
            } catch (writeError) {
              if (!(writeError instanceof Error) || writeError.cause !== publicationFailure) throw writeError;
            }
          }
        } finally { await kernel.stopSavedDisk(); }
        if (shouldFail) {
          const bytes = new Uint8Array(previousRedo.len());
          previousRedo.readExactAt(0, bytes);
          if (bytes.length !== acknowledgedRedo.length ||
              !bytes.every((byte, i) => byte === acknowledgedRedo[i])) {
            throw new Error("checkpoint failure modified the predecessor redo log");
          }
        }
        if (rotated === shouldFail || (!publicationUncertain && kernel.rootfsReadFile("/library-synced")[0] !== 97)) {
          throw new Error("checkpoint changed the acknowledged file or selected the wrong authority");
        }
        const result = { journaled, generation, value: 97 };
        if (shouldFail) loseOwner(result);
        return result;
      }
      return { volume: boot === null, journaled,
        generation: boot === null ? (await authority()).generation : undefined,
        value: action === "journal-reopen" ? kernel.rootfsReadFile("/library-synced")[0] : undefined };
    }
    const seedActive = action === "seed-active-boundary" || action === "seed-shared-block-cut";
    if (seedActive || action === "publish-active-boundary" || action === "publish-shared-block-cut") {
      if (boot !== null) throw new Error("active publication requires a KIFS volume");
      if (seedActive) {
        kernel.rootfsWriteFile("/active-boundary", new Uint8Array(4096).fill(41), 0o600);
        kernel.rootfsWriteFile("/active-old", Uint8Array.of(57), 0o600);
        if (action === "seed-shared-block-cut") {
          for (const path of sharedBlockPaths) kernel.rootfsWriteFile(path, new Uint8Array(), 0o600);
        }
      } else {
        if (markStorageBoundary) activePhase = "data";
        kernel.rootfsWriteFile("/active-boundary", new Uint8Array(4096).fill(40), 0o600);
        kernel.rootfsWriteFile("/active-boundary", new Uint8Array(8192).fill(42), 0o600);
        if (action === "publish-shared-block-cut") {
          // 2026-11-28: Put two separately owned payload references and
          // the original rename in the same acknowledged publication.
          for (const path of sharedBlockPaths) kernel.rootfsWriteFile(path, sharedCutPayload, 0o600);
        }
        markAcknowledgement?.("write");
        kernel.rootfsRenameFile("/active-old", "/active-new");
        if (markStorageBoundary) activePhase = "index";
      }
      kernel.syncRootfsPersistence();
      markAcknowledgement?.("sync");
      return { value: seedActive ? 41 : 42 };
    }
    if (activeCut) {
      if (boot !== null) throw new Error("active publication cut requires a KIFS volume");
      kernel.rootfsWriteFile("/active-boundary", new Uint8Array(activeBlockBytes).fill(41), 0o600);
      kernel.syncRootfsPersistence();
      rootWrites = 0;
      activePhase = "data";
      kernel.rootfsWriteFile("/active-boundary", new Uint8Array(activeBlockBytes).fill(40), 0o600);
      kernel.rootfsWriteFile("/active-boundary", new Uint8Array(activeBlockBytes).fill(42), 0o600);
      activePhase = "index";
      kernel.syncRootfsPersistence();
      stopActive("sync-returned");
      throw new Error(`active publication missed ${activeCut}`);
    }
    if (action === "read-active-boundary") {
      const value = kernel.rootfsReadFile("/active-boundary");
      const stat = kernel.rootfsStat("/active-boundary");
      if (value.length !== activeBlockBytes || stat.size !== activeBlockBytes || (stat.mode & 0o777) !== 0o600
          || !value.every(byte => byte === value[0])) {
        throw new Error("active publication recovered inconsistent file metadata");
      }
      return { value: value[0] };
    }
    if (action === "inspect-power-boundary" || action === "inspect-shared-block-cut") {
      const bytes = kernel.rootfsReadFile("/active-boundary");
      const stat = kernel.rootfsStat("/active-boundary");
      const value = bytes[0];
      if (!((value === 41 && bytes.length === 4096) || (value === 42 && bytes.length === 8192))
        || !bytes.every(byte => byte === value) || stat.size !== bytes.length || (stat.mode & 0o777) !== 0o600) {
        throw new Error("power interruption recovered an incomplete publication");
      }
      const [present, absent] = value === 41 ? ["/active-old", "/active-new"] : ["/active-new", "/active-old"];
      const entry = kernel.rootfsReadFile(present);
      if (entry.length !== 1 || entry[0] !== 57) throw new Error("power interruption changed the renamed file");
      try {
        kernel.rootfsStat(absent);
        throw new Error("power interruption recovered both directory names");
      } catch (error) {
        if (!(error instanceof KernelScratchError) || error.errno !== ERRNO.ENOENT) throw error;
      }
      if (action === "inspect-shared-block-cut") {
        const expected = value === 42 ? sharedCutPayload : new Uint8Array();
        for (const path of sharedBlockPaths) {
          const contents = kernel.rootfsReadFile(path);
          const stat = kernel.rootfsStat(path);
          if (stat.size !== expected.length || (stat.mode & 0o777) !== 0o600
              || contents.length !== expected.length || !contents.every((byte, index) => byte === expected[index])) {
            throw new Error("power interruption recovered an incomplete shared-block publication");
          }
        }
      }
      return { value, volume: true, generation: (await authority()).generation };
    }
    if (action === "interrupt-writeback" || action === "retry-writeback") {
      kernel.rootfsWriteFile("/sync-boundary", Uint8Array.of(41), 0o600);
      kernel.syncRootfsPersistence();
      kernel.rootfsWriteFile("/sync-boundary", Uint8Array.of(40), 0o600);
      kernel.rootfsWriteFile("/sync-boundary", Uint8Array.of(42), 0o600);
      if (kernel.rootfsReadFile("/sync-boundary")[0] !== 42) throw new Error("pending write was invisible");
      refuseSync = true;
      let failure: unknown;
      try { kernel.syncRootfsPersistence(); } catch (error) { failure = error; }
      if (!refusedAt || !String(failure).includes("errno 28")) {
        throw new Error("sync did not surface the injected quota failure: " + String(failure));
      }
      if (kernel.rootfsReadFile("/sync-boundary")[0] !== 42) throw new Error("failed sync lost live data");
      if (action === "interrupt-writeback") loseOwner({ value: 42, refusedAt });
      refuseSync = false;
      kernel.syncRootfsPersistence();
      loseOwner({ value: 42, refusedAt });
    }
    if (action === "verify-retried-writeback") {
      if (kernel.rootfsReadFile("/sync-boundary")[0] !== 42) throw new Error("lost a successfully retried sync");
      return { value: 42 };
    }
    if (action === "verify-writeback") {
      if (kernel.rootfsReadFile("/sync-boundary")[0] !== 41) throw new Error("wrong root after interrupted writeback");
      return { value: 41 };
    }
    if (action === "churn") {
      if (boot !== null) throw new Error("churn requires a saved volume");
      const data = new Uint8Array(65536).fill(117);
      const compactions = volumeSlots.length;
      let physicalBefore = 0;
      for (let i = 0; i < 1024 && physicalBefore <= 48 * 1024 * 1024; i++) {
        kernel.rootfsWriteFile("/churn", data, 0o600);
        kernel.syncRootfsPersistence();
        physicalBefore = diskFile("volume").len();
      }
      // The kernel begins a compaction with its periodic writeback.
      const compacted = new Promise<void>(resolve => {
        // Joins the compaction that opens the volume.
        volumeCreated = () => resolve(kernel.compactSavedDisk());
      });
      kernel.startRootfsWriteback();
      await compacted;
      kernel.stopRootfsWriteback();
      await kernel.stopSavedDisk();
      if (volumeSlots.length !== compactions + 1) throw new Error("physical growth did not start one compaction");
      const saved = kernel.rootfsReadFile("/churn");
      if (saved.length !== data.length || !saved.every(byte => byte === 117)) throw new Error("compaction lost data");
      return { physicalBefore, physicalAfter: diskFile("volume").len() };
    }
    if (action === "compact" || action.startsWith("compact-")) {
      if (boot !== null) throw new Error("live compaction requires an active volume");
      try { await kernel.compactSavedDisk(); } finally { await kernel.stopSavedDisk(); }
    }
    if (action === "seed-sealed") {
      if (boot === null) throw new Error("checkpoint requires a legacy source");
      kernel.rootfsWriteFile("/saved-before-cut", Uint8Array.of(7), 0o640);
      kernel.syncRootfsPersistence();
      legacy = await compactOverlayGeneration(boot.active, boot.files, boot.handoff, 0);
      if (legacy.slot === "legacy") throw new Error("legacy checkpoint was not activated");
    }
    if (seed) kernel.rootfsWriteFile("/saved-before-cut", Uint8Array.of(17), 0o640);
    const saved = kernel.rootfsReadFile("/saved-before-cut");
    if (saved.length !== 1 || saved[0] !== 17) throw new Error("lost the acknowledged legacy file");
    if (action === "recover-changed") {
      if (!diagnostics.some(message => message.includes("Preserved the predecessor files"))) throw new Error("unproven source was not reported");
      const preserved = await files.open("journal", false);
      if (!preserved) throw new Error("upgrade cleanup removed the changed journal");
      try {
        const last = new Uint8Array(1);
        preserved.readExactAt(preserved.len() - 1, last);
        if (last[0] !== 111) throw new Error("upgrade cleanup altered the changed journal");
      } finally { preserved.close(); }
    }
    if (action === "recover" || action === "recover-changed") kernel.rootfsWriteFile("/saved-after-cut", Uint8Array.of(83), 0o600);
    if (quotaUpgrade) {
      if (!legacy || !diagnostics.some(message => message.includes("host storage quota"))) throw new Error("upgrade quota was not reported");
      if (stagedVolume === undefined) throw new Error("quota was refused before the target opened");
      const target = await files.open(`${stagedVolume}.volume`, false);
      try { if (target?.len() !== 0) throw new Error("failed upgrade retained partial data"); }
      finally { target?.close(); }
      kernel.rootfsWriteFile("/after-deferred-upgrade", Uint8Array.of(39), 0o600);
    }
    if (action === "verify-deferred" && kernel.rootfsReadFile("/after-deferred-upgrade")[0] !== 39) {
      throw new Error("upgrade retry lost a write acknowledged after the quota refusal");
    }
    const value = seed || quotaUpgrade ? saved[0] : kernel.rootfsReadFile("/saved-after-cut")[0];
    if (action === "recover-live") kernel.rootfsWriteFile("/live-after-cut", Uint8Array.of(91), 0o600);
    const active = boot === null ? await authority() : undefined;
    if ((action === "recover" || action === "inspect-generation-power") && active?.slot === "g1") {
      // The interrupted sealed-source cleanup already removed the journal.
      // Recovery must finish the remaining independently authenticated files.
      for (const [slot, kind] of [["g0", "journal"], ["g0", "index"], ["g0", "seal"], ["g1", "retirement"]] as const) {
        const residue = await files.open(`${slot}.${kind}`, false);
        if (residue) { residue.close(); throw new Error("incomplete source retirement: " + kind); }
      }
    }
    if (action === "confirm-live" && kernel.rootfsReadFile("/live-after-cut")[0] !== 91) {
      throw new Error("live handoff lost a write acknowledged after recovery");
    }
    kernel.syncRootfsPersistence();
    return { volume: boot === null, generation: (active ?? legacy!).generation, reclaimed: reclaimed.sort(), value };
  } finally {
    for (const storage of [...open.values()]) storage.close();
  }
}

export async function exerciseLibraryJournalBootLoss(
  cut: LibraryJournalCut, boot: (action: OwnerAction) => Promise<OwnerResult>,
): Promise<void> {
  if ((await boot(`journal-${cut}`)).cut !== cut) throw new Error("worker did not reach " + cut);
  const published = cut === "first-control-flushed" || cut === "both-controls-flushed";
  // The first start makes the disk directly, so before its publication there is
  // no older generation to open, and nothing that opens in the disk's place.
  const recovered = await boot("journal-recover").catch(error => String(error));
  if (published ? typeof recovered === "string" || !recovered.volume || !recovered.journaled
    : typeof recovered !== "string" || !recovered.includes("no valid journal generation")) {
    throw new Error("incorrect Library journal authority after " + cut + ": " + JSON.stringify(recovered));
  }
  if (!(await boot("journal-init")).journaled) throw new Error("initialization retry did not mount the journal");
  for (let restart = 0; restart < 2; restart++) {
    const reopened = await boot("journal-reopen");
    if (!reopened.journaled || reopened.value !== 83) throw new Error("lost acknowledged Library journal data");
  }
}

export async function exerciseLibraryJournalCheckpointFault(
  fault: LibraryCheckpointFault, boot: (action: OwnerAction) => Promise<OwnerResult>,
): Promise<void> {
  const initial = await boot("journal-init");
  if (!initial.journaled || initial.generation === undefined) throw new Error("missing journaled generation");
  const failure = await boot(`journal-checkpoint-${fault}`);
  const recovered = await boot("journal-reopen");
  const expectedGeneration = initial.generation + (fault === "lost-acknowledgement" ? 1 : 0);
  if (failure.generation !== initial.generation || recovered.generation !== expectedGeneration
      || !recovered.journaled || recovered.value !== 97) {
    throw new Error("lost the acknowledged commit or selected the wrong generation after " + fault);
  }
  await boot("journal-checkpoint-retry");
  const retried = await boot("journal-reopen");
  if (!retried.journaled || retried.generation !== expectedGeneration + 1 || retried.value !== 97) {
    throw new Error("checkpoint retry did not publish the acknowledged commit");
  }
}

export async function exerciseOwnerLoss(
  cut: UpgradeCut, boot: (action: OwnerAction) => Promise<OwnerResult>,
  expectIndexAppendQuota = false,
): Promise<void> {
  // Cover both the bare first journal and a sealed checkpoint with a newer tail
  // on either side of the first durable KIFS activation replica.
  const seed = await boot(cut === "seal-verified" || cut === "first-control-flushed" ? "seed-sealed" : "seed");
  if (seed.volume !== false || seed.value !== 17) throw new Error("legacy seed failed");
  if (cut === "target-reset" && (await boot("quota")).volume !== false) throw new Error("quota changed the active filesystem");
  if ((await boot(cut)).cut !== cut) throw new Error("worker did not reach " + cut);
  if (cut === "first-control-flushed" && !(await boot("retire-interrupted")).retiredFirstFile) {
    throw new Error("did not interrupt retirement of the sealed predecessor");
  }
  const recovered = await boot(cut === "both-controls-flushed" ? "recover-changed" : "recover");
  const published = cut === "first-control-flushed" || cut === "both-controls-flushed";
  if (recovered.volume !== published || recovered.value !== 83) throw new Error("incorrect authority after " + cut);
  const retry = await boot("retry");
  const expected = published || cut === "target-reset" ? [] : ["volume"];
  if (cut === "seal-flushed" || cut === "seal-verified") expected.push("volume-seal");
  if (retry.volume !== true || retry.value !== 83 || retry.reclaimed?.join() !== expected.join()) {
    throw new Error("retry after " + cut + " returned " + JSON.stringify(retry));
  }
  const reopened = await boot("reopen");
  if (reopened.volume !== true || reopened.value !== 83) throw new Error("reopen failed after " + cut);
  if ((await boot(`compact-${cut}`)).cut !== cut) throw new Error("live compaction missed " + cut);
  const resumed = await boot("recover-live");
  const expectedGeneration = reopened.generation! + (published ? 1 : 0);
  if (resumed.generation !== expectedGeneration) throw new Error("incorrect live generation after " + cut);
  const compacted = await boot("compact");
  if (!published && compacted.reclaimed?.join() !== expected.join()) throw new Error("live staging leaked after " + cut);
  const confirmed = await boot("confirm-live");
  if (confirmed.generation !== expectedGeneration + 1 || confirmed.value !== 83) {
    throw new Error("compacted volume failed to reopen after " + cut);
  }
  if (cut === "target-reset") {
    await boot("verify-deferred");
    const failed = await boot("interrupt-writeback");
    if (failed.value !== 42 || (await boot("verify-writeback")).value !== 41) {
      throw new Error("interrupted buffered write failed to recover the acknowledged root");
    }
    const retried = await boot("retry-writeback");
    if (retried.value !== 42 || (await boot("verify-retried-writeback")).value !== 42) {
      throw new Error("retry lost an acknowledged sync after owner termination");
    }
    if (expectIndexAppendQuota && (failed.refusedAt !== "append" || retried.refusedAt !== "append")) {
      throw new Error("expected both quota refusals while building the final index");
    }
    console.log("KIFS sync quota recovery", { crash: failed.refusedAt, retry: retried.refusedAt });
    for (const activeCut of activeCuts) {
      if ((await boot(`active-${activeCut}`)).activeCut !== activeCut) throw new Error("missed " + activeCut);
      const reopened = await boot("read-active-boundary");
      const committed = activeCut === "first-root-flushed" || activeCut === "second-root-prefix" || activeCut === "sync-returned";
      if (reopened.value !== (committed ? 42 : 41)) {
        throw new Error(`inconsistent root after ${activeCut}: ${JSON.stringify(reopened)}`);
      }
    }
  }
  if (cut === "both-controls-flushed") {
    const { physicalBefore, physicalAfter } = await boot("churn");
    if (!physicalBefore || !physicalAfter || physicalBefore <= 32 * 1024 * 1024 || physicalAfter >= physicalBefore / 4) {
      throw new Error("unexpected physical sizes after periodic compaction: " + [physicalBefore, physicalAfter]);
    }
    const next = await boot("confirm-live");
    if (next.generation !== confirmed.generation! + 1) throw new Error("periodic handoff was not durable");
    console.log("KIFS periodic compaction", { physicalBefore, physicalAfter });
  }
}
