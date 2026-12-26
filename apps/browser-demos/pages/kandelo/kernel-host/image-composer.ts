/**
 * Read the machine that a VFS image describes, and prepare the image to boot.
 *
 * The page changes no file in the image. What a machine needs is put there by
 * the image's build, or written by its own boot services. What only the page
 * knows is given to the kernel at each boot: the program environment of init,
 * and small files in the fresh `/run`.
 *
 * WHY THIS IS NOT ON THE MAIN THREAD — composition instantiates the image
 * writer (`KandeloImageFs`), a Wasm module whose memory grows with the staged
 * tree. On WebKit only `Worker.terminate()` reclaims such memory
 * deterministically: memory the persistent main thread has merely dropped
 * waits for a garbage collection that reserved Wasm memory rarely provokes,
 * so every boot's staging memory accumulates until Safari throws
 * `Out of memory`. Running composition inside
 * a disposable worker makes the staging filesystem die with its realm, and
 * hands the main thread only plain transferable bytes or bounded chunks. A
 * computer in the Library needs none of this: its kernel mounts the image as
 * the computer's own disk, and the page reads the machine from there. (This replaced
 * the `trackTransientImageBuffer`/`settleWebKitReclaim` GC nudge, which was
 * best-effort with a deadline; terminating a realm is not.)
 *
 * This module is realm-agnostic: it touches no DOM and is imported by both
 * `image-composer-worker.ts` (to run) and `live-setup.ts` (for the pure
 * machine-resolution helpers). Keep it that way — a DOM reference here would
 * quietly force composition back onto the main thread. Anything the page
 * knows and composition needs arrives as plain data on {@link ComposeImageJob}.
 */

import { KandeloImageFs } from "../../../../../images/vfs/lib/kandelo-image-fs";
import type { StorageMemoryUsage } from "../../../../../host/src/vfs/storage-memory-budget";
import { readComposerFile } from "./composer-file";
import { OpfsImageReader, type OpfsImageIntegrity } from "../../../../../host/src/vfs/opfs-image-reader";
import { isOpfsImageIntegrity } from "../../../../../host/src/vfs/image-integrity";
import { StorageCloseLedger } from "../../../../../host/src/storage-close-ledger";
import type { ImageOwnedRuntimeLazyAssets } from "../../../lib/init/image-owned-runtime-urls";
import type { FixedPersistenceImageHandle } from "./fixed-persistence-image";
import { ensureImageWriterInstalled, loadPositionedImageWriterModuleBytes } from "../../../lib/kernel-owned-boot";
import { ensureDirRecursive } from "../../../../../images/vfs/lib/image-helpers";
import {
  KANDELO_DEMO_CONFIG_PATH,
  KANDELO_MACHINE_PROFILE_PATH,
  resolveDefaultProfileId,
  resolveDemoDisplay,
  resolveDemoIdentity,
  resolveDemoInit,
  resolveDemoRuntime,
  resolveDemoWeb,
  type DemoDisplayConfig,
  type DemoIdentityConfig,
  type DemoInitConfig,
  type DemoRuntimeConfig,
  type DemoWebConfig,
  type KandeloDemoConfig,
} from "../../../../../web-libs/kandelo-session/src/demo-config";
import { readKandeloDemoConfigFromVfs } from "../../../../../web-libs/kandelo-session/src/demo-config-vfs";
import { MAX_DINIT_SERVICE_CLOSURE, readDinitBootTargets } from "../../../../../web-libs/kandelo-session/src/dinit-boot-targets";
import {
  EXPERIMENTAL_TERMINAL_SESSION_PATH,
  MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES,
  parseExperimentalTerminalSession,
  type ExperimentalTerminalProgram,
  type ExperimentalTerminalSession,
} from "../../../../../web-libs/kandelo-session/src/experimental-terminal-session";
import {
  materializeBootInputs,
  type BootInputManifest,
} from "../../../../../web-libs/kandelo-session/src/boot-inputs";
import type { BootDescriptor } from "../../../../../web-libs/kandelo-session/src/kernel-host";
import {
  SHELL_DERIVED_IMAGE_WRITER_IO_BUDGET_BYTES,
  SHELL_DERIVED_VFS_PROFILE_MAX_BYTES,
  assertVfsImageCapacityMetadata,
  assertVfsImageFitsProfile,
  declaredVfsMaxByteLength,
} from "../../../../../web-libs/kandelo-session/src/vfs-capacity";
import { MAX_STAGED_VFS_IMAGE_BYTES } from "./opfs-source-image";
import { openOpfsFileReference, type OpfsFileReference } from "../../../../../host/src/vfs/opfs-file-reference";
import { ABI_VERSION, ERRNO } from "../../../../../host/src/generated/abi";

