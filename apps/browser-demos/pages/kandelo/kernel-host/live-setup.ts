import { linuxRunAssets } from "./linux-run-assets";
import { BUILTIN_DISTROS } from "../../../../../host/src/linux/engine";
import { waitForHttpPreview } from "../../../lib/init/http-preview-readiness";
import { WebPreviewConnection } from "./web-preview-connection";
import { BrowserComputerStore, readBrowserComputerLocalImage } from "../../../../../web-libs/kandelo-session/src/browser-computer-store";
import { sha256 } from "@noble/hashes/sha2.js";
import { openReferenceFiles } from "./reference-files";
import type { ComputerLibrarySnapshot, ComputerRetention, StoredComputer } from "../../../../../web-libs/kandelo-session/src/computer-library";
import { type ComputerLazyAddresses, DEFAULT_COMPUTER_RETENTION, filesystemProfileId, isLocalVfsImage, JOURNALED_OPFS_IMAGE_STORAGE_FORMAT, LOCAL_VFS_IMAGE_REF } from "../../../../../web-libs/kandelo-session/src/computer-library";
import { browserComputerIdForStorageName, browserComputerStorageName, browserPersistenceDirectory } from "../../../../../host/src/browser-computer-storage";
import { observePreviewRequest } from "../panes/preview-progress";
import { demoAssetFetchUrl } from "./configured-assets";
import { ensurePersistentProfileAssets } from "./persistent-profile-assets";
import { runImageActivityCommand } from "./image-activity-command";
import { createServiceControls } from "./service-controls";
import { imageActivity, imageActivityPresentation } from "../../../../../web-libs/kandelo-session/src/image-activities";
import { applyMachineProgramAfterExit, assertMachineServed, constructMachineKernel, limitMemoryGroup, machineMemoryGroup } from "../../../../../web-libs/kandelo-session/src/machine-display";
// The deployment's GPU executor (Rust GPU slice 6 ruling H5). A build that
// cannot supply it fails, so a kgpu display machine's request is granted
// whenever this app runs; the URL is the deployment's, never an image's.
import gpuExecutorUrl from "@kandelo-gpu-executor32-wasm?url";
import { isDiskImageFilename, stripDiskImageExtension } from "../../../../../web-libs/kandelo-session/src/disk-image-name";
// Builds a LiveKernelHost over a real BrowserKernel for the Kandelo page.

import { BrowserKernel, PreparedKernelWorkers } from "@host/browser-kernel-host";
import { formatErrorSummary, formatHostErrorDiagnostic } from "@host/host-diagnostic";
import { isNoValidOverlayGenerationError, isUnfinishedDiskError } from "@host/vfs/overlay-generation-selection";
import { setWebMcpSession, type WebMcpIdentity } from "../webmcp/runtime";
import { releaseBytes } from "@host/program-bytes";
import { detectRuntimeMemoryProfile } from "@host/runtime-memory-profile";
import { ABSOLUTE_POINTER_EXTENT } from "@host/input/input-source";
import { composeImageInWorker } from "./image-composer-client";
import { logEachStepOnce } from "./boot-log";
import { persistentImageProgress, type PersistentImageProgress } from "./persistent-image-progress";
import { imageMachine, machineProfileFile, resolveImageProfileId, type ComposeImageResult, type ImageMachine } from "./image-composer";
import {
  acquireFixedPersistenceRuntimeLease,
  assertFixedPersistenceBootAllowed,
  loadFixedPersistenceImageHandle,
  loadPreviousFixedPersistenceImageHandle,
  markFixedPersistenceJournalInitialized,
  promoteFixedPersistenceRecovery,
  type FixedPersistenceImageHandle,
} from "./fixed-persistence-image";
import {
  assertPersistentImageBootMetadata,
  persistentImageServices,
  readDiskDemoConfig,
  readDiskMachine,
} from "./persistent-image-boot-metadata";
import { hasDiskFiles, recordedLazyAddresses, removeUnfinishedDisk } from "./saved-disk";
import { startFromDisk } from "./start-from-disk";
import { UnconfirmedPersistentKernelQuiescence, UnconfirmedPersistentBridgeQuiescence } from "./persistent-kernel-lifecycle";
import { UnconfirmedPersistentWebBridgeOwnership } from "../../../lib/init/service-worker-bridge";
import {
  initialDestroyProgress,
  subscribeDestroyProgress,
} from "./machine-progress";
import {
  CUSTOM_VFS_PROFILE_MAX_BYTES,
  MAIN_SHELL_VFS_PROFILE_MAX_BYTES,
  SHELL_DERIVED_VFS_PROFILE_MAX_BYTES,
} from "../../../../../web-libs/kandelo-session/src/vfs-capacity";
import {
  experimentalTerminalSessionPolicy,
} from "../../../../../web-libs/kandelo-session/src/experimental-terminal-session";
import { ensureServiceWorkerReady } from "../../../lib/init/service-worker-bridge";
import { setupServiceWorkerFetchBridge } from "../../../lib/init/sw-bridge-fetch";
import {
  imageOwnedLazyAssetDirectory,
  type ImageOwnedRuntimeLazyAssets,
} from "../../../lib/init/image-owned-runtime-urls";
import { BrowserInputSource } from "../../../../../host/src/input/browser-input-source";
import {
  CopyOutFailure,
  startHostClipboardCopyOut,
} from "../../../../../host/src/input/clipboard-copy-out";
import { demoSurfaceCaptureGate } from "../../../../../host/src/input/demo-surface-gate";
import {
  resolveBrowserCorsProxyConfig,
} from "../../../lib/browser-cors-proxy";
import { ABI_VERSION } from "../../../../../host/src/generated/abi";
import {
  KMS_PRIMARY_CRTC,
  LiveKernelHost,
  type BootDescriptor,
  type BootInput,
  type BootJsonValue,
  type BootParameters,
  type DemoPresentation,
  type GalleryItem,
  type ImageDecompressionProgress,
} from "../../../../../web-libs/kandelo-session/src/kernel-host";
import { encodeBootDescriptor, validateBootDescriptor } from "../../../../../web-libs/kandelo-session/src/boot-descriptor";
import { webPreviewForMachineChromeMessage } from "../../../../../web-libs/kandelo-session/src/machine-chrome-message";
import { resolveInitArgv } from "../../../../../web-libs/kandelo-session/src/init-boot-identity";
import {
  genericDemoPresentation,
  resolveDemoDockActions,
  resolveDemoGuide,
  resolveDemoIdentity,
  KANDELO_DEMO_CONFIG_PATH,
  resolveDefaultProfileId,
  resolveDemoAssets,
  resolveDemoExchange,
  resolveDemoInit,
  resolveDemoPresentation,
  validateKandeloDemoConfig,
  type DemoInitConfig,
  type DemoWebConfig,
  type DemoRuntimeConfig,
  type KandeloDemoConfig,
} from "../../../../../web-libs/kandelo-session/src/demo-config";
import {
  parseGalleryRoster,
  resolveEntryAvailability,
  type EntryAvailability,
  type RosterEntry,
} from "../../../../../web-libs/kandelo-session/src/gallery-roster";
import {
  descriptorWithVfsImageUrl,
  computerUrl,
  galleryItemUrl,
  demoIdFromVfsImageUrl,
  matchTrustedVfsSourceId,
  normalizeVfsImageUrl,
  titleFromVfsImageUrl,
  vfsImageUrlFromDescriptor,
} from "../url-state";
import { TRACKED_DEMO_CONFIG_BY_PRODUCT } from "./tracked-demo-configs";
import galleryRosterSource from "../gallery-roster.json?raw";
import {
  candidateEvidenceBootDescriptor,
  candidateEvidenceKernelInitOptions,
  candidateEvidenceLiveDemoId,
  createProtectedCandidatePagesVfsPlacement,
  installProtectedCandidatePagesActivation,
  fetchProtectedCandidateVfs,
  PROTECTED_BROWSER_EVIDENCE_MAX_PROCESS_MEMORY_BYTES,
  readInjectedProtectedBrowserEvidence,
  type InjectedProtectedCandidateVfsV1,
  type ProtectedCandidatePagesVfsPlacement,
} from "./candidate-evidence-vfs";
import {
  optionalDemoVfsIsBuilt,
  resolveOptionalDemoVfsUrl,
  type OptionalDemoVfsImage,
} from "./optional-demo-vfs";
import {
  createPagesVfsProductLoader,
  type PagesVfsProductEntry,
} from "./pages-vfs-product-loader";
import { readStreamedBody } from "../../../../../web-libs/kandelo-session/src/sized-download";
import { MAX_STAGED_VFS_IMAGE_BYTES, stageRawVfsSourceImage, type StagedSourceImage } from "./opfs-source-image";
import {
  deploymentScopeFromServiceWorkerUrl,
} from "../../../../../web-libs/kandelo-session/src/deployment-scope";
import { createCoiReloadSessionState } from "./coi-reload-session-state";
import { CrossOriginIsolationError, ServiceWorkerSetupError } from "../../../../../web-libs/kandelo-session/src/browser-setup-diagnosis";
import { DinitBootStatusTracker } from "./dinit-boot-status";
import {
  countUsage,
  discardBeforeIsolationReload,
  noteBootImage,
  noteBootStage,
  noteComputerCreated,
  noteComputerOpened,
  recordComputerDeleted,
  recordComputerKept,
  recordIsolationReload,
  recordLibraryLoaded,
  trackBoots,
} from "../app/usage-events";

import kernelWasmUrl from "@kernel-wasm?url";
// @ts-expect-error Vite owns this virtual module (vite/dev-partial-image.ts).
import partialImageModule from "virtual:kandelo-partial-image";
import {
  CANONICAL_SHELL_IMAGE_URL as shellVfsUrl,
  CANONICAL_SHELL_REL_PATHS,
} from "./canonical-shell-image";
// @ts-expect-error Vite owns this virtual module in both canonical and normal mode.
import canonicalPagesVfsProducts from "virtual:kandelo-pages-vfs-products";

const CANONICAL_PAGES_VFS_PRODUCTS = canonicalPagesVfsProducts as
  | readonly PagesVfsProductEntry[]
  | null;
const CANONICAL_PAGES_VFS_LOADER = CANONICAL_PAGES_VFS_PRODUCTS === null
  ? undefined
  : createPagesVfsProductLoader(
    CANONICAL_PAGES_VFS_PRODUCTS,
    (url, init) => fetch(url, init),
    { prefetchEager: false },
  );

/**
 * The worktree's partial image (`./run.sh partial <image> <pkg>...`), when
 * one is built and this is the dev server: a machine composed from the rootfs
 * base plus a few named packages, listed as its own gallery entry. Never
 * present in a production build. See vite/dev-partial-image.ts.
 */
export const PARTIAL_IMAGE = partialImageModule as {
  imageUrl: string;
  legacyImageUrl: string;
  manifest: {
    image: string;
    productId: string;
    sha256: string;
    packages: string[];
    activities: string[];
    excludedActivities: Array<{ profile: string; missing: string[] }>;
  };
  demoConfig: unknown;
} | null;


const OPTIONAL_BINARY_URLS = {
  ...import.meta.glob("../../../../../local-binaries/programs/wasm32/web-stack-vfs.kandelo-disk", { query: "?url", import: "default" }),
  ...import.meta.glob("../../../../../binaries/programs/wasm32/web-stack-vfs.kandelo-disk", { query: "?url", import: "default" }),
  ...import.meta.glob("../../../../../local-binaries/programs/wasm32/wordpress-family-vfs.kandelo-disk", { query: "?url", import: "default" }),
  ...import.meta.glob("../../../../../binaries/programs/wasm32/wordpress-family-vfs.kandelo-disk", { query: "?url", import: "default" }),

  ...import.meta.glob(
    "../../../../../local-binaries/programs/wasm32/fbtest.wasm",
    {
      query: "?url",
      import: "default",
    },
  ),
  ...import.meta.glob("../../../../../binaries/programs/wasm32/fbtest.wasm", {
    query: "?url",
    import: "default",
  }),
} as Record<string, () => Promise<string>>;

async function optionalBinaryUrl(
  relPaths: string[],
  label: string,
): Promise<string> {
  for (const relPath of relPaths) {
    const loader = (OPTIONAL_BINARY_URLS as Record<string, () => Promise<string>>)[relPath];
    if (loader) return loader();
  }
  throw new Error(
    `${label} is not built. Run: ./run.sh build programs, ` +
      `or for package-owned binaries: ` +
      `cargo xtask build-deps resolve <package>`,
  );
}

const HTTP_PORT = 8080;
/** Longest a boot whose presentation shows the KMS pane waits for that
 *  pane's size. The pane normally reports within a frame of the kernel
 *  attaching. */
const KMS_DISPLAY_SIZE_WAIT_MS = 5_000;
const ROOT_UID = 0;
const ROOT_GID = 0;
const ROOT_HOME = "/root";
const DEMO_UID = 1000;
const DEMO_GID = 1000;
const DEMO_USER = "maker";
const DEMO_HOME = "/home/maker";

/**
 * The accounts the host can name by construction: uid 0, and the `maker`
 * demo account every Kandelo image is built with
 * (`configureDemoLogin`, host/src/demo-login-image.ts, and `ensureDemoHomes`
 * below). For any OTHER uid an image declares, the host states no
 * HOME/USER/LOGNAME rather than inventing one — it does not know that
 * account's home, and guessing would put a wrong path in pid 1's
 * environment. Such an image owns that part of its environment through its
 * own profile scripts.
 */
const KNOWN_PID1_ACCOUNTS = new Map<number, { user: string; home: string }>([
  [ROOT_UID, { user: "root", home: ROOT_HOME }],
  [DEMO_UID, { user: DEMO_USER, home: DEMO_HOME }],
]);

// pid 1's environment, as HOST POLICY rather than machine identity.
//
// A machine booted through `init.target` gets its real per-service
// environment from the image's own dinit env-file
// (`/etc/dinit.d/env`, see images/vfs/scripts/dinit-image-helpers.ts), so
// dinit itself needs nothing from the host. A machine booted through
// `init.program` runs that program as pid 1 before any service manager
// (the image families start the `/sbin/kandelo-init` shell script, which
// then runs dinit), so nothing inside the image would otherwise establish the
// POSIX baseline every program expects. The host supplies that baseline
// uniformly, for every direct-program machine, never per machine id — and it
// is deliberately identical to the image-owned dinit baseline so the two
// shapes agree. The account part follows the uid the IMAGE declared, because
// `init.program` machines no longer all run as root.
function pid1BaselineEnv(uid: number): string[] {
  const account = KNOWN_PID1_ACCOUNTS.get(uid);
  return [
    ...(account === undefined ? [] : [
      `HOME=${account.home}`,
      `USER=${account.user}`,
      `LOGNAME=${account.user}`,
    ]),
    "TMPDIR=/tmp",
    "TERM=xterm-256color",
    "PATH=/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin",
    "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
    "SSL_CERT_DIR=/etc/ssl/certs",
  ];
}

// The account an agent driving this page acts as: the same `maker` account
// the terminal logs into, with the baseline a non-interactive shell needs.
function agentIdentity(): WebMcpIdentity {
  return { uid: DEMO_UID, gid: DEMO_GID, env: pid1BaselineEnv(DEMO_UID) };
}

/**
 * What every machine's init learns about this device at each boot. It is not
 * on the disk: a saved computer can be opened again under another memory
 * profile. The images' service files read it (docs/browser-support.md), and a
 * machine that does not use it is not affected.
 *
 * KANDELO_PREFORK_WORKERS: how many processes a service that starts them all
 * at once (php-fpm with `pm = static`) can have. Each one reserves an address
 * space, and a device that cannot supply them all loses the whole service.
 */
function hostSuppliedInitEnv(): string[] {
  return [`KANDELO_PREFORK_WORKERS=${HOST_MEMORY_PROFILE.preforkServiceProcesses}`];
}

/**
 * The single launcher that turns an image-declared dinit TARGET into a
 * command. `demo.json` names which target to bring up; composing the
 * `dinit --container` invocation is the host's job, and it is one constant
 * shared by every dinit machine rather than an argv copied per machine.
 */
function dinitContainerArgv(target: string): string[] {
  return ["/sbin/dinit", "--container", "-p", "/run/kandelo-services/dinitctl", target];
}

class BootSuperseded extends Error {
  constructor() {
    super("boot superseded");
  }
}

type PersistenceLease = Awaited<ReturnType<typeof acquireFixedPersistenceRuntimeLease>>;

class RetryPreviousPersistenceGeneration extends Error {
  constructor(readonly previous: FixedPersistenceImageHandle) {
    super("retrying the prior persistent image generation");
  }
}

type PagesVfsProductId =
  | "platform-rootfs"
  | "browser-main-shell"
  | "browser-web-stack"
  | "browser-wordpress-family"
  | "browser-wordpress"
  | "browser-lamp";

/** Every product the gallery can list, i.e. every one except the kernel's
 *  own platform rootfs. */
type GalleryProductId = Exclude<PagesVfsProductId, "platform-rootfs">;

/**
 * Where a product's VFS bytes come from in THIS deployment.
 *
 * This is artifact plumbing, not machine identity: it maps a product id to
 * the bytes on disk (or the Pages activation that serves them) and says
 * nothing about what machine those bytes contain. Everything a machine IS
 * comes from its own `/etc/kandelo/demo.json`.
 */
type VfsProductSource =
  | { kind: "url"; productId: GalleryProductId; url: string }
  | {
    kind: "optional-demo";
    image: OptionalDemoVfsImage;
    productId: GalleryProductId;
  }
  | {
    kind: "optional-binary";
    label: string;
    productId: GalleryProductId;
    relPaths: string[];
  };

const VFS_PRODUCTS: Record<GalleryProductId, VfsProductSource> = {
  "browser-web-stack": {
    kind: "optional-binary", label: "web-stack-vfs.kandelo-disk", productId: "browser-web-stack",
    relPaths: ["../../../../../local-binaries/programs/wasm32/web-stack-vfs.kandelo-disk", "../../../../../binaries/programs/wasm32/web-stack-vfs.kandelo-disk"],
  },
  "browser-wordpress-family": {
    kind: "optional-binary", label: "wordpress-family-vfs.kandelo-disk", productId: "browser-wordpress-family",
    relPaths: ["../../../../../local-binaries/programs/wasm32/wordpress-family-vfs.kandelo-disk", "../../../../../binaries/programs/wasm32/wordpress-family-vfs.kandelo-disk"],
  },
  "browser-main-shell": shellVfsUrl === null
    ? {
      kind: "optional-binary",
      label: "shell.kandelo-disk",
      productId: "browser-main-shell",
      relPaths: CANONICAL_SHELL_REL_PATHS,
    }
    : {
      kind: "url",
      productId: "browser-main-shell",
      url: shellVfsUrl,
    },
  "browser-wordpress": {
    kind: "optional-demo",
    image: "wordpress",
    productId: "browser-wordpress",
  },
  "browser-lamp": {
    kind: "optional-demo",
    image: "lamp",
    productId: "browser-lamp",
  },
};

