/**
 * Read the computer that a VFS image describes, and prepare the image to boot.
 *
 * The page changes no file in the image. What a computer needs is put there by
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
 * hands the main thread only plain transferable bytes. A
 * saved computer needs none of this: its kernel mounts the image as
 * the computer's own disk, and the page reads the computer from there. (This replaced
 * the `trackTransientImageBuffer`/`settleWebKitReclaim` GC nudge, which was
 * best-effort with a deadline; terminating a realm is not.)
 *
 * This module is realm-agnostic: it touches no DOM and is imported by both
 * `image-composer-worker.ts` (to run) and `live-setup.ts` (for the pure
 * computer-resolution helpers). Keep it that way — a DOM reference here would
 * quietly force composition back onto the main thread. Anything the page
 * knows and composition needs arrives as plain data on {@link ComposeImageJob}.
 */

import { KandeloImageFs } from "../../../../../images/vfs/lib/kandelo-image-fs";
import { readComposerFile } from "./composer-file";
import { ensureImageWriterInstalled } from "../../../lib/kernel-owned-boot";
import { ensureDirRecursive } from "../../../../../images/vfs/lib/image-helpers";
import {
  KANDELO_DEMO_CONFIG_PATH,
  KANDELO_COMPUTER_PROFILE_PATH,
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
  assertVfsImageFitsProfile,
  declaredVfsMaxByteLength,
} from "../../../../../web-libs/kandelo-session/src/vfs-capacity";
import { ABI_VERSION, ERRNO } from "../../../../../host/src/generated/abi";

/**
 * Everything composition needs, reduced to plain data so the whole job
 * survives `postMessage`.
 */
export interface ComposeImageJob {
  /** Raw fetched bytes. */
  imageBytes: Uint8Array;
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
  /** The serialized image. */
  imageBytes: Uint8Array;
  /** Image-declared demo config; composition fails when the image has none. */
  imageConfig: KandeloDemoConfig;
  /** The profile actually selected (requested, or the image's default). */
  profileId: string;
  terminalSession: ExperimentalTerminalSession | null;
  /**
   * The dinit readiness closure of the computer's init target (empty when the
   * computer declares no dinit target). Computed here because it is read off
   * the staged filesystem's own /etc/dinit.d tree.
   */
  requiredServices: string[];
  bootInputManifest?: BootInputManifest;
  /** Verified session files to install after the kernel mounts its fresh /run. */
  bootInputFiles?: { path: string; bytes: Uint8Array; mode: number }[];
}

/** The whole computer, read from the image it lives in, for one profile. */
export interface ImageComputer {
  profileId: string;
  identity: DemoIdentityConfig | null;
  runtime: DemoRuntimeConfig;
  init: DemoInitConfig | null;
  web: DemoWebConfig | null;
  display: DemoDisplayConfig | null;
}

/** Read the whole computer out of the image config, for one selected profile. */
export function imageComputer(
  config: KandeloDemoConfig,
  profileId: string,
): ImageComputer {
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
 * The profile this computer booted, for guest programs that read their own
 * profile's image metadata (the game importer reads the ScummVM computer's
 * `exchange.prefer`). The image holds every profile's metadata, and nothing
 * else in the guest says which one is running. Like the boot inputs, it goes
 * into the fresh /run after the kernel mounts it; the kernel's scratch layout
 * always has /run/kandelo (docs/filesystem-layout.md).
 */
export function computerProfileFile(profileId: string): { path: string; bytes: Uint8Array; mode: number } {
  return { path: KANDELO_COMPUTER_PROFILE_PATH, bytes: new TextEncoder().encode(`${profileId}\n`), mode: 0o644 };
}

/**
 * Load the image in a filesystem this realm owns, then serialize it.
 *
 * The caller aborts by terminating the realm. That is why there is no
 * supersession check threaded through the staging steps: the staged
 * filesystem is private to this worker and dies with it, so a superseded
 * composition cannot leak partially-staged state anywhere observable. On the
 * main thread the same code needed `assertCurrent()` after every await
 * precisely because it could not rely on that.
 */