/**
 * Everything composition needs, reduced to plain data so the whole job
 * survives `postMessage`.
 */
export interface ComposeImageJob {
  /** Raw fetched bytes, or empty when positionedSource supplies OPFS reads. */
  imageBytes: Uint8Array;
  positionedSource?: {
    file: OpfsFileReference;
    integrity: OpfsImageIntegrity;
  };
  frozenImageBytes?: Uint8Array;
  persistentImage?: {
    name: string;
    identity: string;
    journalName?: string;
    lazyAssets?: ImageOwnedRuntimeLazyAssets;
    lazyUrlBase?: string;
  };
  /** Host filesystem budget; the image's own capacity still governs. */
  maxVfsByteLength: number;
  /** Human-readable image name for error messages. */
  imageLabel: string;
  /** Profile the caller asked for, or null for the image's default. */
  requestedProfileId: string | null;
  /** Which channel supplied `requestedProfileId`, for rejection messages. */
  requestedProfileSource: string | null;
  /** Untrusted boot descriptor; only its declared inputs are materialized. */
  descriptor: BootDescriptor;
}

export interface ComposeImageResult {
  memoryUsage?: { wasmPages: number; sourceBytes: number; frozenSourceBytes: number; returnedBytes: number; manifest?: StorageMemoryUsage };
  /** Serialized image for nonpersistent boots; persistent boots return no bytes. */
  imageBytes: Uint8Array;
  imageFile?: FixedPersistenceImageHandle;
  /** Image-declared demo config; composition fails when the image has none. */
  imageConfig: KandeloDemoConfig;
  /** The profile actually selected (requested, or the image's default). */
  profileId: string;
  terminalSession: ExperimentalTerminalSession | null;
  /**
   * The dinit readiness closure of the machine's init target (empty when the
   * machine declares no dinit target). Computed here because it is read off
   * the staged filesystem's own /etc/dinit.d tree.
   */
  requiredServices: string[];
  bootInputManifest?: BootInputManifest;
  /** Verified session files to install after the kernel mounts its fresh /run. */
  bootInputFiles?: { path: string; bytes: Uint8Array; mode: number }[];
}

/** The whole machine, read from the image it lives in, for one profile. */
export interface ImageMachine {
  profileId: string;
  identity: DemoIdentityConfig | null;
  runtime: DemoRuntimeConfig;
  init: DemoInitConfig | null;
  web: DemoWebConfig | null;
  display: DemoDisplayConfig | null;
}

/** Read the whole machine out of the image config, for one selected profile. */
export function imageMachine(
  config: KandeloDemoConfig,
  profileId: string,
): ImageMachine {
  return {
    profileId,
    identity: resolveDemoIdentity(config, profileId),
    runtime: resolveDemoRuntime(config, profileId),
    init: resolveDemoInit(config, profileId),
    web: resolveDemoWeb(config, profileId),
    display: resolveDemoDisplay(config, profileId),
  };
}

/**
 * The profile this machine booted, for guest programs that read their own
 * profile's image metadata (the game importer reads the ScummVM computer's
 * `exchange.prefer`). The image holds every profile's metadata, and nothing
 * else in the guest says which one is running. Like the boot inputs, it goes
 * into the fresh /run after the kernel mounts it; the kernel's scratch layout
 * always has /run/kandelo (docs/filesystem-layout.md).
 */
export function machineProfileFile(profileId: string): { path: string; bytes: Uint8Array; mode: number } {
  return { path: KANDELO_MACHINE_PROFILE_PATH, bytes: new TextEncoder().encode(`${profileId}\n`), mode: 0o644 };
}

/**
 * Load the image in a filesystem this realm owns, then serialize it.
 *
 * The caller aborts by terminating the realm. Persistent chunks cross to the
 * page one at a time with acknowledgement; the page owns OPFS publication.
 * That is why there is no
 * supersession check threaded through the staging steps: the staged
 * filesystem is private to this worker and dies with it, so a superseded
 * composition cannot leak partially-staged state anywhere observable. On the
 * main thread the same code needed `assertCurrent()` after every await
 * precisely because it could not rely on that.
 */