/**
 * HOST POLICY for how large a product's live filesystem may grow. An image
 * asks for nothing here; the host decides, so an untrusted `?vfs=` image
 * cannot declare its own ceiling. The base shell image carries the full
 * utility set, so it gets the larger allowance; everything derived from it
 * gets the shell-derived allowance; anything the host does not recognise
 * gets the custom-image allowance.
 */
function maxVfsByteLengthForProduct(
  productId: GalleryProductId | null,
): number {
  if (productId === null) return CUSTOM_VFS_PROFILE_MAX_BYTES;
  return productId === "browser-main-shell"
    ? MAIN_SHELL_VFS_PROFILE_MAX_BYTES
    : SHELL_DERIVED_VFS_PROFILE_MAX_BYTES;
}

/**
 * HOST POLICY ceilings clamped over `runtime.requests` in `demo.json`. The
 * image REQUESTS; the host decides. `demo-config.ts` already rejects values
 * above its own parse-time ceiling; these are the narrower runtime limits
 * this deployment is willing to hand out.
 */
const HOST_MAX_WORKERS = 24;
const HOST_MAX_MEMORY_PAGES = 16384;
const HOST_DEFAULT_WORKERS = 4;
const HOST_DEFAULT_DESCRIPTOR_MEMORY_PAGES = 2048;

function clampRequest(
  requested: number | undefined,
  ceiling: number,
): number | undefined {
  return requested === undefined ? undefined : Math.min(requested, ceiling);
}

/**
 * The curated gallery roster. Membership only: every displayed byte comes
 * from the named product's own tracked/baked `demo.json`, never from here,
 * and an image cannot put itself on this list.
 */
const GALLERY_ROSTER = parseGalleryRoster(galleryRosterSource);

function galleryProductSource(productId: string): VfsProductSource | undefined {
  return Object.hasOwn(VFS_PRODUCTS, productId)
    ? VFS_PRODUCTS[productId as GalleryProductId]
    : undefined;
}


/**
 * Everything the host knows about the machine it is ABOUT to boot, before
 * that machine's image has been read.
 *
 * Deliberately almost empty: which image, which profile of it was asked for,
 * and the host policy that applies to those bytes. What the machine IS — its
 * init, features, resource requests, panes, guide, readiness probe — comes
 * out of the image's own `/etc/kandelo/demo.json` inside `bootProfile`, and
 * from nowhere else.
 */
interface LiveProfile {
  /**
   * The profile id the caller asked for, or `null` to boot the image's own
   * declared `defaultProfile`. An id here that the image does not declare is
   * a LOUD failure, never a silent fall back to the default.
   */
  requestedProfileId: string | null;
  /** Which channel supplied `requestedProfileId`, so a rejection can name
   *  the thing the caller should fix. */
  requestedProfileSource:
    | "&profile="
    | "the boot descriptor"
    | null;
  /** Resolved product id when the image is one this deployment ships. */
  productId: GalleryProductId | null;
  vfsUrl: string;
  localImageComputerId?: string;
  vfsSource?: VfsProductSource;
  candidateEvidence?: InjectedProtectedCandidateVfsV1;
  candidateVfsPlacement?: ProtectedCandidatePagesVfsPlacement;
  descriptor: BootDescriptor;
  maxVfsByteLength: number;
  /** App-level dev toggle (`?fb=test`). Explicitly NOT part of demo.json. */
  framebufferTest: boolean;
}

/**
 * The machine, as the image itself declares it. Every field here was read
 * out of the booting image's `/etc/kandelo/demo.json`.
 */
/** How the host launches the machine's pid 1. */
interface InitLaunch {
  argv: string[];
  cwd: string;
  uid: number;
  gid: number;
  env: string[];
}

interface WebReadinessState {
  controller: AbortController;
  ready: boolean;
  probing: boolean;
  failed: boolean;
}

// The public URL segment for a booted machine's web surface:
// <base>/computer/<name>/. Machines are "computers" in the product vocabulary;
// the per-machine <name> is minted by the service worker at bridge handshake.
// APP_PREFIX here is only the pre-mint placeholder (used by error states that
// never mount the iframe); live web previews use the minted /computer/<name>/.
const APP_PREFIX = import.meta.env.BASE_URL + "computer/";
const APP_PATH = import.meta.env.BASE_URL + "computer";
const PROTO = window.location.protocol === "https:" ? "https" : "http";
const SW_URL = import.meta.env.BASE_URL + "service-worker.js";
const SW_SCOPE = deploymentScopeFromServiceWorkerUrl(
  new URL(SW_URL, window.location.href).href,
  window.location.href,
);
const BROWSER_CORS_PROXY = resolveBrowserCorsProxyConfig({
  configuredUrl: import.meta.env.VITE_CORS_PROXY_URL,
  development: import.meta.env.DEV,
  baseUrl: import.meta.env.BASE_URL,
  pageUrl: window.location.href,
});
const COI_RELOAD_SESSION_STATE = createCoiReloadSessionState(
  SW_SCOPE,
  sessionStorage,
);
/**
 * Read the `?memoryProfile=` dev override from the page URL. Passed through to
 * `BrowserKernel` (which otherwise auto-detects) and used for app-side sizing
 * below, so one query parameter drives the whole machine's memory posture —
 * e.g. `?memoryProfile=constrained` reproduces the iOS budget on a desktop.
 * An unknown id fails loudly in `detectRuntimeMemoryProfile`.
 */
function memoryProfileOverride(): string | undefined {
  return new URLSearchParams(location.search).get("memoryProfile") ?? undefined;
}

const HOST_MEMORY_PROFILE = detectRuntimeMemoryProfile(
  typeof navigator === "undefined"
    ? {}
    : {
      userAgent: navigator.userAgent,
      maxTouchPoints: navigator.maxTouchPoints,
    },
  memoryProfileOverride(),
);

// fbtest is spawned directly by path+bytes (see spawnLazy below), not
// through the login/bash path that sources /etc/profile.d, so it still
// needs an explicit env from the caller. Every other shell and service
// identity now comes entirely from the image: the base shell's own
// /etc/profile.d/00-kandelo-shell.sh and its siblings (see
// shell-lazy-archives.ts) cover the interactive shells; dinit's
// per-service env-file covers the service demos.
const FBTEST_ENV: string[] = [
  `HOME=${DEMO_HOME}`,
  "TMPDIR=/tmp",
  "TERM=xterm-256color",
  "LANG=en_US.UTF-8",
  "PATH=/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin",
  `USER=${DEMO_USER}`,
  `LOGNAME=${DEMO_USER}`,
  "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
  "SSL_CERT_DIR=/etc/ssl/certs",
];

export type FbDemo = "none" | "test";

export interface CreateLiveHostOptions {
  managedComputers?: boolean;
  computerId?: string | null;
  experimentalPersistenceName?: string | null;
  experimentalPersistenceMode?: "fixed" | "resizable";
  /** Prepare the image, then wait for explicit Join and open consent. */
  deferActivityLaunch?: boolean;
  /**
   * `&profile=<id>` — which machine inside the image to boot. The app knows
   * no profile names; an id the image does not declare is a loud boot error,
   * never a silent fall back to the image's default.
   */
  profile?: string | null;
  vfsUrl?: string | null;
  fb?: FbDemo;
  /** Boot inputs from a #k1= boot link (e.g. a script input). */
  inputs?: BootInput[] | null;
  /** Boot parameters from a #k1= boot link (e.g. `{ runScript: "script" }`). */
  parameters?: BootParameters | null;
  /**
   * True when the decoded #k1= link carried the removed top-level `script`
   * field from before boot inputs were folded in. The decoder tolerates
   * unknown fields, so such a link still boots, but its script is silently
   * unmaterialized — this flag drives a visible dmesg warning so that
   * silence isn't mistaken for the script having run.
   */
  legacyScriptIgnored?: boolean;
}

export async function createLiveHost(
  opts: CreateLiveHostOptions = {},
): Promise<LiveKernelHost> {
  const initialLease = opts.computerId
    ? await acquireFixedPersistenceRuntimeLease(browserComputerStorageName(opts.computerId))
    : null;
  try { return await createLiveHostWithLease(opts, initialLease); }
  catch (error) { await initialLease?.(); throw error; }
}