export async function composeKandeloImage(
  job: ComposeImageJob,
  tick: (message: string) => void,
): Promise<ComposeImageResult> {
  let vfsMetadata: ReturnType<typeof KandeloImageFs.readImageMetadata>;
  let buildFs: KandeloImageFs;
  try {
    await ensureImageWriterInstalled();
    buildFs = KandeloImageFs.create();
    buildFs.loadImage(job.imageBytes);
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
  assertVfsImageFitsProfile(
    { byteLength: job.imageBytes.byteLength, maxByteLength: buildFs.loadedImageCapacityBytes() },
    job.maxVfsByteLength,
    declaredVfsMaxByteLength(vfsMetadata),
    job.imageLabel,
  );
  // The image is in a TRANSIENT filesystem, read and
  // written by the same module the image was BUILT with, so its deferred
  // (lazy) entries survive the round trip unchanged. After
  // `saveImage()` the serialized bytes are transferred out and this whole
  // realm is terminated; the kernel worker rebuilds+owns the live FS from the
  // bytes.
  //
  // Seals are verified by the load itself: `loadImage` runs
  // `seal::verify_cohorts` and unloads the image if it fails, so an
  // unverified loaded image is unrepresentable.
  buildFs.setImageCapacity(job.maxVfsByteLength);
  const terminalSession = readImageExperimentalTerminalSession(buildFs);
  if (terminalSession !== null) {
    assertImageTerminalProgram(buildFs, terminalSession.initial);
    if (terminalSession.afterExit !== undefined) {
      assertImageTerminalProgram(buildFs, terminalSession.afterExit);
    }
  }
  // ── The computer, read from the image it lives in ────────────────────────
  //
  // Nothing here consults an app-side table. An image with no
  // /etc/kandelo/demo.json, or a malformed one, fails the boot here with the
  // real reason: there is no fallback computer to synthesize any more.
  const imageConfig = readImageConfig(buildFs);
  if (imageConfig === null) {
    throw new Error(noComputerMessage("VFS image"));
  }
  const profileId = resolveImageProfileId(
    imageConfig,
    job.requestedProfileId,
    job.requestedProfileSource,
  );
  const computer = imageComputer(imageConfig, profileId);
  if (terminalSession === null && computer.init !== null && "shellCommand" in computer.init) {
    throw new Error(shellCommandWithoutTerminalMessage("VFS image"));
  }
  const requiredServices: string[] = [];
  if (computer.init !== null && "target" in computer.init) {
    requiredServices.push(
      ...dinitServiceClosure(buildFs, computer.init.target),
    );
  }

  // Boot inputs (e.g. a #k1= link's script) are untrusted, URL-carried
  // payloads. Materialize the whole declared set now: every input must verify
  // its byte length and sha256 before anything is staged, and a
  // materialization failure must fail the boot loudly rather than silently
  // continue without the input the link promised.
  let bootInputManifest: BootInputManifest | undefined;
  const bootInputFiles: NonNullable<ComposeImageResult["bootInputFiles"]> = [];
  if (job.descriptor.boot.inputs?.length) {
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

  bootInputFiles.push(computerProfileFile(profileId));

  // The image's lazy URLs are NOT rewritten here: the image keeps its
  // canonical addresses and the page hands the deployment's lazy-asset directory to the
  // kernel worker beside the image (see `imageOwnedLazyAssetDirectory`).
  tick("assembling kernel-owned VFS image...");
  // buildFs and its module memory die with this realm.
  const imageBytes = await buildFs.saveImage();
  return {
    imageBytes,
    imageConfig,
    profileId,
    terminalSession,
    requiredServices,
    bootInputManifest,
    bootInputFiles,
  };
}

export function noComputerMessage(source: string): string {
  return `${source} has no ${KANDELO_DEMO_CONFIG_PATH}, so it does not describe`
    + " a computer. Kandelo boots what the image declares; it does not"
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
    // what keeps `&profile=` from silently booting a different computer.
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
 * with no `/etc/dinit.d/<name>` file throws, naming it — a computer that can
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