export async function composeKandeloImage(
  job: ComposeImageJob,
  tick: (message: string) => void,
  persistImage?: (
    chunks: Iterable<Uint8Array>,
    composition: Pick<ComposeImageResult, "imageConfig" | "profileId" | "terminalSession" | "requiredServices">,
    payloadLength: number,
  ) => Promise<void>,
): Promise<ComposeImageResult> {
  const sourceImage = job.frozenImageBytes ?? job.imageBytes;
  const positionedSource = job.positionedSource;
  if (positionedSource !== undefined && (
    job.persistentImage === undefined ||
    job.frozenImageBytes !== undefined ||
    sourceImage.byteLength !== 0
  )) {
    throw new Error("positioned composition requires an empty source byte buffer and one persistent output");
  }
  let vfsMetadata: ReturnType<typeof KandeloImageFs.readImageMetadata>;
  let buildFs: KandeloImageFs;
  let sourceLength: number;
  let positionedReader: OpfsImageReader | null = null;
  const sourceStorage = new StorageCloseLedger();
  let sourceFailure: { error: unknown } | undefined;
  try {
  try {
    if (positionedSource !== undefined) {
      if (!isOpfsImageIntegrity(positionedSource.integrity)) throw new Error("Positioned source integrity is invalid");
      const sourceSha256 = positionedSource.integrity.imageSha256;
      const file = await sourceStorage.run(() => openOpfsFileReference(positionedSource.file));
      positionedReader = sourceSha256 === undefined
        ? await sourceStorage.run(() => OpfsImageReader.open(file, positionedSource.integrity, sourceStorage))
        : await sourceStorage.run(() => OpfsImageReader.open(file, undefined, sourceStorage, true));
      if (positionedReader.length !== positionedSource.integrity.length) throw new Error("Positioned source length differs from its integrity");
      const moduleBytes = await loadPositionedImageWriterModuleBytes();
      buildFs = KandeloImageFs.createFromPositionedImage(
        moduleBytes,
        positionedReader.length,
        (offset, destination) => positionedReader!.readAt(offset, destination),
        undefined,
        sourceSha256,
      );
      sourceLength = positionedReader.length;
    } else {
      if (job.persistentImage !== undefined) {
        buildFs = KandeloImageFs.createPositioned(await loadPositionedImageWriterModuleBytes());
      } else {
        await ensureImageWriterInstalled();
        buildFs = KandeloImageFs.create();
      }
      buildFs.loadImage(sourceImage);
      sourceLength = sourceImage.byteLength;
    }
    // Use the same transient writer budget as the shell-derived builders.
    if (job.maxVfsByteLength === SHELL_DERIVED_VFS_PROFILE_MAX_BYTES) {
      buildFs.setIoBudgetBytes(SHELL_DERIVED_IMAGE_WRITER_IO_BUDGET_BYTES);
    }
    vfsMetadata = buildFs.getImageMetadata();
  } catch (error) {
    if ((error as { errno?: number } | null)?.errno === ERRNO.EPROTO) {
      throw new Error(
        `${job.imageLabel} was built for a different kernel ABI than this `
          + `build runs (ABI ${ABI_VERSION}). Rebuild the demo images.`,
      );
    }
    throw error;
  }
  const capacity = { byteLength: sourceLength, maxByteLength: buildFs.loadedImageCapacityBytes() };
  if (positionedSource !== undefined) {
    assertVfsImageCapacityMetadata(capacity, declaredVfsMaxByteLength(vfsMetadata), job.imageLabel);
    if (sourceLength > MAX_STAGED_VFS_IMAGE_BYTES) {
      throw new Error(`${job.imageLabel} exceeds the staged VFS image byte limit`);
    }
  } else {
    assertVfsImageFitsProfile(
      capacity,
      job.maxVfsByteLength,
      declaredVfsMaxByteLength(vfsMetadata),
      job.imageLabel,
    );
  }
  // The image is in a TRANSIENT filesystem, read and
  // written by the same module the image was BUILT with, so its SDEF section
  // (deferred/lazy entries) survives the round trip unchanged. After
  // `saveImage()` the serialized bytes are transferred out and this whole
  // realm is terminated; the kernel worker rebuilds+owns the live FS from the
  // bytes.
  //
  // Seals are verified by the load itself: `loadImage` runs
  // `seal::verify_cohorts` and unloads the image if it fails, so an
  // unverified loaded image is unrepresentable.
  if (job.frozenImageBytes === undefined) {
    buildFs.setImageCapacity(positionedSource === undefined
      ? job.maxVfsByteLength
      : Math.max(job.maxVfsByteLength, buildFs.loadedImageCapacityBytes()));
  }
  const terminalSession = readImageExperimentalTerminalSession(buildFs);
  if (terminalSession !== null) {
    assertImageTerminalProgram(buildFs, terminalSession.initial);
    if (terminalSession.afterExit !== undefined) {
      assertImageTerminalProgram(buildFs, terminalSession.afterExit);
    }
  }
  // ── The machine, read from the image it lives in ────────────────────────
  //
  // Nothing here consults an app-side table. An image with no
  // /etc/kandelo/demo.json, or a malformed one, fails the boot here with the
  // real reason: there is no fallback machine to synthesize any more.
  const imageConfig = readImageConfig(buildFs);
  if (imageConfig === null) {
    throw new Error(noMachineMessage("VFS image"));
  }
  const profileId = resolveImageProfileId(
    imageConfig,
    job.requestedProfileId,
    job.requestedProfileSource,
  );
  const machine = imageMachine(imageConfig, profileId);
  if (terminalSession === null && machine.init !== null && "shellCommand" in machine.init) {
    throw new Error(shellCommandWithoutTerminalMessage("VFS image"));
  }
  const requiredServices: string[] = [];
  if (machine.init !== null && "target" in machine.init) {
    requiredServices.push(
      ...dinitServiceClosure(buildFs, machine.init.target),
    );
  }

  // Boot inputs (e.g. a #k1= link's script) are untrusted, URL-carried
  // payloads. Materialize the whole declared set now: every input must verify
  // its byte length and sha256 before anything is staged, and a
  // materialization failure must fail the boot loudly rather than silently
  // continue without the input the link promised.
  let bootInputManifest: BootInputManifest | undefined;
  const bootInputFiles: NonNullable<ComposeImageResult["bootInputFiles"]> = [];
  if (job.descriptor.boot.inputs?.length && job.frozenImageBytes === undefined) {
    tick("materializing boot inputs...");
    bootInputManifest = await materializeBootInputs(job.descriptor, {
      resolvers: {},
      mkdir: (p) => ensureDirRecursive(buildFs, p),
      // The kernel seeds /run's directory layout from the image, but mounts
      // an empty tmpfs over its files. Return verified bytes separately so
      // live-setup installs them into that mount before launching processes.
      writeFile: (path, bytes, mode) => { bootInputFiles.push({ path, bytes, mode }); },
    });
  }

  bootInputFiles.push(machineProfileFile(profileId));

  // The image's lazy URLs are NOT rewritten here: the image keeps its
  // canonical addresses and the page hands the deployment's lazy-asset directory to the
  // kernel worker beside the image (see `imageOwnedLazyAssetDirectory`).
  tick("assembling kernel-owned VFS image...");
  // Nonpersistent boots emit plain bytes; persistent boots stream bounded
  // chunks to the page, which verifies and publishes the OPFS generation.
  // buildFs and its module memory die with this realm.
  if (job.persistentImage !== undefined) {
    if (persistImage === undefined) throw new Error("persistent image stream has no writer");
    const payloadLength = buildFs.exportContainerLength();
    await persistImage(
      buildFs.exportContainerChunks(65536),
      { imageConfig, profileId, terminalSession, requiredServices },
      payloadLength,
    );
  }
  const imageBytes = job.frozenImageBytes
    ?? (job.persistentImage === undefined ? await buildFs.saveImage() : new Uint8Array());
  return {
    imageBytes,
    memoryUsage: { wasmPages: buildFs.getMemoryPages(), sourceBytes: job.imageBytes.byteLength,
      frozenSourceBytes: job.frozenImageBytes?.byteLength ?? 0, returnedBytes: imageBytes.byteLength },
    imageConfig,
    profileId,
    terminalSession,
    requiredServices,
    bootInputManifest,
    bootInputFiles,
  };
  } catch (error) {
    sourceFailure = { error };
    throw error;
  } finally {
    try {
      await sourceStorage.beginRetirement();
      sourceStorage.closeAll();
    } catch (error) {
      throw Object.assign(new AggregateError(sourceFailure === undefined ? [error] : [sourceFailure.error, error],
        "Image source handle cleanup is unproven; retain its staged source"), { retainSource: true });
    }
  }
}