async function createLiveHostWithLease(
  opts: CreateLiveHostOptions,
  initialLease: Awaited<ReturnType<typeof acquireFixedPersistenceRuntimeLease>> | null,
): Promise<LiveKernelHost> {
  let currentKernel: BrowserKernel | null = null;
  let currentPersistenceLease: Awaited<ReturnType<typeof acquireFixedPersistenceRuntimeLease>> | null = null;
  let currentProfile: LiveProfile | null = null;
  let currentRequestedDescriptor: BootDescriptor | null = null;
  let persistenceShutdownFailure: string | null = null;
  let bootInFlight: Promise<void> = Promise.resolve();
  let bootSeq = 0;
  const persistenceName = opts.experimentalPersistenceName ?? undefined;
  const persistenceMode = opts.experimentalPersistenceMode ?? "fixed";
  if (persistenceName === undefined && persistenceMode !== "fixed") {
    throw new Error("resizable persistence requires a computer name");
  }
  let serviceWorkerReady: Promise<ServiceWorker> | null = null;
  // Catalog resolution below fetches the authenticated group manifest before
  // startBoot runs. It must wait for an updating worker to retire its old cache.
  await requireServiceWorker();
  const candidateEvidence = readInjectedProtectedBrowserEvidence(
    window.__KANDELO_ABI_STAGING_BROWSER_EVIDENCE__,
  );
  const candidateVfsPlacement = candidateEvidence === undefined
    ? undefined
    : createProtectedCandidatePagesVfsPlacement(
      candidateEvidence.vfs,
      async (source, onProgress) => {
        if (source.pagesLoad === "lazy" && source.optionalImage !== undefined) {
          const resolved = await resolveOptionalDemoVfsUrl(
            source.optionalImage,
            undefined,
            source,
          );
          if (resolved !== source.url) {
            throw new Error("candidate Pages VFS resolver changed its protected URL");
          }
        }
        return fetchProtectedCandidateVfs(source, fetch, onProgress);
      },
    );
  const protectedProfile = candidateEvidence === undefined
    ? undefined
    : profileForCandidateEvidence(candidateEvidence, candidateVfsPlacement!);
  const computerStore = opts.managedComputers && protectedProfile === undefined ? new BrowserComputerStore() : null;
  if (opts.computerId && computerStore === null) throw new Error("Computer library is unavailable for this boot");
  if (computerStore !== null) await computerStore.cleanup(Date.now(), opts.computerId);
  let currentComputer = opts.computerId ? await computerStore!.read(opts.computerId) : null;
  if (currentComputer !== null) noteComputerOpened(currentComputer);
  let librarySnapshot: ComputerLibrarySnapshot = { current: currentComputer, computers: [], issues: [], storageProtected: false };
  const libraryListeners = new Set<() => void>();
  let storageProtectionRequest: Promise<void> | null = null;
  const localGalleryItems = protectedProfile === undefined
    ? liveGalleryItems()
    : [];

  let initialDescriptor = currentComputer?.descriptor ?? protectedProfile?.descriptor ??
    await descriptorForBootQuery(opts.vfsUrl, opts.profile);
  if (opts.inputs || opts.parameters) {
    if (protectedProfile !== undefined) {
      // Protected candidate boots pin their descriptor byte-for-byte;
      // silently dropping the link's boot inputs would misrepresent the link.
      throw new Error(
        "protected browser candidate boots do not accept boot-link scripts",
      );
    }
    initialDescriptor = {
      ...initialDescriptor,
      boot: {
        ...initialDescriptor.boot,
        ...(opts.inputs ? { inputs: opts.inputs } : {}),
        ...(opts.parameters ? { parameters: opts.parameters } : {}),
      },
    };
  }
  if (computerStore !== null && currentComputer === null && !initialDescriptor.boot.inputs?.length
    && initialDescriptor.boot.parameters?.runScript === undefined) {
    currentComputer = await computerStore.create(initialDescriptor, DEFAULT_COMPUTER_RETENTION, opts.profile ?? null);
    noteComputerCreated("page_load", currentComputer);
  }
  if (currentComputer !== null) window.history.replaceState(null, "", computerUrl(currentComputer.id));
  let host: LiveKernelHost;
  let protectedBoot: Promise<void> | undefined;
  const activateProtectedProfile = (): Promise<void> => {
    if (protectedProfile === undefined || candidateVfsPlacement === undefined) {
      return Promise.reject(new Error("protected candidate profile is unavailable"));
    }
    protectedBoot ??= (async () => {
      await candidateVfsPlacement.activate();
      await startBoot(host, protectedProfile, protectedProfile.descriptor);
    })();
    return protectedBoot;
  };
  host = new LiveKernelHost({
    status: "booting",
    descriptor: initialDescriptor,
    galleryItems: localGalleryItems,
    applyBootDescriptor: async (desc, h) => {
      if (protectedProfile !== undefined) {
        assertProtectedCandidateDescriptor(desc, protectedProfile.descriptor);
        await activateProtectedProfile();
        return;
      }
      if (computerStore !== null && !desc.boot.inputs?.length && desc.boot.parameters?.runScript === undefined) {
        if (currentComputer !== null && JSON.stringify(desc) === JSON.stringify(h.getBootDescriptor())) {
          await startBoot(h, profileForDescriptor(currentComputer.descriptor, "none", currentComputer.profileId, currentComputer.id), currentComputer.descriptor);
        } else {
          await createComputer(desc);
        }
        return;
      }
      // A descriptor applied in place (gallery launch, pasted link) carries
      // its own profile. The page's `&profile=` belongs to the machine the
      // visitor ARRIVED on and must not follow them onto a different image.
      await startBoot(h, profileForDescriptor(desc, "none", null), desc, false, false, null);
    },
  });
  // Before the first boot starts, so its status and progress are all observed.
  trackBoots(host);

  async function refreshLibrary(): Promise<void> {
    if (computerStore === null) return;
    const cleanupIssues = await computerStore.cleanup(Date.now(), currentComputer?.id);
    const computers = await computerStore.list();
    const storageProtected = await navigator.storage.persisted?.().catch(() => false) ?? false;
    if (currentComputer !== null) currentComputer = computers.find(computer => computer.id === currentComputer!.id) ?? currentComputer;
    librarySnapshot = { current: currentComputer, computers, issues: [...computerStore.issues, ...cleanupIssues], storageProtected };
    for (const listener of libraryListeners) listener();
  }

  /** The page's record of a computer that was made before each one had a disk of its own. */
  async function olderImage(computer: StoredComputer): Promise<FixedPersistenceImageHandle | null> {
    const profile = await bindVfsProduct(profileForDescriptor(computer.descriptor, "none", computer.profileId, computer.id));
    const identity = persistenceIdentity(profile, computer.descriptor, "resizable", filesystemProfileId(computer));
    return loadFixedPersistenceImageHandle(browserComputerStorageName(computer.id), identity);
  }

  /**
   * Read a computer's `demo.json` from its own disk. The computer that runs
   * has its disk open. For any other one, a kernel opens the disk for as long
   * as this takes; no program runs on it. The caller holds the computer's lease.
   */
  async function savedDemoConfig(computer: StoredComputer, lease: PersistenceLease | null): Promise<KandeloDemoConfig> {
    const older = await olderImage(computer);
    if (older !== null) return older.composition.imageConfig;
    const name = browserComputerStorageName(computer.id);
    const unfinished = async () => new Error(await computerStore!.filesystemInitialized(computer.id)
      ? "Saved filesystem is missing; this computer's boot options cannot be read"
      : "This computer has not finished its first start. Open it first.");
    const read = async (kernel: BrowserKernel) => {
      const config = await readDiskDemoConfig(kernel);
      if (config === null) throw new Error(`This computer's disk has no ${KANDELO_DEMO_CONFIG_PATH}`);
      return config;
    };
    if (lease === null && currentKernel !== null) return read(currentKernel);
    if (!await hasDiskFiles(name)) throw await unfinished();
    const kernel = new BrowserKernel({ memoryProfile: memoryProfileOverride(), corsProxy: BROWSER_CORS_PROXY, maxWorkers: 1 });
    try {
      const kernelWasm = await fetch(kernelWasmUrl).then(failOn("kernel.wasm")).then(response => response.arrayBuffer());
      await startFromDisk(kernel, { name, kernelWasm, persistenceComputerLease: lease ?? undefined });
      return await read(kernel);
    } catch (error) {
      throw isUnfinishedDiskError(error) ? await unfinished() : error;
    } finally {
      await kernel.destroy();
      if (kernel.hasUnconfirmedKernelQuiescence()) {
        persistenceShutdownFailure = "The kernel that read a computer's disk did not stop. Reload before starting a saved computer.";
      }
    }
  }

  async function updateBootProfile(
    computer: StoredComputer, lease: PersistenceLease | null, profileId?: string,
  ): Promise<StoredComputer> {
    if (profileId === undefined || profileId === computer.profileId) return computer;
    resolveImageProfileId(await savedDemoConfig(computer, lease), profileId, "Boot options");
    return computerStore!.update(computer.id, { profileId });
  }

  async function activateComputer(computer: StoredComputer, profileId?: string, requireFilesystem = true): Promise<void> {
    const name = browserComputerStorageName(computer.id);
    const lease = currentPersistenceLease?.computerName === name ? null : await acquireFixedPersistenceRuntimeLease(name);
    let transferred = false;
    try {
      computer = await computerStore!.read(computer.id);
      // Say so while the running computer still runs. What the files hold is
      // the kernel's to judge, once it opens them.
      if (requireFilesystem && await computerStore!.filesystemInitialized(computer.id) && !await hasDiskFiles(name)) {
        throw new Error("Saved filesystem is missing; cannot open this computer");
      }
      computer = await updateBootProfile(computer, lease, profileId);
      const profile = profileForDescriptor(computer.descriptor, "none", computer.profileId, computer.id);
      transferred = true;
      await startBoot(host, profile, computer.descriptor, false, false, computer, lease);
    } finally {
      if (!transferred) await lease?.();
    }
    if (host.getStatus() === "error" || currentComputer?.id !== computer.id) {
      throw new Error(host.dmesgHistory().at(-1)?.msg ?? "Computer could not be opened");
    }
  }

  async function createComputer(descriptor: BootDescriptor, retention: ComputerRetention = DEFAULT_COMPUTER_RETENTION, title?: string): Promise<void> {
    if (computerStore === null) throw new Error("Computer library is unavailable");
    const computer = await computerStore.create(descriptor, retention, descriptor.id, title);
    noteComputerCreated("library", computer);
    if (retention === "saved") requestStorageProtection();
    await activateComputer(computer, undefined, false);
  }

  function requestStorageProtection(): void {
    if (storageProtectionRequest !== null || !navigator.storage.persist) return;
    storageProtectionRequest = navigator.storage.persist().then(async () => { await refreshLibrary(); })
      .catch(() => {}).finally(() => { storageProtectionRequest = null; });
  }

  if (computerStore !== null) {
    host.computers = {
      getSnapshot: () => librarySnapshot,
      subscribe: listener => { libraryListeners.add(listener); return () => { libraryListeners.delete(listener); }; },
      refresh: refreshLibrary,
      create: createComputer,
      importImage: async source => {
        let descriptor: BootDescriptor;
        let file: File | undefined;
        if (typeof source === "string") {
          let url: URL | undefined;
          try { url = new URL(source.trim()); } catch {}
          if (!url || (url.protocol !== "https:" && url.protocol !== "http:") || url.username || url.password) {
            throw new Error("Enter a complete HTTP or HTTPS image URL without embedded credentials.");
          }
          descriptor = provisionalDescriptor(url.href);
        } else {
          file = source;
          if (!isDiskImageFilename(file.name)) throw new Error("Choose a .kandelo-disk, .vfs, or .vfs.zst file");
          if (file.size === 0) throw new Error("The disk image file is empty");
          if (file.size > MAX_STAGED_VFS_IMAGE_BYTES) throw new Error("The disk image exceeds Kandelo’s size limit");
          const title = stripDiskImageExtension(file.name).trim() || "Local disk image";
          descriptor = { ...provisionalDescriptor(LOCAL_VFS_IMAGE_REF), title };
        }
        const title = descriptor.title.slice(0, 120).trim() || "Disk image";
        const computer = await computerStore.create({ ...descriptor, title }, DEFAULT_COMPUTER_RETENTION, null, title, file);
        noteComputerCreated("import", computer);
        await activateComputer(computer, undefined, false);
      },
      open: async (id, profileId) => {
        const computer = await computerStore.read(id);
        noteComputerOpened(computer);
        await activateComputer(computer, profileId);
      },
      bootProfiles: async id => {
        const name = browserComputerStorageName(id);
        const lease = currentPersistenceLease?.computerName === name ? null : await acquireFixedPersistenceRuntimeLease(name);
        try {
          const computer = await computerStore.read(id);
          const config = await savedDemoConfig(computer, lease);
          const selected = computer.profileId ?? resolveDefaultProfileId(config);
          return Object.keys(config.profiles ?? {}).map(id => {
            const identity = resolveDemoIdentity(config, id);
            return { id, title: identity?.title ?? id, summary: identity?.summary ?? "", selected: id === selected };
          });
        } finally { await lease?.(); }
      },
      saveBootProfile: async (id, profileId) => {
        const name = browserComputerStorageName(id);
        const lease = currentPersistenceLease?.computerName === name ? null : await acquireFixedPersistenceRuntimeLease(name);
        try {
          await updateBootProfile(await computerStore.read(id), lease, profileId);
          await refreshLibrary();
        } finally { await lease?.(); }
      },
      keep: async id => {
        const computer = await computerStore.read(id);
        await computerStore.update(id, { retention: "saved" });
        recordComputerKept(computer, currentComputer);
        await refreshLibrary();
        requestStorageProtection();
      },
      rename: async (id, title) => { await computerStore.update(id, { title }); await refreshLibrary(); },
      remove: async id => {
        if (id === currentComputer?.id) throw new Error("Open another computer before deleting this one");
        const computer = await computerStore.read(id);
        await computerStore.remove(id);
        recordComputerDeleted(computer);
        await refreshLibrary();
      },
    };
    await refreshLibrary();
    recordLibraryLoaded(librarySnapshot);
  }

  function requireServiceWorker(
    tick?: (msg: string) => void,
  ): Promise<ServiceWorker> {
    if (!serviceWorkerReady) {
      tick?.("preparing service worker...");
      serviceWorkerReady = ensureServiceWorkerReady(SW_URL, SW_SCOPE)
        .then(async (controller): Promise<ServiceWorker> => {
          if (window.crossOriginIsolated) {
            if (COI_RELOAD_SESSION_STATE.wasAttempted()) recordIsolationReload("recovered");
            COI_RELOAD_SESSION_STATE.clear();
            return controller;
          }

          if (COI_RELOAD_SESSION_STATE.wasAttempted()) {
            recordIsolationReload("failed");
            COI_RELOAD_SESSION_STATE.clear();
            throw new CrossOriginIsolationError(
              "Kandelo could not enable cross-origin isolation after the service worker became active. " +
                "Reload the page; if this persists, clear site data for this site and check whether a browser extension is blocking service workers or COOP/COEP headers.",
            );
          }

          COI_RELOAD_SESSION_STATE.markAttempted();
          discardBeforeIsolationReload();
          tick?.(
            "service worker active; reloading to enable cross-origin isolation...",
          );
          window.location.reload();
          return new Promise<never>((_, reject) => {
            window.setTimeout(() => {
              reject(
                new Error(
                  "Kandelo requested a reload to enable cross-origin isolation, but the page did not unload.",
                ),
              );
            }, 5_000);
          });
        })
        .catch((err) => {
          serviceWorkerReady = null;
          // Mark the stage so the setup screen diagnoses service-worker and
          // storage causes; the browser's own error stays as the cause.
          throw err instanceof ServiceWorkerSetupError ? err : new ServiceWorkerSetupError(err);
        });
    }
    const ready = serviceWorkerReady;
    if (!ready) {
      throw new Error(
        "Kandelo service worker readiness promise was not initialized.",
      );
    }
    return ready;
  }

  if (protectedProfile === undefined) {
    void startBoot(
      host,
      profileForDescriptor(initialDescriptor, opts.fb, currentComputer === null ? opts.profile ?? null : currentComputer.profileId, currentComputer?.id),
      initialDescriptor,
      opts.legacyScriptIgnored ?? false,
      opts.deferActivityLaunch ?? false,
      currentComputer,
      initialLease,
    );
  } else if (candidateVfsPlacement!.pagesLoad === null) {
    void activateProtectedProfile();
  } else {
    installProtectedCandidatePagesActivation(
      window,
      candidateVfsPlacement!,
      activateProtectedProfile,
    );
  }
  return host;

  /**
   * A computer made from the partial image keeps its saved filesystem across
   * reloads, but not across rebuilds: the image it was copied from is gone.
   * Discard it (the caller holds the computer's runtime lease) and say so,
   * rather than boot the new build on top of the old one.
   */
  async function resetComputerForPartialRebuild(
    h: LiveKernelHost,
    computer: StoredComputer,
    bootStartedAt: number,
  ): Promise<StoredComputer> {
    const sha256 = PARTIAL_IMAGE!.manifest.sha256;
    if (computer.partialImageSha256 === sha256) return computer;
    // A disk can be there before the computer has started.
    const started = await computerStore!.filesystemInitialized(computer.id);
    await computerStore!.resetFilesystem(computer.id);
    if (started) {
      h.pushDmesg({
        t: bootElapsedMs(bootStartedAt),
        level: "warn",
        facility: "kandelo",
        msg: "the partial image was rebuilt (./run.sh partial); this computer's saved state was reset",
      });
    }
    return computerStore!.update(computer.id, { partialImageSha256: sha256 });
  }

  async function startBoot(
    h: LiveKernelHost,
    profile: LiveProfile,
    descriptor: BootDescriptor,
    legacyScriptIgnored = false,
    deferActivityLaunch = false,
    computer: StoredComputer | null = currentComputer,
    incomingLease: Awaited<ReturnType<typeof acquireFixedPersistenceRuntimeLease>> | null = null,
  ): Promise<void> {
    const persistenceName = computer === null ? opts.experimentalPersistenceName ?? undefined : browserComputerStorageName(computer.id);
    const persistenceMode = computer === null ? opts.experimentalPersistenceMode ?? "fixed" : "resizable";
    const seq = ++bootSeq;
    const bootStartedAt = performance.now();
    const precedingBoot = bootInFlight;
    let completeBoot!: () => void;
    bootInFlight = new Promise<void>((resolve) => { completeBoot = resolve; });
    let preparedLease = incomingLease;
    try {
      if (persistenceName !== undefined || computerStore !== null) {
        await precedingBoot;
        if (seq !== bootSeq) return;
        if (persistenceShutdownFailure !== null) {
          showBootError(h, descriptor, new Error(persistenceShutdownFailure), bootStartedAt);
          return;
        }
      }
      const previousKernel = currentKernel;
      const previousLease = currentPersistenceLease;
      if (persistenceName !== undefined) {
        preparedLease ??= previousLease?.computerName === persistenceName
          ? previousLease
          : await acquireFixedPersistenceRuntimeLease(persistenceName);
      }
      if (seq !== bootSeq) {
        if (preparedLease === previousLease) preparedLease = null;
        return;
      }
      if (computerStore !== null) h.setStatus("booting");
      // The descriptor still names the OUTGOING machine here: setDescriptor for
      // the incoming one runs inside bootProfile, after this teardown.
      const outgoingTitle = h.getBootDescriptor().title;
      currentKernel = null;
      currentPersistenceLease = null;
      // WHY: detach while this activation still owns the previous generation.
      // If we await teardown first, a newer boot can attach its kernel and this
      // superseded activation would detach that newer generation on resume.
      setWebMcpSession(h, null);
      h.detachKernel();
      if (previousKernel) {
        // No reclamation nudge needed after destroy: the previous machine's
        // workers are terminated inside destroy(), and this boot path leaves no
        // main-thread SharedArrayBuffer behind — image composition runs in a
        // disposable worker whose buffer dies with its realm.
        h.setMachineProgress(initialDestroyProgress(outgoingTitle));
        const offDestroyProgress = subscribeDestroyProgress(
          previousKernel,
          outgoingTitle,
          () => seq === bootSeq,
          (progress) => h.setMachineProgress(progress),
        );
        try {
          await previousKernel.destroy().catch(() => {});
        } finally {
          offDestroyProgress();
        }
        if (previousLease !== null && previousKernel.hasUnconfirmedKernelQuiescence()) {
          currentKernel = previousKernel;
          currentPersistenceLease = previousLease;
          if (preparedLease === previousLease) preparedLease = null;
          if (seq === bootSeq) {
            showBootError(h, descriptor, new UnconfirmedPersistentKernelQuiescence(previousKernel), bootStartedAt);
          }
          return;
        }
        const shutdownFailure = previousKernel.getPersistenceShutdownFailure();
        if (previousLease !== null && shutdownFailure !== null) {
          persistenceShutdownFailure = `Persistent computer shutdown could not synchronize writes: ${shutdownFailure}. Reload before starting this computer again.`;
        }
      }
      if (previousLease !== preparedLease) await previousLease?.();
      if (persistenceShutdownFailure !== null) {
        if (seq === bootSeq) {
          showBootError(h, descriptor, new Error(persistenceShutdownFailure), bootStartedAt);
        }
        return;
      }

      let persistenceLease = preparedLease;
      preparedLease = null;
      let openedMetadataWarning: string | null = null;
      try {
        if (computerStore !== null) {
          currentComputer = computer;
          librarySnapshot = { ...librarySnapshot, current: computer };
          for (const listener of libraryListeners) listener();
          let nextUrl: string;
          if (computer !== null) nextUrl = computerUrl(computer.id);
          else {
            const url = new URL(galleryItemUrl({ id: descriptor.id, vfsImageUrl: profile.vfsUrl || undefined }));
            if (profile.requestedProfileId === null) url.searchParams.delete("profile");
            url.hash = (await encodeBootDescriptor(descriptor)).fragment;
            nextUrl = url.href;
          }
          if (nextUrl !== window.location.href) window.history.pushState(null, "", nextUrl);
        }
        if (persistenceName !== undefined) {
          if (persistenceLease === null) throw new Error("Persistent computer has no runtime lease");
          if (computer !== null) {
            computer = await computerStore!.read(computer.id);
            try { computer = await computerStore!.update(computer.id, { opened: true }); }
            catch (error) { openedMetadataWarning = `Computer opened, but its last-opened timestamp could not be saved: ${String(error)}`; }
          }
          if (seq !== bootSeq) throw new BootSuperseded();
        }
        if (computer !== null && isPartialImageUrl(profile.vfsUrl || vfsImageUrlFromDescriptor(descriptor))) {
          computer = await resetComputerForPartialRebuild(h, computer, bootStartedAt);
        }
        const requireExistingFilesystem = computer !== null && await computerStore!.filesystemInitialized(computer.id);
        const managedComputerId = computer?.id;
        const boot = async (preferred?: FixedPersistenceImageHandle, repeatInstall = false) => {
          const resources: BootResources = { workers: new PreparedKernelWorkers() };
          try { return await bootWith(resources, preferred, repeatInstall); }
          finally {
            resources.workers.dispose();
            // Usually the kernel is gone or has the disk. If its worker still
            // has the file open, this fails and a later download's sweep of
            // old sources removes it.
            await resources.newDiskSource?.remove().catch(() => {});
          }
        };
        const bootWith = (resources: BootResources, preferred: FixedPersistenceImageHandle | undefined, repeatInstall: boolean) => bootProfile(
          h, profile, descriptor, bootStartedAt, () => seq === bootSeq,
          requireServiceWorker, resources, legacyScriptIgnored,
          persistenceName, persistenceMode, persistenceLease ?? undefined, preferred, deferActivityLaunch,
          requireExistingFilesystem, managedComputerId === undefined ? undefined : () => computerStore!.markFilesystemInitialized(managedComputerId),
          computer === null ? undefined : filesystemProfileId(computer),
          computer?.referenceImageIdentity,
          managedComputerId === undefined ? undefined : async (referenceImageIdentity, lazyAddresses) => {
            await computerStore!.update(managedComputerId, { referenceImageIdentity, lazyAddresses });
          },
          computer?.lazyAddresses,
          repeatInstall,
        );
        let booted: Awaited<ReturnType<typeof boot>>;
        try {
          booted = await boot();
        } catch (error) {
          if (seq !== bootSeq) throw error;
          if (error instanceof RetryPreviousPersistenceGeneration) booted = await boot(error.previous);
          else if (error instanceof RepeatDiskInstall) booted = await boot(undefined, true);
          else throw error;
        }
        if (seq !== bootSeq) {
          await booted.kernel.destroy().catch(() => {});
          if (persistenceName !== undefined && booted.kernel.hasUnconfirmedKernelQuiescence()) {
            currentKernel = booted.kernel;
            currentPersistenceLease = persistenceLease;
            persistenceLease = null;
          }
          return;
        }
        currentKernel = booted.kernel;
        currentPersistenceLease = persistenceLease;
        currentProfile = profile;
        currentRequestedDescriptor = descriptor;
        currentComputer = computer;
        persistenceLease = null;
        if (openedMetadataWarning !== null) h.pushDmesg({ t: bootElapsedMs(bootStartedAt), level: "warn", facility: "kandelo", msg: openedMetadataWarning });
        if (computer !== null) {
          try {
            await refreshLibrary();
          } catch (error) {
            const message = `Filesystem is running, but computer library metadata could not be updated: ${String(error)}`;
            h.pushDmesg({ t: bootElapsedMs(bootStartedAt), level: "warn", facility: "kandelo", msg: message });
            librarySnapshot = { ...librarySnapshot, current: currentComputer, issues: [...librarySnapshot.issues, { id: computer.id, message }] };
            for (const listener of libraryListeners) listener();
          }
        }
      } catch (err) {
        // A failed or superseded composition frees its own staging filesystem:
        // the composer worker is terminated on every non-success path, which is
        // WebKit's deterministic reclamation. Nothing to nudge here.
        if (err instanceof UnconfirmedPersistentKernelQuiescence) {
          if (err instanceof UnconfirmedPersistentBridgeQuiescence) persistenceShutdownFailure = err.message;
          currentKernel = err.kernel;
          currentPersistenceLease = persistenceLease;
          persistenceLease = null;
        }
        if (err instanceof BootSuperseded || seq !== bootSeq) return;
        if (!(err instanceof UnconfirmedPersistentKernelQuiescence)) currentKernel = null;
        setWebMcpSession(h, null);
        h.detachKernel();
        showBootError(h, descriptor, err, bootStartedAt);
      } finally {
        await persistenceLease?.();
      }
    } catch (error) {
      if (error instanceof BootSuperseded || seq !== bootSeq) return;
      if (currentKernel !== null) throw error;
      showBootError(h, descriptor, error, bootStartedAt);
    } finally {
      try { await preparedLease?.(); }
      finally { completeBoot(); }
    }
  }

}

function assertProtectedCandidateDescriptor(
  actual: BootDescriptor,
  expected: BootDescriptor,
): void {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(
      "protected browser candidate evidence cannot switch boot descriptors",
    );
  }
}

function showBootError(
  host: LiveKernelHost,
  descriptor: BootDescriptor,
  err: unknown,
  bootStartedAt: number,
): void {
  console.error(`Failed to boot ${descriptor.title || descriptor.id}`, err);
  host.setMachineProgress(null);
  // The boot log is what users copy into reports: keep names, causes and stack.
  const message = formatHostErrorDiagnostic(err);
  host.clearDmesg();
  host.setWebPreview(null);
  host.setDemoGuide(null);
  host.imageActivities = undefined;
  host.setDescriptor(descriptor);
  host.setPresentation({
    bootPrimary: "syslog",
    runningPrimary: ["syslog"],
    terminalAccess: "drawer",
    internalsAccess: "drawer",
  });
  host.pushDmesg({
    t: bootElapsedMs(bootStartedAt),
    level: "err",
    facility: "kandelo",
    msg: `Failed to boot ${descriptor.title || descriptor.id}`,
  });
  host.pushDmesg({
    t: bootElapsedMs(bootStartedAt),
    level: "err",
    facility: "kandelo",
    msg: message,
  });
  host.setStatus("error");
}

function bootElapsedMs(bootStartedAt: number): number {
  return Math.max(0, performance.now() - bootStartedAt);
}

/**
 * The boot descriptor for the requested URL, BEFORE the image has been read.
 *
 * Almost nothing here is machine identity: a first boot descriptor can only
 * describe which image to fetch and which profile of it was asked for. Title,
 * packages, features, argv, and caps are placeholders that `bootProfile`
 * replaces the moment the image's own `/etc/kandelo/demo.json` has been
 * parsed. That order is deliberate — the gallery's aggregate of tracked
 * sources never feeds the boot path, so the listing and the machine cannot
 * disagree about what runs.
 */
async function descriptorForBootQuery(
  vfsUrl: string | null | undefined,
  profileId: string | null | undefined,
): Promise<BootDescriptor> {
  const normalizedVfsUrl = normalizeVfsImageUrl(vfsUrl)
    ?? await defaultVfsImageUrl();
  const base = provisionalDescriptor(normalizedVfsUrl);
  const selected = nonEmptyId(profileId);
  return descriptorWithVfsImageUrl(base, normalizedVfsUrl, {
    id: selected ?? demoIdFromVfsImageUrl(normalizedVfsUrl),
    title: titleFromVfsImageUrl(normalizedVfsUrl),
    packages: [],
  });
}

/**
 * With no `?vfs=` at all, boot the first machine on the curated roster. The
 * app picks a ROSTER POSITION, not a machine: what that entry is comes from
 * its product's own image. The roster's first entry's declared profile
 * (`shell`) matches the shell image's own `defaultProfile`, so no profile id
 * needs to travel with this URL — the image's own declared default resolves
 * it identically to `&profile=` naming it explicitly.
 */
async function defaultVfsImageUrl(): Promise<string> {
  // A worktree that built only its partial image boots that by default,
  // rather than failing on a canonical shell it never built.
  if (shellVfsUrl === null && PARTIAL_IMAGE !== null) {
    return new URL(PARTIAL_IMAGE.imageUrl, location.href).href;
  }
  const entry = GALLERY_ROSTER.entries[0];
  const source = galleryProductSource(entry.product);
  if (source === undefined) {
    throw new Error(
      `gallery roster's first entry names unknown product ${
        JSON.stringify(entry.product)
      }`,
    );
  }
  return await resolveVfsProductUrl(source);
}

/**
 * A descriptor shaped enough to satisfy `validateBootDescriptor` before any
 * image bytes exist. `boot.argv` must be non-empty there, so this carries the
 * default interactive login session every Kandelo image can run; `bootProfile`
 * overwrites the whole boot block with the image's declared init as soon as
 * `/etc/kandelo/demo.json` is parsed.
 */
function provisionalDescriptor(vfsImageUrl: string): BootDescriptor {
  return {
    version: 1,
    id: demoIdFromVfsImageUrl(vfsImageUrl),
    title: titleFromVfsImageUrl(vfsImageUrl),
    base: `kandelo:shell@abi${ABI_VERSION}`,
    runtime: {
      arch: "wasm32",
      kernel: "kernel@local",
      memoryPages: HOST_DEFAULT_DESCRIPTOR_MEMORY_PAGES,
      features: ["shared-array-buffer", "pty"],
      time: "real",
    },
    packages: [],
    mounts: [
      { path: "/", source: "image", ref: vfsImageUrl, readonly: false },
      { path: "/tmp", source: "scratch", ephemeral: true },
    ],
    boot: {
      argv: ["bash", "-l", "-i"],
      cwd: DEMO_HOME,
      env: {},
      uid: DEMO_UID,
      gid: DEMO_GID,
    },
    caps: { network: false },
  };
}

function profileForDescriptor(
  desc: BootDescriptor,
  fb: FbDemo | undefined,
  queryProfileId: string | null,
  computerId?: string,
): LiveProfile {
  const vfsUrl = vfsImageUrlFromDescriptor(desc) ?? "";
  const localImage = isLocalVfsImage(desc);
  if (localImage && computerId === undefined) throw new Error("A local disk image must be opened from a file on this device");
  // A descriptor applied in place carries its profile as its id. Ignore the
  // id when it is only the placeholder `descriptorForBootQuery` derived from
  // the image FILENAME — that is not a profile anybody asked for, and
  // treating it as one would fail a bare `?vfs=` boot that should have used
  // the image's declared default.
  const descriptorProfileId = localImage || vfsUrl && desc.id === demoIdFromVfsImageUrl(vfsUrl)
    ? null
    : nonEmptyId(desc.id);
  const requestedProfileId = queryProfileId ?? descriptorProfileId;
  return {
    requestedProfileId,
    requestedProfileSource: queryProfileId !== null
      ? "&profile="
      : descriptorProfileId !== null
      ? "the boot descriptor"
      : null,
    // Which product (if any) these bytes are is resolved asynchronously in
    // `bootProfile`, because matching a URL to a product may have to activate
    // a Pages product to learn its URL. Until then the host assumes the
    // widest, least trusting policy.
    productId: null,
    maxVfsByteLength: CUSTOM_VFS_PROFILE_MAX_BYTES,
    vfsUrl,
    localImageComputerId: localImage ? computerId : undefined,
    descriptor: desc,
    framebufferTest: fb === "test",
  };
}

/**
 * Bind the image URL to a product this deployment ships, when it is one, and
 * apply that product's host policy.
 *
 * A third-party `?vfs=` URL simply has no product: it travels the SAME code
 * path under the custom-image policy, and its machine still comes entirely
 * from its own `demo.json`. There is no separate "custom VFS" profile any
 * more — that asymmetry is what this work removes.
 */
async function bindVfsProduct(profile: LiveProfile): Promise<LiveProfile> {
  if (profile.candidateEvidence !== undefined || profile.localImageComputerId !== undefined) return profile;
  // A descriptor that names no image (an older pasted link that carried only
  // a script) gets the same image a bare page load gets: the roster's first
  // entry. That is the app choosing a DEFAULT MACHINE, which it is allowed to
  // do — not inventing one, which it is not.
  profile = profile.vfsUrl
    ? profile
    : { ...profile, vfsUrl: await defaultVfsImageUrl() };
  // Fast path for a product whose URL is statically known (the base shell
  // image). The asynchronous match has to resolve EVERY product to compare
  // URLs, and under a Pages deployment resolving a product activates it —
  // i.e. fetches and verifies its image. Answering the common case without
  // that avoids pulling six images the visitor did not ask for.
  const productId = eagerProductIdForVfsUrl(profile.vfsUrl)
    ?? await matchTrustedVfsProductId(profile.vfsUrl);
  return {
    ...profile,
    productId,
    ...(productId === null ? {} : { vfsSource: VFS_PRODUCTS[productId] }),
    maxVfsByteLength: maxVfsByteLengthForProduct(productId),
  };
}

function nonEmptyId(value: string | null | undefined): string | null {
  const trimmed = value?.trim();
  return trimmed ? trimmed : null;
}

function profileForCandidateEvidence(
  evidence: InjectedProtectedCandidateVfsV1,
  placement: ProtectedCandidatePagesVfsPlacement,
): LiveProfile {
  // The allow-list here is a protected-path boundary, not a machine table:
  // it decides which evidence profiles the live Kandelo page will host at
  // all. The machine itself still comes from the candidate image.
  const profileId = candidateEvidenceLiveDemoId(evidence.vfs.profile);
  const productId = Object.hasOwn(VFS_PRODUCTS, evidence.vfs.productId)
    ? (evidence.vfs.productId as GalleryProductId)
    : null;
  const descriptor = candidateEvidenceBootDescriptor(
    provisionalDescriptor(evidence.vfs.url),
    evidence,
  );
  return {
    requestedProfileId: profileId,
    requestedProfileSource: null,
    productId,
    vfsUrl: evidence.vfs.url,
    vfsSource: undefined,
    descriptor,
    maxVfsByteLength: maxVfsByteLengthForProduct(productId),
    candidateEvidence: evidence,
    candidateVfsPlacement: placement,
    framebufferTest: false,
  };
}


/**
 * An image may put its whole machine at the top level with no `profiles`
 * block at all. The resolvers already fall back to the top level for an
 * unknown profile id, so this sentinel selects exactly that.
 */


/**
 * Turn the image's declared `init` into the pid-1 launch, or `null` when the
 * machine declares no pid 1 of its own.
 *
 * `demo.json` SELECTS (which dinit target, or which program in the image);
 * the host composes the launcher and supplies pid 1's baseline environment as
 * policy. No shape lets anything outside the image name what runs.
 *
 * `{ shellCommand }` has no pid-1 launch by construction: it is a command for
 * the machine's ordinary login session, so the image's default init stands.
 */
function initLaunchForMachine(init: DemoInitConfig): InitLaunch | null {
  if ("shellCommand" in init) return null;
  if ("target" in init) {
    return {
      argv: dinitContainerArgv(init.target),
      cwd: ROOT_HOME,
      uid: ROOT_UID,
      gid: ROOT_GID,
      // dinit's services read the image's own /etc/dinit.d/env, so the only
      // thing the host adds is what no baked artifact can know.
      env: hostSuppliedInitEnv(),
    };
  }
  return {
    argv: [init.program, ...init.args],
    cwd: init.cwd ?? ROOT_HOME,
    // The privilege pid 1 runs with is the IMAGE'S declaration, not a host
    // default: `init.program` requires uid/gid precisely so no machine gets
    // root by omission.
    uid: init.uid,
    gid: init.gid,
    env: [...pid1BaselineEnv(init.uid), ...hostSuppliedInitEnv()],
  };
}

/** The command an image asked its login shell to run, if it asked for one. */
function shellCommandForMachine(init: DemoInitConfig | null): string | null {
  return init !== null && "shellCommand" in init ? init.shellCommand : null;
}


function envArray(env: Record<string, string>): string[] {
  return Object.entries(env).map(([key, value]) => `${key}=${value}`);
}

function presentationForWebMachine(
  web: DemoWebConfig | null,
  presentation: DemoPresentation,
): DemoPresentation {
  // Older released VFS images put Terminal before Syslog for web demos,
  // which briefly focuses a shell while dinit is still bringing services up.
  // Keyed on the machine DECLARING a web readiness probe, not on an id list.
  if (
    web === null ||
    presentation.bootPrimary !== "syslog" ||
    presentation.runningPrimary[0] !== "web"
  ) {
    return presentation;
  }

  return {
    ...presentation,
    runningPrimary: [
      "web",
      "syslog",
      ...presentation.runningPrimary.filter(
        (surface) => surface !== "web" && surface !== "syslog",
      ),
    ],
  };
}

function reportInitError(
  host: LiveKernelHost,
  webPaneLabel: string | null,
  message: string,
  tick: (msg: string) => void,
  stage: "init" | "startup_script" = "init",
): void {
  noteBootStage(stage);
  tick(message);
  if (webPaneLabel !== null) {
    host.setWebPreview({
      label: webPaneLabel,
      url: APP_PREFIX,
      port: HTTP_PORT,
      status: "error",
      message,
    });
  }
  host.setStatus("error");
}

// Shell used to run a boot-link script when the link did not record one
// (links authored before runScriptShell existed). Kandelo browser images
// ship bash as their default shell, so this matches what those links intended
// and keeps the invocation unconditional.
const DEFAULT_BOOT_LINK_SHELL = "bash";

// A recorded shell is untrusted, URL-carried input that is interpolated into a
// shell command line, so it must be a bare command word with no shell
// metacharacters. Anything else is rejected in favour of the default rather
// than trusted, which closes the injection vector while keeping the run
// unconditional.
function safeBootLinkShell(recorded: BootJsonValue | undefined): string {
  return typeof recorded === "string" && /^[a-z][a-z0-9_-]{0,15}$/.test(recorded)
    ? recorded
    : DEFAULT_BOOT_LINK_SHELL;
}

function bootLinkPromptCommand(path: string, recordedShell: BootJsonValue | undefined): string {
  const shell = safeBootLinkShell(recordedShell);
  // Input paths are validated, but quote independently of that validation.
  const quote = (value: string) => "'" + value.replaceAll("'", "'\"'\"'") + "'";
  const command = `${shell} ${quote(path)}`;
  // Bash runs this before displaying its first prompt, without echoing a typed
  // command. Unset before execution so child shells cannot replay the setup.
  // Every new terminal uses the initial policy; only the first PTY runs it.
  // ANSI bright blue follows the terminal's existing theme palette, including
  // later theme changes. Trim trailing source newlines for one blank separator,
  // then reset attributes before the script can produce output.
  const source = `printf '\\nRunning script:\\n\\033[94m%s\\033[0m\\n\\n' "$(cat ${quote(path)})"`;
  return `unset PROMPT_COMMAND; if [ "$(tty)" = /dev/pts/0 ]; then ${source}; history -s ${quote(command)}; ${command}; fi`;
}

function persistenceIdentity(
  profile: LiveProfile,
  descriptor: BootDescriptor,
  mode: "fixed" | "resizable",
  storageProfileId: string | null = profile.requestedProfileId,
): string {
  return JSON.stringify({
    vfsUrl: profile.vfsUrl,
    // A partial image's URL stays the same across rebuilds; its bytes do not.
    // Binding saved state to the build keeps a rebuilt image from booting on
    // the previous build's filesystem (startBoot resets it first).
    ...(isPartialImageUrl(profile.vfsUrl)
      ? { partialImageSha256: PARTIAL_IMAGE!.manifest.sha256 }
      : {}),
    profileId: storageProfileId,
    appPath: APP_PATH,
    proto: PROTO,
    preforkServiceProcesses: HOST_MEMORY_PROFILE.preforkServiceProcesses,
    mounts: descriptor.mounts,
    ...(mode === "resizable" ? { persistenceMode: "resizable" } : {}),
  });
}

/** Boot again, and make the disk again: the kernel says that no install of it ever finished. */
class RepeatDiskInstall extends Error {}

/**
 * The image REQUESTS; the host clamps. An untrusted `?vfs=` image cannot hand
 * itself a worker flood or a gigabyte ceiling.
 */
function machineProcessLimits({ requests }: Pick<DemoRuntimeConfig, "requests">) {
  return {
    maxWorkers: clampRequest(requests.maxWorkers, HOST_MAX_WORKERS) ?? HOST_DEFAULT_WORKERS,
    maxMemoryPages: clampRequest(requests.memoryPages, HOST_MAX_MEMORY_PAGES),
  };
}

/** What a boot must give back if it stops before its kernel takes it over. */
interface BootResources {
  /** The kernel's workers, which load their code while the image downloads. */
  workers: PreparedKernelWorkers;
  /** The downloaded image that a new computer's disk will be made of. */
  newDiskSource?: StagedSourceImage;
}