export function noMachineMessage(source: string): string {
  return `${source} has no ${KANDELO_DEMO_CONFIG_PATH}, so it does not describe`
    + " a machine. Kandelo boots what the image declares; it does not"
    + " invent a default.";
}

export function shellCommandWithoutTerminalMessage(source: string): string {
  return `${source} declares a shell command but has no ${EXPERIMENTAL_TERMINAL_SESSION_PATH}`
    + " to run it on.";
}

const TOP_LEVEL_PROFILE_ID = "";

function declaredProfileIds(config: KandeloDemoConfig): string[] {
  const profiles = config.profiles;
  return profiles !== undefined && profiles !== null && !Array.isArray(profiles)
    ? Object.keys(profiles)
    : [];
}

export function resolveImageProfileId(
  config: KandeloDemoConfig,
  requestedProfileId: string | null,
  requestedProfileSource: string | null,
): string {
  const declared = declaredProfileIds(config);
  if (requestedProfileId !== null) {
    if (declared.includes(requestedProfileId)) return requestedProfileId;
    // A profile id nobody declared is a real boundary: refusing to guess is
    // what keeps `&profile=` from silently booting a different machine.
    throw new Error(
      `${requestedProfileSource ?? "the request"} selected profile ${
        JSON.stringify(requestedProfileId)
      }, which this image's ${KANDELO_DEMO_CONFIG_PATH} does not declare`
        + ` (declared: ${declared.length > 0 ? declared.join(", ") : "none"})`,
    );
  }
  if (declared.length === 0) return TOP_LEVEL_PROFILE_ID;
  const defaultProfileId = resolveDefaultProfileId(config);
  if (defaultProfileId === null) {
    throw new Error(
      `${KANDELO_DEMO_CONFIG_PATH} declares ${declared.length} profiles but no`
        + ` defaultProfile; select one with &profile= (declared: ${
          declared.join(", ")
        })`,
    );
  }
  return defaultProfileId;
}