async function bootProfile(
  host: LiveKernelHost,
  // Reassigned once the image URL has been matched to a product; see
  // `bindVfsProduct`.
  // eslint-disable-next-line prefer-const
  profile: LiveProfile,
  requestedDescriptor: BootDescriptor,
  bootStartedAt: number,
  isCurrent: () => boolean,
  requireServiceWorker: (
    tick?: (msg: string) => void,
  ) => Promise<ServiceWorker>,
  resources: BootResources,
  legacyScriptIgnored = false,
  experimentalPersistenceName?: string,
  experimentalPersistenceMode: "fixed" | "resizable" = "fixed",
  experimentalPersistenceLease?: Awaited<ReturnType<typeof acquireFixedPersistenceRuntimeLease>>,
  preferredPersistenceImage?: FixedPersistenceImageHandle,
  deferActivityLaunch = false,
  requireExistingFilesystem = false,
  markFilesystemInitialized?: () => Promise<void>,
  storageProfileId?: string | null,
  referenceImageIdentity?: string,
  recordReferenceImage?: (identity: string, lazyAddresses: ComputerLazyAddresses) => Promise<void>,
  lazyAddresses?: ComputerLazyAddresses,
  /** The kernel found that no install of this computer's disk finished. */
  repeatInstall = false,
): Promise<{
  kernel: BrowserKernel;
  persistenceIdentity: string | null;
  persistenceJournalName: string | null;
}> {
  const assertCurrent = () => {
    if (!isCurrent()) throw new BootSuperseded();
  };

  assertCurrent();
  validateBootDescriptor(requestedDescriptor);
  host.clearDmesg();
  host.setWebPreview(null);
  host.setDemoGuide(null);
  host.imageActivities = undefined;
  const effectiveBoot = {
    ...profile.descriptor.boot,
    ...requestedDescriptor.boot,
    env: {
      ...profile.descriptor.boot.env,
      ...requestedDescriptor.boot.env,
    },
  };
  if (experimentalPersistenceName !== undefined) {
    if (experimentalPersistenceLease === undefined) {
      throw new Error("persistent computer boot requires its runtime lease");
    }
    assertFixedPersistenceBootAllowed(
      experimentalPersistenceName,
      profile.candidateEvidence !== undefined,
      effectiveBoot,
    );
  }
  host.setDescriptor({
    ...profile.descriptor,
    title: requestedDescriptor.title || profile.descriptor.title,
    packages:
      requestedDescriptor.packages.length > 0
        ? requestedDescriptor.packages
        : profile.descriptor.packages,
    mounts: requestedDescriptor.mounts,
    boot: effectiveBoot,
  });
  // Nothing is known about the machine yet; the image has not been fetched.
  // The real presentation lands as soon as /etc/kandelo/demo.json is parsed.
  host.setPresentation(genericDemoPresentation("terminal"));
  host.setStatus("booting");

  const imageProgressId = crypto.randomUUID();
  const log = logEachStepOnce((line) => host.pushDmesg(line));
  const tick = (msg: string, progress?: PersistentImageProgress) => {
    if (!isCurrent()) return;
    log({
      t: bootElapsedMs(bootStartedAt),
      level: progress?.status === "error" ? "err" : "info",
      facility: progress ? "image" : "kandelo",
      msg,
      ...(progress === undefined ? {} : { progress: persistentImageProgress(imageProgressId, progress) }),
    });
  };
  if (legacyScriptIgnored) {
    // The decoded #k1= link carried the removed top-level `script` field
    // from before boot inputs were folded in. The decoder tolerates unknown
    // fields (so old links still boot), but that field's script is never
    // materialized or run. Say so loudly rather than silently dropping it —
    // see docs/browser-support.md's script-carrying share links section.
    host.pushDmesg({
      t: bootElapsedMs(bootStartedAt),
      level: "warn",
      facility: "kandelo",
      msg:
        "this link was built for an older Kandelo: its embedded script " +
        "field is no longer supported and was ignored",
    });
  }
  const webReadiness: WebReadinessState = {
    controller: new AbortController(),
    ready: false,
    probing: false,
    failed: false,
  };
  let maybeUpdateWebReadiness = () => {};
  // Filled from the image's own dinit tree once it has been read. It is a
  // live set rather than a value so the tracker, which must exist before the
  // image is fetched, watches the services the image actually declares.
  const requiredServices = new Set<string>();
  let webPaneLabel: string | null = null;
  const dinitBootTracker = new DinitBootStatusTracker(tick, (completion) => {
    if (
      completion.outcome === "failed" &&
      requiredServices.has(completion.serviceName)
    ) {
      if (webReadiness.failed) return;
      webReadiness.failed = true;
      reportInitError(
        host,
        webPaneLabel,
        `Required service ${completion.serviceName} failed to start`,
        tick,
      );
      return;
    }
    maybeUpdateWebReadiness();
  });
  const recordProcessOutput = (data: Uint8Array, fallback: string) => {
    const text = new TextDecoder().decode(data);
    dinitBootTracker.observeProcessOutput(text, fallback);
    tick(text.trimEnd() || fallback);
  };

  await requireServiceWorker(tick);
  assertCurrent();

  // Resolve which product these bytes are BEFORE fetching them: a Pages
  // deployment serves its products through an integrity-checked activation,
  // and the host's capacity policy depends on the same answer.
  profile = await bindVfsProduct(profile);
  assertCurrent();
  noteBootImage(profile.productId, profile.vfsUrl);

  const persistence = experimentalPersistenceName === undefined
    ? null
    : {
      name: experimentalPersistenceName,
      identity: persistenceIdentity(profile, requestedDescriptor, experimentalPersistenceMode, storageProfileId),
    };
  // A Library computer runs from one disk of its own. One that was made before
  // that, and a computer named in the URL, start from a checked copy of an
  // image and the changes beside it.
  const restoredHandle = persistence === null
    ? null
    : preferredPersistenceImage ?? await loadFixedPersistenceImageHandle(persistence.name, persistence.identity);
  const diskName = persistence !== null && markFilesystemInitialized !== undefined && restoredHandle === null
    ? persistence.name : null;
  // Any file at all may be an installed disk, and only the kernel can tell. An
  // install is for a computer that has none, or whose files the kernel refused
  // as unfinished.
  const installDisk = diskName !== null && (repeatInstall || !await hasDiskFiles(diskName));
  const missingFilesystem = () => new Error("This computer's saved filesystem is missing; refusing to reset it");
  if (installDisk && requireExistingFilesystem) throw missingFilesystem();
  if (installDisk) await removeUnfinishedDisk(diskName!);
  if (diskName !== null && !installDisk) lazyAddresses ??= await recordedLazyAddresses(diskName);
  const downloadImage = diskName === null ? restoredHandle === null : installDisk;
  assertCurrent();

  tick("service worker active and cross-origin isolated");
  const vfsImageLabel = imageLabel(profile);
  tick(downloadImage
    ? `loading ${vfsImageLabel}...`
    : `opening ${vfsImageLabel} from OPFS...`);
  const reportVfsImageProgress: VfsImageProgressReport = (report) => {
    // A superseded boot must not keep driving the current boot screen.
    if (!isCurrent()) return;
    host.setMachineProgress({
      phase: "image",
      label: vfsImageLabel,
      completed: report.loadedBytes,
      ...(report.totalBytes === undefined ? {} : { total: report.totalBytes }),
      unit: "bytes",
      status: report.status,
      operation: report.operation ?? "download",
      decompression: report.decompression,
      ...(report.error === undefined ? {} : { error: report.error }),
    });
    const operation = report.operation ?? "download";
    const label = `${operation === "mount" ? "Opening" : operation === "import" ? "Importing" : "Downloading"} ${vfsImageLabel}`;
    log({ t: bootElapsedMs(bootStartedAt), facility: "image", level: report.status === "error" ? "err" : "info",
      msg: `${label}: ${report.error ?? (operation === "mount" ? `filesystem metadata and journal recovery (${report.status})` : `${report.loadedBytes}${report.totalBytes === undefined ? "" : ` / ${report.totalBytes}`} bytes (${report.status})`)}`,
      progress: { id: `${imageProgressId}/${operation}`, label, completed: report.loadedBytes, total: report.totalBytes, unit: "bytes", status: report.status } });
    if (report.decompression) {
      const progress = report.decompression;
      const label = `Decompressing ${vfsImageLabel}`;
      log({ t: bootElapsedMs(bootStartedAt), facility: "image", level: progress.status === "error" ? "err" : "info",
        msg: `${label}: ${progress.error ?? `${progress.completed}${progress.total === undefined ? "" : ` / ${progress.total}`} bytes (${progress.status})`}`,
        progress: { id: `${imageProgressId}/decompression`, label, completed: progress.completed, total: progress.total, unit: "bytes", status: progress.status } });
    }
  };
  if (!downloadImage) {
    reportVfsImageProgress({ loadedBytes: 0, status: "loading", operation: "mount" });
  }
  const fetchKernel = () =>
    fetch(kernelWasmUrl)
      .then(failOn("kernel.wasm"))
      .then((r) => r.arrayBuffer());
  const [kernelBytes, loadedVfs] = await Promise.all([
    fetchKernel(),
    downloadImage
      ? loadVfsImage(profile, reportVfsImageProgress, persistence?.name)
      : Promise.resolve({
        imageBytes: new ArrayBuffer(0),
        lazyAssets: restoredHandle?.lazyAssets ?? lazyAddresses?.assets,
      } as LoadedVfsImage),
  ]);
  if (installDisk) resources.newDiskSource = loadedVfs.positionedSource;
  const lazyUrlBase = restoredHandle?.composition.lazyUrlBase
    ?? (downloadImage ? undefined : lazyAddresses?.urlBase)
    ?? imageSourceDirectory(loadedVfs.imageUrl ?? profile.vfsUrl);
  try {
    if (downloadImage) {
      referenceImageIdentity = referenceIdentity(loadedVfs);
      await recordReferenceImage?.(referenceImageIdentity, {
        ...(lazyUrlBase === undefined ? {} : { urlBase: lazyUrlBase }),
        ...(loadedVfs.lazyAssets === undefined ? {} : { assets: loadedVfs.lazyAssets }),
      });
    }
    assertCurrent();
  } catch (error) {
    await loadedVfs.positionedSource?.remove();
    throw error;
  }
  tick(
    `kernel: ${kib(kernelBytes.byteLength)}` + (diskName !== null && !installDisk ? "" : ` · vfs: ${kib(
      restoredHandle?.length
        ?? loadedVfs.positionedSource?.integrity.length ?? loadedVfs.imageBytes.byteLength
    )}`),
  );
  // Compose the boot image in a DISPOSABLE worker, never on this thread.
  // Composition instantiates the image-writer module (KandeloImageFs), whose
  // Wasm memory grows with the staged tree; on WebKit only Worker.terminate()
  // reclaims such memory deterministically — memory this persistent thread
  // merely dropped waits on a GC that reserved memory rarely provokes,
  // accumulating across machine switches until Safari throws "Out of memory".
  // The worker returns plain transferable bytes for ephemeral boots. For a
  // computer named in the URL it streams bounded chunks into OPFS. The kernel
  // worker then owns the live VFS. A computer with a disk of its own needs none
  // of this: its machine is read from the disk once the kernel has mounted it.
  // Supersession is enforced by terminating the worker,
  // which also frees its staging memory. See image-composer.ts for the
  // composition itself.
  let composed: ComposeImageResult | null = null;
  try {
    if (diskName === null) composed = restoredHandle === null ? await composeImageInWorker(
      {
        imageBytes: new Uint8Array(loadedVfs.imageBytes),
        ...(loadedVfs.positionedSource === undefined ? {} : {
          positionedSource: {
            file: loadedVfs.positionedSource.reference,
            integrity: loadedVfs.positionedSource.integrity,
          },
        }),
        ...(persistence !== null
          ? {
            persistentImage: {
              name: persistence.name,
              identity: persistence.identity,
              lazyAssets: loadedVfs.lazyAssets,
              lazyUrlBase,
            },
          }
          : {}),
        maxVfsByteLength: profile.maxVfsByteLength,
        imageLabel: imageLabel(profile),
        requestedProfileId: profile.requestedProfileId,
        requestedProfileSource: profile.requestedProfileSource,
        descriptor: requestedDescriptor,
      },
      {
        onTick: tick,
        isCurrent,
        supersededError: () => new BootSuperseded(),
      },
    ) : { ...restoredHandle.composition, imageBytes: new Uint8Array() };
  } catch (error) {
    if ((error as { retainSource?: unknown } | null)?.retainSource === true) loadedVfs.positionedSource?.retain();
    else await loadedVfs.positionedSource?.remove().catch(() => {});
    throw error;
  }
  if (installDisk && loadedVfs.positionedSource === undefined) {
    throw new Error("A new computer's image did not reach browser storage");
  }
  if (diskName === null) await loadedVfs.positionedSource?.remove();
  const opfsImage = restoredHandle ?? composed?.imageFile;
  if (persistence !== null && diskName === null && opfsImage == null) {
    throw new Error("persistent computer composition did not produce a positioned image");
  }
  assertCurrent();
  // The image keeps its canonical lazy addresses: nothing rewrites them. WHERE
  // this deployment serves them is transport policy: the kernel worker's lazy
  // fetcher resolves each address to its package member under this directory,
  // so the deferred entries the image writer sealed reach the kernel exactly
  // as built.
  const lazyAssetDirectory = imageOwnedLazyAssetDirectory(
    loadedVfs.lazyAssets ?? CANONICAL_PAGES_VFS_LOADER?.deploymentLazyAssets(),
  );
  tick("instantiating kernel...");
  const seenPorts = new Set<number>();
  let bridgeSent = false;
  // The service worker mints this machine's app prefix (/base/computer/<name>/) and
  // returns it from the bridge handshake. Every web-preview URL must use the
  // minted value: the bare /computer/ no longer routes to any machine, so the SW
  // serves it as the Kandelo shell — mounting the whole app inside its own
  // web-preview iframe and recursing (stacked docks). Until the handshake
  // returns, this holds the base prefix (only used by error states, which
  // never mount the iframe).
  let machineAppPrefix = APP_PREFIX;
  let kernel: BrowserKernel | null = null;
  // The session's end of the machine's display channel; owned here until
  // the host takes it with the kernel.
  let displayPort: MessagePort | null = null;
  let displayPortAttached = false;
  let filesystemUpgradeMessage: string | undefined;
  const linuxAssets = linuxRunAssets(location);
  const createKernel = (runtime: Pick<DemoRuntimeConfig, "features" | "requests">) => {
    // Every machine is a kgpu display machine. The kernel owns memory groups
    // within the machine budget the memory profile sets.
    const machineKernel = constructMachineKernel(runtime, { gpuExecutorUrl }, (display) => new BrowserKernel({
      linux: linuxAssets && {
        requireGuestPackage: true,
        webSdkUrl: new URL("web.mjs", linuxAssets).href,
        distros: BUILTIN_DISTROS.map((distro) => ({
          ...distro,
          image: new URL(distro.name + ".erofs", linuxAssets).href,
        })),
      },
      ...display,
      preparedWorkers: resources.workers,
      ...specGpuTestHooks(),
      // Keep the host on the same memory profile as the app-side sizing
      // above (BrowserKernel auto-detects when this is undefined).
      memoryProfile: memoryProfileOverride(),
      ...(profile.candidateEvidence === undefined
        ? {}
        : {
          maxProcessMemoryBytes:
            PROTECTED_BROWSER_EVIDENCE_MAX_PROCESS_MEMORY_BYTES,
        }),
      // WHY: the service worker, guest sockets, and lazy VFS are separate
      // transports. The live shell must explicitly give its kernel the same
      // deployment proxy or release-hosted lazy bottles bypass it under COEP.
      corsProxy: BROWSER_CORS_PROXY,
      ...machineProcessLimits(runtime),
      onStdout: (data) => recordProcessOutput(data, "stdout"),
      onStderr: (data) => recordProcessOutput(data, "stderr"),
      onHostDiagnostic: (diagnostic) => {
        if (!isCurrent()) return;
        if (diagnostic.source === "Filesystem upgrade") {
          filesystemUpgradeMessage = diagnostic.message;
          tick(diagnostic.message);
          return;
        }
        host.pushDmesg({
          t: bootElapsedMs(bootStartedAt),
          level: "warn",
          facility: "kernel",
          msg: diagnostic.message,
        });
      },
      onProcessEvent: (event) => {
        if (isCurrent()) host.emitProcessEvent(event);
      },
      // The kgpu device's state as the kernel decided it (Rust GPU slice
      // 6 ruling H9), for the KMS pane's notice and Restart control.
      onGpuDeviceState: (state) => {
        if (isCurrent()) host.setGpuDeviceState(state);
      },
      onHttpBridgePendingRequests: (count) => {
        if (isCurrent()) host.setWebPreviewPendingRequests(count);
      },
      onListenTcp: (pid, _fd, port) => {
        if (!isCurrent()) return;
        seenPorts.add(port);
        void reportTcpListener(kernel!, pid, port, tick, isCurrent).finally(
          () => {
            maybeUpdateWebReadiness();
          },
        );
      },
    }));
    tick(gpuExecutorUrl
      ? "kgpu display machine: the GPU worker draws the display"
      : "kgpu display machine without a GPU executor: KMS flips on timer vblanks, GL answers ENODEV");
    return machineKernel;
  };
  try {
    // A saved computer's machine is on its disk, so the kernel comes first.
    // It starts without what that machine asks for, and runs no program yet.
    let source: Omit<ComposeImageResult, "imageBytes">;
    if (diskName !== null) {
      ({ kernel, displayPort } = createKernel({ features: [], requests: {} }));
      try {
        if (installDisk) tick("making the computer's disk...");
        await startFromDisk(kernel, {
          name: diskName, image: installDisk ? loadedVfs.positionedSource : undefined,
          persistenceComputerLease: experimentalPersistenceLease, kernelWasm: kernelBytes, lazyUrlBase, lazyAssetDirectory,
        });
        const onDisk = await readDiskMachine(kernel,
          { profileId: profile.requestedProfileId, source: profile.requestedProfileSource }, !requireExistingFilesystem);
        source = { ...onDisk, bootInputFiles: [machineProfileFile(onDisk.profileId)] };
        const { runtime } = imageMachine(onDisk.imageConfig, onDisk.profileId);
        assertMachineServed(runtime, { gpuExecutorUrl });
        await kernel.setProcessLimits(machineProcessLimits(runtime));
        assertCurrent();
        reportVfsImageProgress({ loadedBytes: 0, status: "complete", operation: "mount" });
        host.setMachineProgress(null);
        tick("persistent filesystem mounted; file blocks load on demand");
      } catch (error) {
        if (isUnfinishedDiskError(error)) throw requireExistingFilesystem ? missingFilesystem() : new RepeatDiskInstall();
        reportVfsImageProgress({ loadedBytes: 0, status: "error", operation: "mount", error: formatErrorSummary(error) });
        throw error;
      }
    } else source = composed!;
    const { imageConfig, terminalSession, bootInputManifest } = source;
    const profileId = restoredHandle === null || storageProfileId === undefined
      ? source.profileId
      : resolveImageProfileId(imageConfig, profile.requestedProfileId, profile.requestedProfileSource);
    // ── The machine, read from the image it lives in ────────────────────────
    //
    // Its reader already failed the boot if the image declares no machine
    // (no /etc/kandelo/demo.json) or the requested profile does not exist.
    const machine = imageMachine(imageConfig, profileId);
    const machineTitle = machine.identity?.title
      ?? (profile.vfsUrl ? titleFromVfsImageUrl(profile.vfsUrl) : profileId);
    const rawPresentation = resolveDemoPresentation(imageConfig, profileId)
      ?? genericPresentationForMachine(machine, profile.framebufferTest);
    const web = deferActivityLaunch ? null : machine.web;
    const presentation = deferActivityLaunch ? genericDemoPresentation("terminal") : presentationForWebMachine(web, rawPresentation);
    host.setPresentation(presentation);
    host.setDemoGuide(resolveDemoGuide(imageConfig, profileId));
    // Exchange hints are image-owned presentation (the picker's label and
    // filter). Absence is valid: the machine still accepts dropped files.
    host.setDemoExchange(resolveDemoExchange(imageConfig, profileId));
    host.setDemoDockActions(resolveDemoDockActions(imageConfig, profileId));
    // The one command this machine asked its login shell to run, if any. Read
    // once here: `init` is the single block that says what a machine runs.
    const machineShellCommand = deferActivityLaunch ? null : shellCommandForMachine(machine.init);

    const initLaunch = deferActivityLaunch || machine.init === null
      ? null
      : profile.candidateEvidence === undefined
      ? initLaunchForMachine(machine.init)
      : {
        // A protected ABI-staging candidate pins its whole boot block as
        // evidence; honouring the image's init instead would measure a
        // different machine than the one the evidence attests.
        argv: profile.candidateEvidence.boot.argv.slice(),
        cwd: profile.candidateEvidence.boot.cwd,
        uid: profile.candidateEvidence.boot.uid,
        gid: profile.candidateEvidence.boot.gid,
        env: envArray(profile.candidateEvidence.boot.env),
      };
    // The dinit readiness closure comes from the image's own /etc/dinit.d tree.
    for (const service of source.requiredServices) {
      requiredServices.add(service);
    }
    if (web !== null) webPaneLabel = machineTitle;
    host.setDescriptor(
      descriptorForMachine(profile, machine, machineTitle, requestedDescriptor),
    );

    maybeUpdateWebReadiness = () => {
      maybeMarkWebReady(
        host,
        web,
        machineTitle,
        requiredServices,
        seenPorts,
        bridgeSent,
        machineAppPrefix,
        webReadiness,
        dinitBootTracker,
        tick,
        isCurrent,
      );
    };
    if (diskName === null) ({ kernel, displayPort } = createKernel(machine.runtime));
    if (kernel === null) throw new Error("The machine has no kernel");
    // Typed against the host's own init contract, so an option the host does
    // not accept (the lazy-asset directory above) is a type error, never a field the
    // host silently drops.
    if (diskName === null && opfsImage !== undefined && opfsImage !== null && persistence !== null) {
      // The Library owns first boot. Keep a failed initialization eligible for
      // retry, and let initialized computers reopen their saved generation.
      const initializeKifsV3 = markFilesystemInitialized !== undefined
        && !requireExistingFilesystem && !opfsImage.journalInitialized;
      try {
        try {
          await kernel.initFromOpfsImage({
            kernelWasm: kernelBytes,
            vfsImageFile: opfsImage.file,
            persistentImageBinding: opfsImage.persistentImageBinding,
            lazyUrlBase,
            lazyAssetDirectory,
            ...(experimentalPersistenceMode === "resizable"
              ? { experimentalResizablePersistenceName: opfsImage.journalName }
              : { experimentalFixedPersistenceName: opfsImage.journalName }),
            persistentComputerName: experimentalPersistenceName,
            persistenceComputerLease: experimentalPersistenceLease,
            requireExistingRootfsPersistence: opfsImage.journalInitialized,
            ...(initializeKifsV3 ? { kifsUpgradeProfile: "development", journalEnabled: true } : {}),
          });
        } catch (error) {
          if (isNoValidOverlayGenerationError(error) &&
            preferredPersistenceImage === undefined && restoredHandle !== null) {
            const previous = await loadPreviousFixedPersistenceImageHandle(
              persistence.name, persistence.identity, restoredHandle,
            );
            if (previous !== null) throw new RetryPreviousPersistenceGeneration(previous);
          }
          throw error;
        }
        if (initializeKifsV3 && (kernel.getRootfsFormatVersion() !== 3 || !kernel.getRootfsJournalEnabled())) {
          const reason = filesystemUpgradeMessage === undefined ? "" : ` ${filesystemUpgradeMessage}`;
          throw new Error(`Could not initialize the new computer as journaled KIFS v3.${reason}`);
        }
        await assertPersistentImageBootMetadata(kernel, opfsImage.composition);
        if (profileId !== opfsImage.composition.profileId) {
          requiredServices.clear();
          for (const service of await persistentImageServices(kernel, imageConfig, profileId)) requiredServices.add(service);
        }
        if (opfsImage.recovery !== undefined) {
          await promoteFixedPersistenceRecovery(
            persistence.name, persistence.identity, opfsImage, assertCurrent,
          );
          host.pushDmesg({
            t: bootElapsedMs(bootStartedAt),
            level: "warn",
            facility: "kandelo",
            msg: "persistent image recovery restored a verified current image and journal binding",
          });
        }
        if (!opfsImage.journalInitialized) {
          await markFixedPersistenceJournalInitialized(persistence.name, persistence.identity, opfsImage);
        }
        assertCurrent();
        reportVfsImageProgress({ loadedBytes: 0, status: "complete", operation: "mount" });
        host.setMachineProgress(null);
        tick("persistent filesystem mounted; file blocks load on demand");
      } catch (error) {
        reportVfsImageProgress({ loadedBytes: 0, status: "error", operation: "mount", error: formatErrorSummary(error) });
        throw error;
      }
    } else if (diskName === null) {
      const kernelInitOptions: Parameters<BrowserKernel["initFromImage"]>[0] =
        profile.candidateEvidence === undefined
        ? {
          kernelWasm: kernelBytes,
          vfsImage: composed!.imageBytes,
          lazyUrlBase,
          lazyAssetDirectory,
          ...(experimentalPersistenceName === undefined
            ? {}
            : {
              ...(experimentalPersistenceMode === "resizable"
                ? { experimentalResizablePersistenceName: experimentalPersistenceName }
                : { experimentalFixedPersistenceName: experimentalPersistenceName }),
              persistentComputerName: experimentalPersistenceName,
              persistenceComputerLease: experimentalPersistenceLease,
            }),
        }
        : candidateEvidenceKernelInitOptions(
          profile.candidateEvidence,
          kernelBytes,
          composed!.imageBytes,
        );
      await kernel.initFromImage(kernelInitOptions);
    }
    // The machine runs the compiled kernel. The file is 6 MB, and handlers
    // that live as long as the page would keep it.
    releaseBytes(kernelBytes);
    assertCurrent();
    if (profile.candidateEvidence === undefined) {
      try {
        await ensurePersistentProfileAssets(kernel, resolveDemoAssets(imageConfig, profileId), tick, assertCurrent, demoAssetFetchUrl);
      } catch (error) {
        assertCurrent();
        // A computer that has started must open without a network.
        if (!requireExistingFilesystem) throw error;
        host.pushDmesg({
          t: bootElapsedMs(bootStartedAt), level: "warn", facility: "kandelo",
          msg: `a file that this computer's image asks for is missing: ${formatErrorSummary(error)}`,
        });
      }
    }
    // /run is a fresh kernel-owned tmpfs, so session inputs must be written
    // after mounting, before init or the interactive shell can read them.
    for (const file of source.bootInputFiles ?? []) {
      await kernel.writeFileToVfs(file.path, file.bytes, file.mode);
      assertCurrent();
    }
    source.bootInputFiles = undefined;
    await markFilesystemInitialized?.();
    assertCurrent();
    // A launch into the machine's memory group asks the kernel for the
    // group the image declares for this machine, within what this host's
    // memory profile gives one group.
    const declaredMemoryGroup = machineMemoryGroup(imageConfig, profileId);
    const memoryGroup = declaredMemoryGroup === undefined
      ? undefined
      : limitMemoryGroup(declaredMemoryGroup, HOST_MEMORY_PROFILE.memoryGroupMaximumBytes);
    host.attachKernel(kernel, {
      ...(displayPort === null ? {} : { displayPort }),
      ...(memoryGroup === undefined ? {} : { memoryGroup }),
    });
    displayPortAttached = true;
    const referenceIdentityAtBoot = referenceImageIdentity;
    const referenceUnavailable = referenceIdentityAtBoot === undefined
      ? "The original reference image is not known for this computer. You can still export All files."
      : undefined;
    host.referenceFiles = {
      unavailableReason: referenceUnavailable,
      open: async signal => {
        if (referenceUnavailable) throw new Error(referenceUnavailable);
        signal.throwIfAborted();
        assertCurrent();
        const reference = await loadVfsImage(profile, () => {}, persistence?.name);
        let readerOwnsSource = false;
        try {
          signal.throwIfAborted();
          assertCurrent();
          if (referenceIdentity(reference) !== referenceIdentityAtBoot) throw new Error("The reference image has changed or is unavailable. Choose All files to export without comparison.");
          readerOwnsSource = true;
          return await openReferenceFiles(
            () => new BrowserKernel({ memoryProfile: memoryProfileOverride(), corsProxy: BROWSER_CORS_PROXY, maxWorkers: 1 }),
            async reader => {
              const source = reference.positionedSource;
              // Retain the URL policy rather than the initial boot image's bytes.
              const referenceLazyAssetDirectory = reference.lazyAssets ? imageOwnedLazyAssetDirectory(reference.lazyAssets) : lazyAssetDirectory;
              const referenceLazyUrlBase = imageSourceDirectory(reference.imageUrl ?? profile.vfsUrl);
              const kernelWasm = await fetchKernel();
              if (source) await reader.initFromOpfsImage({ kernelWasm, vfsImageFile: source.file, integrity: source.integrity,
                lazyAssetDirectory: referenceLazyAssetDirectory, lazyUrlBase: referenceLazyUrlBase });
              else await reader.initFromImage({ kernelWasm, vfsImage: new Uint8Array(reference.imageBytes),
                lazyAssetDirectory: referenceLazyAssetDirectory, lazyUrlBase: referenceLazyUrlBase });
            },
            signal, assertCurrent, async () => { await reference.positionedSource?.remove(); },
          );
        } catch (error) {
          // openReferenceFiles owns a started reader's source until proven
          // retirement. A pre-initialization refusal has no worker to retire.
          if (!readerOwnsSource) await reference.positionedSource?.remove();
          throw error;
        }
      },
    };
    host.services = createServiceControls(host, agentIdentity(), assertCurrent);
    const storageId = persistence === null ? null : browserComputerIdForStorageName(persistence.name);
    const version = kernel.getRootfsFormatVersion();
    host.setFilesystemConfiguration(diskName !== null ? {
      storage: "opfs",
      version,
      computerId: storageId ?? undefined,
      format: JOURNALED_OPFS_IMAGE_STORAGE_FORMAT,
      directory: `kandelo/computers/${storageId}/filesystem`,
      mode: "resizable",
      verification: "crc32c",
      journalNamespace: diskName,
    } : opfsImage && persistence ? {
      storage: "opfs",
      version,
      computerId: storageId ?? undefined,
      format: JOURNALED_OPFS_IMAGE_STORAGE_FORMAT,
      directory: storageId === null ? "kandelo-persistent-overlay" : `kandelo/computers/${storageId}/filesystem`,
      mode: experimentalPersistenceMode,
      baseFile: opfsImage.file.name,
      baseGeneration: opfsImage.generation,
      baseBytes: opfsImage.length,
      verification: "crc32c",
      journalNamespace: opfsImage.journalName,
    } : { storage: "memory", version });
    host.imageActivities = {
      list: async () => {
        assertCurrent();
        return Object.keys(imageConfig.profiles ?? {}).map(id => imageActivity(imageConfig, id, profileId));
      },
      prepare: async (id, progress, check) => {
        const current = () => { assertCurrent(); check(); };
        current();
        const activity = imageActivity(imageConfig, id, profileId);
        if (activity.unavailable) throw new Error(activity.unavailable);
        const settings = imageActivityPresentation(imageConfig, id);
        await ensurePersistentProfileAssets(kernel!, settings.assets, progress, current, demoAssetFetchUrl);
        current();
        if (activity.launch.surface === "web" && activity.command !== ":") {
          progress(`Starting ${activity.title}…`);
          const identity = agentIdentity();
          await runImageActivityCommand(host, activity.command, identity, current);
          current();
        }
        host.setDemoGuide(settings.guide);
        host.setDemoExchange(settings.exchange);
        host.setDemoDockActions(settings.dockActions);
        if (activity.launch.surface !== "web") host.setPresentation(settings.presentation);
        return activity;
      },
    };
    let disposeLocalWebBridge = () => {};
    const previewConnection = new WebPreviewConnection(host, kernel, SW_URL, SW_SCOPE, isCurrent);
    host.setWebPreviewHandler({ open: target => previewConnection.open(target), closeNetwork: () => previewConnection.closeNetwork(),
      dispose: () => {
        // WHY: cancel this exact activation before taking its HTTP bridge
        // offline. An isCurrent check after polling finishes cannot revoke an
        // in-flight fetch or prevent retries against the retired machine.
        webReadiness.controller.abort(new BootSuperseded());
        previewConnection.dispose();
        disposeLocalWebBridge();
      } });
    setWebMcpSession(host, agentIdentity());
    const terminalPolicy = terminalSession === null ? null : experimentalTerminalSessionPolicy(terminalSession);
    // Every terminal is an ordinary login. A `kms` machine's command is its
    // terminal's program (below), so the terminal's after-exit program
    // becomes the automatic login a new terminal gets
    // (`applyMachineProgramAfterExit`).
    if (terminalPolicy !== null && !deferActivityLaunch) {
      applyMachineProgramAfterExit(terminalPolicy, machine.runtime);
    }
    const runScriptId = requestedDescriptor.boot.parameters?.runScript;
    const scriptInput = typeof runScriptId === "string"
      ? bootInputManifest?.inputs.find((entry) => entry.id === runScriptId)
      : undefined;
    if (terminalSession !== null && terminalPolicy !== null && !profile.framebufferTest && scriptInput !== undefined) {
      // A per-program environment replaces the kernel default, so keep the
      // normal login environment alongside the one-shot Bash startup hook.
      terminalPolicy.initial.env = [
        ...pid1BaselineEnv(terminalSession.initial.uid),
        "LANG=en_US.UTF-8",
        ...(terminalPolicy.initial.env ?? []),
        `PROMPT_COMMAND=${bootLinkPromptCommand(scriptInput.path, requestedDescriptor.boot.parameters?.runScriptShell)}`,
      ];
    }
    // Keep link startup after init and input attachment, as with other auto
    // commands. Publishing the policy can immediately attach a visible PTY.
    if (profile.framebufferTest || scriptInput === undefined) {
      host.setTerminalSessionPolicy(terminalPolicy);
    }

    if (web !== null) {
      tick("initializing HTTP bridge...");
      try {
        // Unique id for this machine instance. Scopes the service worker's
        // cookie jar so sessions never share cookies. Temporary instances get a
        // fresh random id per boot; when machines become persistable this is
        // where their durable id would be passed instead.
        const sessionId = crypto.randomUUID();
        // The service worker mints the machine name and app prefix; the
        // web-preview URL comes from the returned prefix, not a static
        // constant, so this tab addresses its own machine.
        const { name, appPrefix, dispose } = await setupServiceWorkerFetchBridge(
          SW_URL,
          SW_SCOPE,
          kernel,
          HTTP_PORT,
          sessionId,
          {
            persistentComputerName: persistence?.name,
            isActive: isCurrent,
            timeoutMs: 90_000,
            onRequestStart: (request) => isCurrent() ? observePreviewRequest(host, request.url) : undefined,
            debugLog: (line) => tick(line),
            onPendingRequests: (count) => {
              if (isCurrent()) host.setWebPreviewPendingRequests(count);
            },
          },
        );
        assertCurrent();
        disposeLocalWebBridge = dispose;
        // Every later web-preview update (readiness "running", probe URL) must
        // address this machine's minted prefix, not the bare /computer/ constant.
        machineAppPrefix = appPrefix;
        host.setWebPreview({
          label: machineTitle,
          url: appPrefix,
          port: HTTP_PORT,
          status: "starting",
          message: "Waiting for services",
        });
        bridgeSent = true;
        maybeUpdateWebReadiness();
        // The service worker pushes machine-offline (owning tab closed) and
        // machine-reconnecting (transient SW restart) to viewer clients. React
        // to pushes for THIS machine's SW-minted name only, and let the shared
        // mapping decide whether the pane should change — it enforces the
        // strict name match, the isCurrent() supersession guard, and preserves
        // the preview identity while switching status/message.
        const onMachineMessage = (event: MessageEvent) => {
          const next = webPreviewForMachineChromeMessage({
            data: (event as MessageEvent).data,
            mintedName: name,
            current: host.getWebPreview(),
            isCurrent,
          });
          if (next !== null) host.setWebPreview(next);
        };
        navigator.serviceWorker.addEventListener("message", onMachineMessage);
        disposeLocalWebBridge = () => {
          navigator.serviceWorker.removeEventListener("message", onMachineMessage);
          dispose();
        };
      } catch (err) {
        if (err instanceof UnconfirmedPersistentWebBridgeOwnership) throw err;
        if (!isCurrent()) throw err;
        const message = formatErrorSummary(err);
        tick(`HTTP bridge failed: ${message}`);
        host.setWebPreview({
          label: machineTitle,
          url: APP_PREFIX,
          port: HTTP_PORT,
          status: "error",
          message: "HTTP bridge unavailable",
        });
      }
    }

    // ── Display size, then init and the command ─────────────────────────
    //
    // A client that picks its video mode (a Wayland compositor) reads the
    // connector once, at startup, and the connector's mode follows the
    // display pane's size. The KMS pane mounts as soon as the kernel is
    // attached (hidden while booting, but laid out), so wait for its first
    // size report before anything that could start such a client runs.
    // Bounded: a pane that never lays out must not stall boot; the
    // connector then keeps its default 1920×1080 mode, as on Node.
    // Only when the pane is part of this machine's presentation: the KMS
    // demo surface mounts from runningPrimary, so without "kms" there no
    // pane will ever report.
    // The GPU worker draws at the pane's size (ruling H3), and the
    // program's first mode should be the pane's.
    if (presentation.runningPrimary.includes("kms")) {
      const size = await host.whenKmsDisplaySized(KMS_PRIMARY_CRTC, KMS_DISPLAY_SIZE_WAIT_MS);
      assertCurrent();
      tick(
        size
          ? `display: ${Math.round(size.width)}×${Math.round(size.height)} device px`
          : `display: no size reported within ${KMS_DISPLAY_SIZE_WAIT_MS} ms; ` +
            "the connector keeps its default mode",
      );
    }

    if (initLaunch !== null) {
      // BOOT IDENTITY COMES FROM THE IMAGE — see resolveInitArgv's doc
      // comment for why a caller-supplied argv is ignored rather than
      // rejected.
      const { argv: initArgv, ignoredMessage } = resolveInitArgv(
        requestedDescriptor.boot.argv,
        initLaunch.argv,
      );
      if (ignoredMessage !== null) tick(ignoredMessage);
      tick(`spawning ${initArgv[0]}...`);
      // The init binary lives in the kernel-owned VFS; spawn it by path rather
      // than shipping bytes the kernel already has.
      const { exit: initExit } = await kernel.spawnFromVfs(
        initArgv[0],
        initArgv,
        {
          env: initLaunch.env,
          cwd: initLaunch.cwd,
          uid: initLaunch.uid,
          gid: initLaunch.gid,
          stdin: new Uint8Array(),
        },
      );
      // WHY: spawning crosses the worker boundary. A newer boot may own the
      // host by the time the acknowledgement returns, so do not attach exit
      // handlers to this superseded activation.
      assertCurrent();
      void initExit.then(
        (code) => {
          if (!isCurrent()) return;
          reportInitError(
            host,
            webPaneLabel,
            `${initArgv[0] ?? "init"} exited with code ${code}`,
            tick,
          );
        },
        (err) => {
          if (!isCurrent()) return;
          reportInitError(
            host,
            webPaneLabel,
            `init failed: ${formatErrorSummary(err)}`,
            tick,
          );
        },
      );
    }

    maybeUpdateWebReadiness();

    // ── Input, then the command ─────────────────────────────────────────
    //
    // The old ladder (framebufferTest → sdl2 → espeak → evdev → runScript →
    // the machine's command) named six machines. It collapses to: attach an input
    // source when the image DECLARES it needs one, then run the one command.
    // Attachment has to precede the command because a program that polls
    // /dev/input/event{0,1} misses everything delivered before it starts.
    if (machine.runtime.features.includes("evdev-input")) {
      attachDeclaredInputSource(kernel, machine, tick, host);
    } else {
      // A package activity may open KMS after booting a terminal-only image.
      // Capture only over its real canvas, using the same evdev input path.
      // A program may likewise bind /dev/fb0 after boot without a terminal to
      // read keys from (the retro ROM exchange handler starts the emulator so).
      // On Linux every key reaches the keyboard's evdev device as well as the
      // console, so while the framebuffer canvas holds focus its keys go to
      // /dev/input/event0 too. The framebuffer pane still writes them to the
      // bound program's terminal; a program reads one source or the other.
      attachDeclaredInputSource(kernel, machine, tick, host, KMS_DISPLAY_SELECTOR, ".kframebuffer-canvas");
    }

    if (profile.framebufferTest) {
      // `?fb=test` is an APP-LEVEL DEV TOGGLE, deliberately not expressible
      // in demo.json: it spawns a host-fetched framebuffer probe over
      // whatever machine is booting.
      const fbtestWasmUrl = await optionalBinaryUrl(
        [
          "../../../../../local-binaries/programs/wasm32/fbtest.wasm",
          "../../../../../binaries/programs/wasm32/fbtest.wasm",
        ],
        "fbtest.wasm",
      );
      assertCurrent();
      void spawnLazy(
        kernel,
        "/usr/local/bin/fbtest",
        fbtestWasmUrl,
        ["fbtest"],
        tick,
        assertCurrent,
      );
    } else if (requestedDescriptor.boot.parameters?.runScript !== undefined) {
      if (scriptInput === undefined) {
        // boot.parameters.runScript named an input id that materialization
        // did not produce (typo, or boot.inputs omitted it entirely). The
        // link promised a script; silently continuing without it would
        // misrepresent what the link asked for, so this is a boot error,
        // not just a dmesg note.
        if (!webReadiness.failed) {
          webReadiness.failed = true;
          reportInitError(
            host,
            webPaneLabel,
            `boot-link script failed: boot.parameters.runScript names an ` +
              `unmaterialized input: ${JSON.stringify(runScriptId)}`,
            tick,
            "startup_script",
          );
        }
      } else {
        if (machineShellCommand !== null) {
          // The link wins, matching what the ladder always did — but the
          // machine's own command is not dropped in silence.
          tick(
            "boot-link script replaces the machine's configured command: "
              + machineShellCommand,
          );
        }
        tick("showing and running boot-link script in the initial shell...");
        host.setTerminalSessionPolicy(terminalPolicy);
        // Start even when the terminal pane is hidden. Closing this handle
        // leaves the persistent shell and its foreground program running.
        void host.attachPty().then(pty => pty.close()).catch((err) => {
          tick(`boot-link script failed: ${formatErrorSummary(err)}`);
        });
      }
    } else if (machineShellCommand !== null) {
      const autoCommand = machineShellCommand;
      tick(`running ${autoCommand}...`);
      // A `kms` machine's command is the machine terminal's program, not a
      // child of its shell. On any other machine the terminal's shell runs
      // it. A machine that declares a memory group runs its command there:
      // the terminal's user starts it through `kandelo-memgroup` and so
      // owns the group.
      const started = machine.runtime.features.includes("kms")
        ? host.startMachineProgram(autoCommand, { memoryGroup: true, untilExit: true })
        : host.runShellCommand(autoCommand, { memoryGroup: machine.runtime.memoryGroup !== undefined });
      void started.then(
        // A display machine's program replaced the terminal's shell, so the
        // kernel's exit status is the only report of how it ended.
        (status: number | void) => tick(typeof status === "number"
          ? `${autoCommand} exited with status ${status}`
          : `${autoCommand} exited`),
        (err) => {
          const message = err instanceof Error ? err.message : String(err);
          // A machine whose configured command never returns (an editor, an
          // input logger) trips runShellCommand's own prompt timeout. That is
          // the expected shape for those machines, not a failure.
          tick(
            /timed out waiting for PTY prompt/.test(message)
              ? `${autoCommand} running (long-tail; no further status updates)`
              : `configured command failed: ${message}`,
          );
        },
      );
    }

    if (!webReadiness.failed) {
      tick("ready");
      host.setStatus("running");
    }
    return {
      kernel,
      persistenceIdentity: persistence?.identity ?? null,
      persistenceJournalName: opfsImage?.journalName ?? diskName,
    };
  } catch (err) {
    webReadiness.controller.abort(new BootSuperseded());
    // Before the host took it, the display port is this boot's to close.
    if (!displayPortAttached) displayPort?.close();
    if (kernel) {
      if (isCurrent()) setWebMcpSession(host, null);
      await kernel.destroy().catch(() => {});
      if (err instanceof UnconfirmedPersistentWebBridgeOwnership) {
        throw new UnconfirmedPersistentBridgeQuiescence(kernel, err);
      }
      if (experimentalPersistenceName !== undefined && kernel.hasUnconfirmedKernelQuiescence()) {
        throw new UnconfirmedPersistentKernelQuiescence(kernel, { cause: err });
      }
    }
    throw err;
  }
}

/**
 * Browser specs only: the kgpu GPU worker hooks a spec installs before the
 * page loads (`globalThis.__kandeloSpecGpuTestHooks`), for a kgpu display
 * machine's kernel (`BrowserKernelOptions.gpuTestHooks`). WHY: a desktop's
 * recovery from a GPU reset (Rust GPU slice 7 J5,
 * `desktop_recovers_after_gpu_reset`) can only be shown on a real loss;
 * `loseContextAfter` makes the first GPU worker lose its own WebGL context
 * through `WEBGL_lose_context`, so the worker fails and KgpuHost and the
 * kernel take the ordinary reset and restart path. Nothing is simulated.
 * Off in normal use: only a development build reads it (a production build
 * drops this code), and nothing but a spec's init script sets it.
 */
function specGpuTestHooks(): { gpuTestHooks: { loseContextAfter?: number; capture?: string } } | Record<string, never> {
  if (!import.meta.env.DEV) return {};
  const hooks = (globalThis as { __kandeloSpecGpuTestHooks?: { loseContextAfter?: unknown; capture?: unknown } })
    .__kandeloSpecGpuTestHooks;
  if (hooks === undefined) return {};
  const after = hooks.loseContextAfter;
  if (after !== undefined && (typeof after !== "number" || !Number.isSafeInteger(after) || after < 1)) {
    throw new Error("__kandeloSpecGpuTestHooks.loseContextAfter must be a positive integer");
  }
  // A regression replay's recording (slice 7 J8,
  // scripts/record-kgpu-replays.sh): the GPU worker captures what its
  // executor consumes to this BroadcastChannel.
  const capture = hooks.capture;
  if (capture !== undefined && (typeof capture !== "string" || !/^[\w.-]{1,64}$/.test(capture))) {
    throw new Error("__kandeloSpecGpuTestHooks.capture must be a channel name");
  }
  return { gpuTestHooks: { ...(after === undefined ? {} : { loseContextAfter: after }), ...(capture === undefined ? {} : { capture }) } };
}