/**
 * The readiness service list, derived from the image's own dinit tree
 * instead of a hand-maintained copy: the transitive `depends-on` closure of
 * the target `demo.json` selected, including the target itself. A dependency
 * with no `/etc/dinit.d/<name>` file throws, naming it — a machine that can
 * never become ready is a defect, not something to wait out.
 */
function dinitServiceClosure(
  fs: KandeloImageFs,
  target: string,
): string[] {
  const seen = new Set<string>();
  const ordered: string[] = [];
  const pending = [target];
  while (pending.length > 0) {
    const name = pending.pop()!;
    if (seen.has(name)) continue;
    seen.add(name);
    ordered.push(name);
    if (seen.size > MAX_DINIT_SERVICE_CLOSURE) {
      throw new Error(
        `image dinit tree exceeds ${MAX_DINIT_SERVICE_CLOSURE} services`,
      );
    }
    for (const dependency of readDinitBootTargets(fs, name)) {
      pending.push(dependency);
    }
  }
  return ordered;
}

function readImageExperimentalTerminalSession(
  fs: KandeloImageFs,
): ExperimentalTerminalSession | null {
  let stat;
  try {
    stat = fs.lstat(EXPERIMENTAL_TERMINAL_SESSION_PATH);
  } catch (err) {
    if (isMissingVfsPath(err)) return null;
    throw err;
  }
  if ((stat.mode & 0xf000) !== 0x8000) {
    throw new Error(
      `${EXPERIMENTAL_TERMINAL_SESSION_PATH} must be a regular file`,
    );
  }
  if (stat.size > MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES) {
    throw new Error(
      `${EXPERIMENTAL_TERMINAL_SESSION_PATH} exceeds ` +
        `${MAX_EXPERIMENTAL_TERMINAL_SESSION_BYTES} bytes`,
    );
  }
  const json = new TextDecoder("utf-8", { fatal: true }).decode(
    new Uint8Array(readVfsFile(fs, EXPERIMENTAL_TERMINAL_SESSION_PATH)),
  );
  return parseExperimentalTerminalSession(json);
}

function assertImageTerminalProgram(
  fs: KandeloImageFs,
  program: ExperimentalTerminalProgram,
): void {
  let stat = null;
  try { stat = fs.stat(program.path); } catch {}
  assertTerminalProgram(program.path, stat);
}

export function assertTerminalProgram(path: string, stat: { mode: number } | null): void {
  if (stat === null) throw new Error(`VFS image terminal program is missing: ${path}`);
  if ((stat.mode & 0xf000) !== 0x8000) {
    throw new Error(`VFS image terminal program is not a regular file: ${path}`);
  }
  if ((stat.mode & 0o111) === 0) {
    throw new Error(`VFS image terminal program is not executable: ${path}`);
  }
}

function readImageConfig(fs: KandeloImageFs): KandeloDemoConfig | null {
  return readKandeloDemoConfigFromVfs(fs);
}

function isMissingVfsPath(err: unknown): boolean {
  if (typeof err === "object" && err !== null) {
    const code = (err as { code?: unknown }).code;
    if (code === -2 || code === "ENOENT") return true;
  }
  const message = err instanceof Error ? err.message : String(err);
  if (/\bENOENT\b/.test(message)) return true;
  return message.includes("No such file or directory");
}

function readVfsFile(fs: KandeloImageFs, path: string): ArrayBuffer {
  return readComposerFile(fs, path);
}