/**
 * The pane layout for an image that declares no `presentation` block, derived
 * from what it DOES declare: a readiness probe means a web machine, a
 * display feature means that display's pane.
 */
function genericPresentationForMachine(
  machine: ImageMachine,
  framebufferTest: boolean,
): DemoPresentation {
  if (machine.web !== null) return genericDemoPresentation("web");
  if (machine.runtime.features.includes("kms")) {
    return genericDemoPresentation("kms");
  }
  if (framebufferTest || machine.runtime.features.includes("framebuffer")) {
    return genericDemoPresentation("framebuffer");
  }
  return genericDemoPresentation("terminal");
}

// The element a page marks as a machine's screen, which input capture is
// scoped to: `data-kandelo-display="kms"` on the KMS canvas,
// `data-kandelo-display="framebuffer"` on the framebuffer surface.
const KMS_DISPLAY_SELECTOR = '[data-kandelo-display="kms"]';
const FRAMEBUFFER_DISPLAY_SELECTOR = '[data-kandelo-display="framebuffer"]';

/**
 * Attach a `BrowserInputSource` for an image that declares `evdev-input`.
 *
 * Everything about HOW is derived from the declared feature set, never from a
 * selector an image names: an image must not be able to reach into the app's
 * DOM.
 *
 * - `evdev-input` WITH a display feature: that pane owns the pointer (it
 *   feeds framebuffer-positioned absolute events through `sendPointerAbs`, so
 *   this source's window-relative coordinates would fight it). The wheel
 *   stays on — REL_WHEEL carries no coordinates. Capture is scoped to the
 *   display pane so the dock and sibling panes stay usable.
 * - `evdev-input` ALONE: a global input consumer. Pointer comes from the
 *   window and capture is scoped to the demo stage.
 *
 * KMS uses fixed absolute-axis bounds independent of display modes. Other
 * input consumers use browser-window coordinates, clamped to the image's
 * declared display minimum and republished on resize.
 */
function attachDeclaredInputSource(
  kernel: BrowserKernel,
  machine: ImageMachine,
  tick: (msg: string) => void,
  host: Pick<LiveKernelHost, "reportClipboardPasteFailure">,
  activityDisplaySelector?: string,
  focusedKeyboardSelector?: string,
): void {
  const displaySelector = activityDisplaySelector ?? ( machine.runtime.features.includes("kms")
    ? KMS_DISPLAY_SELECTOR
    : machine.runtime.features.includes("framebuffer")
    ? FRAMEBUFFER_DISPLAY_SELECTOR
    : null);
  // KMS uses a stable virtual-tablet range, independent of display pixels.
  // Consumers cache absinfo at open; changing it on resize breaks input.
  const kms = displaySelector === KMS_DISPLAY_SELECTOR;
  const dims = () => kms
    ? { width: ABSOLUTE_POINTER_EXTENT, height: ABSOLUTE_POINTER_EXTENT }
    : {
      width: Math.max(window.innerWidth, machine.display?.minWidth ?? 0),
      height: Math.max(window.innerHeight, machine.display?.minHeight ?? 0),
    };
  tick("attaching input source...");
  kernel.attachInputSource(
    // Bound to the window for global reach; `shouldCapture` is what keeps the
    // host controls usable outside the rendering canvas.
    // KMS captures the canvas rather than its surrounding UI. See
    // demoSurfaceCaptureGate.
    new BrowserInputSource(window, {
      ...(displaySelector === null ? {} : { pointer: false }),
      wheel: true,
      ...(kms ? {} : {
        onResize: () => {
          const { width, height } = dims();
          kernel.setInputCanvasDims(width, height);
        },
      }),
      shouldCapture: withFocusedKeyboard(
        demoSurfaceCaptureGate(
          () => document.querySelector(displaySelector ?? "main"),
        ),
        focusedKeyboardSelector,
      ),
      // `clipboard`: the image runs an agent on /dev/kandelo/clipboard, so a
      // browser paste over the machine becomes the guest's selection before
      // the paste chord is delivered. A failure is shown, not swallowed.
      ...(machine.runtime.features.includes("clipboard")
        ? {
          paste: {
            // The log names lengths and outcomes, never the pasted text.
            offer: async (text: string) => {
              const result = await kernel.offerClipboardText(text);
              countUsage("clipboard.paste", { result: result.ok ? "ok" : result.reason });
              tick(
                `clipboard: paste of ${text.length} characters `
                  + (result.ok
                    ? `delivered to the guest (offer ${result.seq})`
                    : `failed: ${result.reason}`
                      + (result.errno === undefined ? "" : ` (errno ${result.errno})`)),
              );
              return result;
            },
            onFailure: (failure) => host.reportClipboardPasteFailure(failure),
            onNoPaste: () =>
              tick("clipboard: paste chord produced no browser paste event; sent as keys"),
          },
          // Copy-out: a copy chord over the machine puts the guest's next
          // selection on the host clipboard. Nothing copied in time (Ctrl+C
          // in a terminal is SIGINT) leaves the host clipboard as it was.
          copy: {
            onCopyGesture: () => {
              const copied = startHostClipboardCopyOut(() => kernel.waitForGuestClipboardText());
              copied.then(
                (text) => {
                  countUsage("clipboard.copy");
                  tick(`clipboard: copied ${text.length} characters to the host`);
                },
                (error: unknown) => tick(
                  `clipboard: copy chord copied nothing to the host (${
                    error instanceof CopyOutFailure ? error.reason : String(error)})`,
                ),
              );
              return copied;
            },
          },
        }
        : {}),
    }),
    dims(),
  );
}









/**
 * Also capture keys while focus is inside `selector`'s element. Only keys:
 * that surface's own pane owns its pointer.
 */
function withFocusedKeyboard(
  gate: (e: Event) => boolean,
  selector: string | undefined,
): (e: Event) => boolean {
  if (selector === undefined) return gate;
  return (e) => {
    if (gate(e)) return true;
    if (e.type !== "keydown" && e.type !== "keyup") return false;
    const active = document.activeElement;
    return active !== null && document.querySelector(selector)?.contains(active) === true;
  };
}

interface LoadedVfsImage {
  imageBytes: ArrayBuffer;
  imageUrl?: string;
  lazyAssets?: ImageOwnedRuntimeLazyAssets;
  positionedSource?: StagedSourceImage;
}

function imageSourceDirectory(source: string | undefined): string | undefined {
  if (!source) return undefined;
  const url = new URL(source, location.href);
  return url.protocol === "https:" || url.protocol === "http:" ? new URL(".", url).href : undefined;
}

function referenceIdentity(image: LoadedVfsImage): string {
  if (image.positionedSource) {
    const digest = image.positionedSource.integrity.imageSha256;
    if (!digest) throw new Error("The reference image lacks a whole-image identity");
    return `vfs-sha256:${digest}`;
  }
  const digest = Array.from(sha256(new Uint8Array(image.imageBytes)), byte => byte.toString(16).padStart(2, "0")).join("");
  return `download-sha256:${digest}`;
}

/**
 * Incremental state of the root image load, for the boot screen's progress
 * bar. `totalBytes` is absent when no authenticated size is available.
 */
type VfsImageProgressReport = (report: {
  loadedBytes: number;
  totalBytes?: number;
  status: "loading" | "complete" | "error";
  error?: string;
  operation?: "download" | "import" | "mount";
  decompression?: ImageDecompressionProgress;
}) => void;

/**
 * Fetch the root image for `profile`, reporting byte progress as it lands.
 *
 * Each of the three sources knows its own size differently: a Pages product
 * and a protected candidate both carry an authenticated decoded size, while a
 * user-supplied `?vfs=` URL has none and falls back to `Content-Length` only
 * when the response is identity-encoded.
 */
async function loadVfsImage(
  profile: LiveProfile,
  reportProgress: VfsImageProgressReport,
  persistentInstall?: string,
): Promise<LoadedVfsImage> {
  if (profile.candidateEvidence !== undefined) {
    if (profile.candidateVfsPlacement === undefined) {
      throw new Error("candidate evidence VFS lacks its Pages placement boundary");
    }
    const off = profile.candidateVfsPlacement.subscribeProgress(reportProgress);
    try {
      return { imageBytes: await profile.candidateVfsPlacement.bytes() };
    } finally {
      off();
    }
  }
  if (profile.vfsSource !== undefined && CANONICAL_PAGES_VFS_LOADER !== undefined) {
    const productId = profile.vfsSource.productId;
    const off = CANONICAL_PAGES_VFS_LOADER.subscribeProgress((progress) => {
      if (progress.id !== productId) return;
      reportProgress(progress);
    });
    try {
      if (persistentInstall) {
        const stagingDirectory = await browserPersistenceDirectory(persistentInstall);
        const activation = await CANONICAL_PAGES_VFS_LOADER.activatePositioned(productId, stagingDirectory);
        return {
          imageBytes: new ArrayBuffer(0),
          imageUrl: activation.imageUrl,
          positionedSource: activation.source,
          lazyAssets: activation.lazyAssets === undefined
            ? undefined
            : Object.freeze({ ...activation.lazyAssets }),
        };
      }
      const activation = await CANONICAL_PAGES_VFS_LOADER.activate(productId);
      return {
        imageBytes: activation.imageBytes.slice(0),
        imageUrl: activation.imageUrl,
        lazyAssets:
          activation.lazyAssets === undefined
            ? undefined
            : Object.freeze({ ...activation.lazyAssets }),
      };
    } finally {
      off();
    }
  }
  const localImageId = profile.localImageComputerId;
  const operation = localImageId === undefined ? "download" : "import";
  const label = imageLabel(profile);
  try {
    const stagingDirectory = persistentInstall
      ? await browserPersistenceDirectory(persistentInstall)
      : undefined;
    let response: Response;
    let imageUrl: string | undefined;
    if (localImageId !== undefined) {
      if (!persistentInstall) throw new Error("A local disk image requires a browser computer");
      const file = await readBrowserComputerLocalImage(localImageId);
      response = new Response(file, { headers: { "Content-Length": String(file.size) } });
    } else {
      const vfsUrl = await resolveProfileVfsUrl(profile);
      response = await fetch(vfsUrl).then(failOn(label));
      imageUrl = response.url || vfsUrl;
    }
    if (persistentInstall) {
      let loadedBytes = 0;
      let totalBytes: number | undefined;
      let decompression: ImageDecompressionProgress | undefined;
      const publish = (status: "loading" | "complete") => reportProgress({
        loadedBytes, totalBytes, decompression, status, operation,
      });
      const source = await stageRawVfsSourceImage(response, (loaded, total) => {
        loadedBytes = loaded;
        totalBytes = total;
        publish("loading");
      }, stagingDirectory, undefined, (progress) => {
        decompression = progress;
        publish("loading");
      });
      publish("complete");
      return { imageBytes: new ArrayBuffer(0), positionedSource: source, imageUrl };
    }
    const bytes = await readStreamedBody(
      response,
      label,
      (loadedBytes, totalBytes) =>
        reportProgress({ loadedBytes, totalBytes, status: "loading" }),
    );
    reportProgress({
      loadedBytes: bytes.byteLength,
      totalBytes: bytes.byteLength,
      status: "complete",
    });
    return { imageBytes: bytes.buffer as ArrayBuffer, imageUrl };
  } catch (error) {
    reportProgress({
      loadedBytes: 0,
      status: "error",
      operation,
      error: formatErrorSummary(error),
    });
    throw error;
  }
}

async function resolveProfileVfsUrl(profile: LiveProfile): Promise<string> {
  if (profile.vfsSource) return resolveVfsProductUrl(profile.vfsSource);
  if (profile.vfsUrl) return profile.vfsUrl;
  throw new Error("this boot descriptor names no VFS image to load");
}

/** What to call this image in a boot log or a failure. Never a machine id:
 *  the machine is not known until the image has been read. */
function imageLabel(profile: LiveProfile): string {
  if (profile.productId !== null) return `${profile.productId} image`;
  if (profile.localImageComputerId !== undefined) return profile.descriptor.title;
  if (!profile.vfsUrl) return "Disk image";
  const name = new URL(profile.vfsUrl, location.href).pathname.split("/").pop();
  return name || "Disk image";
}


async function reportTcpListener(
  kernel: BrowserKernel,
  pid: number,
  port: number,
  tick: (msg: string) => void,
  isCurrent: () => boolean,
): Promise<void> {
  const processName = await processNameForPid(kernel, pid).catch(() => null);
  if (!isCurrent()) return;
  tick(`${processName ?? "service"} listening on :${port}`);
}

async function processNameForPid(
  kernel: BrowserKernel,
  pid: number,
): Promise<string | null> {
  if (pid <= 0) return null;
  const proc = (await kernel.enumProcs()).find((entry) => entry.pid === pid);
  if (!proc) return null;
  const comm = proc.comm.trim();
  if (comm && !comm.startsWith("[")) return comm;
  const arg0 = basename(proc.cmdline.trim().split(/\s+/)[0] ?? "").trim();
  return arg0 && !arg0.startsWith("[") ? arg0 : null;
}

function basename(path: string): string {
  const idx = path.lastIndexOf("/");
  return idx < 0 ? path : path.slice(idx + 1);
}

async function spawnLazy(
  kernel: BrowserKernel,
  path: string,
  url: string,
  argv: string[],
  tick: (msg: string) => void,
  assertCurrent: () => void,
): Promise<void> {
  try {
    tick(`fetching ${argv[0]}...`);
    const bytes = await fetch(url)
      .then(failOn(argv[0]))
      .then((r) => r.arrayBuffer());
    assertCurrent();
    tick(`spawning ${argv[0]}...`);
    await kernel.spawn(bytes, argv, {
      env: FBTEST_ENV,
      cwd: DEMO_HOME,
      uid: DEMO_UID,
      gid: DEMO_GID,
    });
    assertCurrent();
    tick(`${argv[0]} exited`);
  } catch (err) {
    tick(
      `${argv[0]} failed: ${formatErrorSummary(err)}`,
    );
  }
}

function maybeMarkWebReady(
  host: LiveKernelHost,
  web: DemoWebConfig | null,
  label: string,
  requiredServices: Set<string>,
  seenPorts: Set<number>,
  bridgeSent: boolean,
  appPrefix: string,
  readiness: WebReadinessState,
  dinitBootTracker: DinitBootStatusTracker,
  tick: (msg: string) => void,
  isCurrent: () => boolean,
): void {
  if (web === null || !isCurrent() || readiness.controller.signal.aborted) return;
  if (readiness.failed) return;
  const portsReady = web.requiredPorts.every((p) => seenPorts.has(p));
  const servicesReady = [...requiredServices].every((serviceName) =>
    dinitBootTracker.hasSucceeded(serviceName),
  );
  if (!portsReady || !servicesReady || !bridgeSent) return;
  const readyMessage = web.probeHttp
    ? "HTTP bridge ready"
    : "Service stack ready";
  if (readiness.ready) {
    if (!isCurrent()) return;
    host.setWebPreview({
      label,
      url: appPrefix,
      port: HTTP_PORT,
      status: "running",
      message: readyMessage,
    });
    return;
  }
  if (!web.probeHttp) {
    readiness.ready = true;
    tick("Web preview ready");
    host.setWebPreview({
      label,
      url: appPrefix,
      port: HTTP_PORT,
      status: "running",
      message: readyMessage,
    });
    return;
  }
  if (readiness.probing) return;
  readiness.probing = true;
  const probeUrl = previewUrlForPath(appPrefix, web.probePath ?? "/");
  host.setWebPreview({
    label,
    url: appPrefix,
    port: HTTP_PORT,
    status: "starting",
    message: web.probePath
      ? "Waiting for application readiness"
      : "Waiting for HTTP response",
  });
  void waitForHttpPreview(probeUrl, 90_000, {
    requireOk: Boolean(web.probePath),
    signal: readiness.controller.signal,
  })
    .then(
      () => {
        if (!isCurrent() || readiness.failed || readiness.controller.signal.aborted) return;
        readiness.ready = true;
        tick("HTTP preview ready");
        host.setWebPreview({
          label,
          url: appPrefix,
          port: HTTP_PORT,
          status: "running",
          message: "HTTP bridge ready",
        });
      },
      (err) => {
        if (!isCurrent() || readiness.controller.signal.aborted) return;
        const message = formatErrorSummary(err);
        host.setWebPreview({
          label,
          url: appPrefix,
          port: HTTP_PORT,
          status: "error",
          message: "HTTP preview did not become ready",
        });
        tick(`HTTP preview readiness failed: ${message}`);
      },
    )
    .finally(() => {
      if (!isCurrent()) return;
      readiness.probing = false;
    });
}

function previewUrlForPath(appPrefix: string, path: string): string {
  const root = new URL(appPrefix, window.location.href);
  const normalized = path.startsWith("/") ? path.slice(1) : path;
  return new URL(normalized || ".", root).href;
}

function envRecord(env: string[]): Record<string, string> {
  return Object.fromEntries(
    env.map((kv) => {
      const idx = kv.indexOf("=");
      return [kv.slice(0, idx), kv.slice(idx + 1)];
    }),
  );
}

/**
 * The machine's real descriptor, built from the image that is booting.
 *
 * Identity, features, caps, requested memory, and the init argv all come out
 * of `/etc/kandelo/demo.json`. The caller's descriptor contributes only the
 * mounts it named (which image to boot) — never what the machine is.
 */
function descriptorForMachine(
  profile: LiveProfile,
  machine: ImageMachine,
  title: string,
  requestedDescriptor: BootDescriptor,
): BootDescriptor {
  const identity = machine.identity;
  const init = machine.init === null ? null : initLaunchForMachine(machine.init);
  return {
    version: 1,
    id: machine.profileId || profile.descriptor.id,
    title,
    // The ABI this build speaks, computed here rather than restated by every
    // image: the binaries' own `__abi_version` check is what actually
    // enforces compatibility, so a declared string could only agree or lie.
    base: `kandelo:shell@abi${ABI_VERSION}`,
    runtime: {
      arch: "wasm32",
      kernel: "kernel@local",
      memoryPages: machine.runtime.requests.memoryPages
        ?? HOST_DEFAULT_DESCRIPTOR_MEMORY_PAGES,
      features: ["shared-array-buffer", "pty", ...machine.runtime.features],
      time: "real",
    },
    packages: identity?.packages ?? [],
    mounts: requestedDescriptor.mounts,
    boot: init === null
      ? profile.descriptor.boot
      : {
        argv: init.argv,
        cwd: init.cwd,
        env: envRecord(init.env),
        uid: init.uid,
        gid: init.gid,
      },
    // No `caps`: the machine declares no capability the host enforces, and a
    // flag that reads like a sandbox control but gates nothing is worse than
    // an absent one.
  };
}

/**
 * The gallery listing: one item per curated roster entry, in roster order.
 *
 * Membership comes from `gallery-roster.json`; every displayed byte comes
 * from the named product's own tracked `demo.json`. The app supplies neither.
 * An entry whose product cannot be resolved, is not served here, or has not
 * been built is still LISTED — `resolveEntryAvailability` names the specific
 * boundary, and `resolveVfsImageUrl` rejects with that same reason instead of
 * a generic "not built".
 */
function liveGalleryItems(): GalleryItem[] {
  return [
    ...partialGalleryItems(),
    ...GALLERY_ROSTER.entries.flatMap((entry) => {
      const item = galleryItemForRosterEntry(entry);
      return item === null ? [] : [item];
    }),
  ];
}

/** The partial image's absolute URL, or null when none is built here. */
function partialImageUrl(): string | null {
  return PARTIAL_IMAGE === null ? null : new URL(PARTIAL_IMAGE.imageUrl, location.href).href;
}

/** Whether `vfsUrl` names this worktree's partial image. */
function isPartialImageUrl(vfsUrl: string | null | undefined): boolean {
  if (PARTIAL_IMAGE === null || !vfsUrl) return false;
  try {
    const requested = withoutUrlHash(vfsUrl);
    return requested === partialImageUrl() ||
      requested === new URL(PARTIAL_IMAGE.legacyImageUrl, location.href).href;
  } catch {
    return false;
  }
}

/**
 * The worktree's partial image as its own gallery entries, listed first. Its
 * machines and activities come from the image itself (the demo.json it
 * bakes), and the default machine's summary says what it is: a development
 * build carrying only the named packages, rebuilt rather than cached.
 */
function partialGalleryItems(): GalleryItem[] {
  if (PARTIAL_IMAGE === null) return [];
  const config = PARTIAL_IMAGE.demoConfig as KandeloDemoConfig;
  validateKandeloDemoConfig(config);
  const { manifest } = PARTIAL_IMAGE;
  const defaultProfileId = resolveDefaultProfileId(config);
  const named = manifest.packages.length === 0 ? "the base only" : manifest.packages.join(", ");
  const image = {
    id: `partial-${manifest.image}`,
    title: `Partial ${manifest.image}`,
    defaultProfileId,
  };
  // Every machine the image itself declares, default first: the image's
  // demo.json already holds only the profiles its packages can run.
  const profileIds = Object.keys(config.profiles ?? {})
    .sort((left, right) => Number(right === defaultProfileId) - Number(left === defaultProfileId));
  return profileIds.flatMap((profileId): GalleryItem[] => {
    const identity = resolveDemoIdentity(config, profileId);
    if (identity === null) return [];
    const init = resolveDemoInit(config, profileId);
    const isDefault = profileId === defaultProfileId;
    const item: GalleryItem = {
      id: profileId,
      image,
      title: isDefault ? `Partial ${manifest.image} + ${named}` : identity.title,
      summary: isDefault
        ? `Built in this worktree by ./run.sh partial: the rootfs base plus ${named}. `
          + `Activities: ${manifest.activities.join(", ")}. `
          + "Never cached; a rebuild resets this machine's saved state."
        : identity.summary,
      base: `kandelo:shell@abi${ABI_VERSION}`,
      packages: manifest.packages,
      bootCommand: (init === null ? null : initLaunchForMachine(init))?.argv
        ?? DEFAULT_LOGIN_SESSION_ARGV,
      vfsImageUrl: partialImageUrl()!,
      accent: identity.accent,
      glyph: identity.glyph,
      estimatedUrlBytes: 0,
    };
    item.estimatedUrlBytes = JSON.stringify(item).length;
    return [item];
  });
}

function galleryItemForRosterEntry(entry: RosterEntry): GalleryItem | null {
  const config = TRACKED_DEMO_CONFIG_BY_PRODUCT[entry.product];
  const identity = config === undefined
    ? null
    : resolveDemoIdentity(config, entry.profile);
  if (config === undefined || identity === null) {
    // No tracked machine metadata means nothing truthful to display. Log the
    // gap rather than inventing a title for a machine the repo does not
    // describe.
    console.warn(
      `gallery roster entry ${entry.product}/${entry.profile} has no tracked`
        + ` demo-config identity; it cannot be listed`,
    );
    return null;
  }
  const availability = galleryEntryAvailability(entry);
  const source = galleryProductSource(entry.product);
  const init = resolveDemoInit(config, entry.profile);
  // A `shellCommand` machine has no pid 1 of its own, so `initLaunchForMachine`
  // answers null and the listing shows the login session it really boots —
  // the command runs in that session, after it.
  const bootCommand = (init === null ? null : initLaunchForMachine(init))?.argv
    ?? DEFAULT_LOGIN_SESSION_ARGV;
  const eagerUrl = source !== undefined && source.kind === "url"
    ? new URL(source.url, location.href).href
    : undefined;
  const item: GalleryItem = {
    id: entry.profile,
    image: {
      id: entry.product,
      title: config.image?.title ?? resolveDemoIdentity(config, resolveDefaultProfileId(config) ?? entry.profile)?.title ?? entry.product,
      defaultProfileId: resolveDefaultProfileId(config),
    },
    title: identity.title,
    summary: identity.summary,
    base: `kandelo:shell@abi${ABI_VERSION}`,
    packages: identity.packages ?? [],
    bootCommand,
    ...(eagerUrl === undefined ? {} : { vfsImageUrl: eagerUrl }),
    accent: identity.accent,
    glyph: identity.glyph,
    estimatedUrlBytes: 0,
  };
  item.estimatedUrlBytes = JSON.stringify(item).length;
  if (eagerUrl === undefined) {
    item.resolveVfsImageUrl = async () => {
      if (availability.state !== "available" || source === undefined) {
        throw new Error(
          availability.reason
            ?? `product ${JSON.stringify(entry.product)} cannot be launched here`,
        );
      }
      return new URL(await resolveVfsProductUrl(source), location.href).href;
    };
  }
  return item;
}

/** The interactive login session an image boots when it declares no `init`.
 *  Display-only: the actual session is the image's own terminal-session
 *  contract, which the kernel starts from `/etc/kandelo/terminal-session.json`. */
const DEFAULT_LOGIN_SESSION_ARGV = ["bash", "-l", "-i"];

/**
 * Whether a roster entry can be launched in THIS deployment, expressed with
 * the shared availability model so the reason names a specific boundary.
 */
function galleryEntryAvailability(entry: RosterEntry): EntryAvailability {
  const source = galleryProductSource(entry.product);
  if (source === undefined) {
    return resolveEntryAvailability(entry, {
      known: false,
      servedHere: false,
      built: false,
    });
  }
  if (CANONICAL_PAGES_VFS_PRODUCTS !== null) {
    const served = CANONICAL_PAGES_VFS_PRODUCTS.some(
      (product) => product.id === source.productId,
    );
    return resolveEntryAvailability(entry, {
      known: true,
      servedHere: served,
      built: served,
    });
  }
  return resolveEntryAvailability(entry, {
    known: true,
    servedHere: true,
    built: localProductArtifactExists(source),
    buildCommand: localProductBuildCommand(source),
  });
}

function localProductArtifactExists(source: VfsProductSource): boolean {
  if (source.kind === "url") return true;
  if (source.kind === "optional-demo") {
    return optionalDemoVfsIsBuilt(source.image);
  }
  if (source.productId === "browser-main-shell") return shellVfsUrl !== null;
  return source.relPaths.some((relPath) => relPath in OPTIONAL_BINARY_URLS);
}

function localProductBuildCommand(source: VfsProductSource): string | undefined {
  if (source.kind === "url") return undefined;
  if (source.productId === "browser-main-shell") return "./run.sh local-build";
  return source.kind === "optional-demo"
    ? "./run.sh local-build"
    : "./run.sh build programs";
}

/** Resolve a product's image URL through whichever channel serves it here. */
async function resolveVfsProductUrl(source: VfsProductSource): Promise<string> {
  if (source.kind === "url") {
    if (CANONICAL_PAGES_VFS_LOADER === undefined) return source.url;
    return (await CANONICAL_PAGES_VFS_LOADER.resolve(source.productId)).imageUrl;
  }
  if (source.kind === "optional-demo") {
    return resolveOptionalDemoVfsUrl(
      source.image,
      undefined,
      undefined,
      CANONICAL_PAGES_VFS_LOADER === undefined
        ? undefined
        : async () => (await CANONICAL_PAGES_VFS_LOADER.resolve(source.productId)).imageUrl,
    );
  }
  if (CANONICAL_PAGES_VFS_LOADER !== undefined) {
    return (await CANONICAL_PAGES_VFS_LOADER.resolve(source.productId)).imageUrl;
  }
  return optionalBinaryUrl(source.relPaths, source.label);
}

async function resolveTrustedVfsProductUrl(
  source: VfsProductSource,
): Promise<string> {
  if (CANONICAL_PAGES_VFS_LOADER !== undefined) {
    return (await CANONICAL_PAGES_VFS_LOADER.resolve(source.productId)).imageUrl;
  }
  return resolveVfsProductUrl(source);
}

/**
 * Match a `?vfs=` URL against the products whose URL this page already knows
 * without resolving anything. Fails closed: an ambiguous or absent match
 * returns `null`, which only defers to the authoritative asynchronous match.
 *
 * Fragments name a profile, not a file, so they are excluded from the
 * comparison exactly as `matchTrustedVfsSourceId` excludes them.
 */
function eagerProductIdForVfsUrl(vfsUrl: string): GalleryProductId | null {
  let requested: string;
  try {
    requested = withoutUrlHash(vfsUrl);
  } catch {
    return null;
  }
  const matches = (Object.keys(VFS_PRODUCTS) as GalleryProductId[]).filter(
    (productId) => {
      const source = VFS_PRODUCTS[productId];
      return source.kind === "url" && withoutUrlHash(source.url) === requested;
    },
  );
  return matches.length === 1 ? matches[0] : null;
}

function withoutUrlHash(rawUrl: string): string {
  const url = new URL(rawUrl, location.href);
  url.hash = "";
  return url.href;
}

/**
 * Which product, if any, a `?vfs=` URL is. Used only to pick host policy
 * (capacity, Pages activation) — never to decide what machine boots.
 */
async function matchTrustedVfsProductId(
  vfsUrl: string,
): Promise<GalleryProductId | null> {
  return matchTrustedVfsSourceId(
    vfsUrl,
    (Object.keys(VFS_PRODUCTS) as GalleryProductId[]).map((id) => ({
      id,
      resolveVfsImageUrl: () => resolveTrustedVfsProductUrl(VFS_PRODUCTS[id]),
    })),
  );
}









function failOn(label: string): (r: Response) => Response {
  return (r) => {
    if (!r.ok)
      throw new Error(`fetch failed for ${label}: ${r.status} ${r.statusText}`);
    return r;
  };
}

function kib(bytes: number): string {
  return `${(bytes / 1024).toFixed(0)} KiB`;
}
