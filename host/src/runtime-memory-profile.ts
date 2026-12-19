/**
 * Host memory-reservation budgets.
 *
 * WHY THIS EXISTS — a declared ceiling is a spent resource, not a free upper
 * bound. WebKit/JavaScriptCore charges a shared `WebAssembly.Memory`'s
 * `maximum` and a growable `SharedArrayBuffer`'s `maxByteLength` against one
 * process-wide reservation pool at ALLOCATION time, whether or not a single
 * page is ever touched. When the pool is exhausted the constructor throws
 * `Out of memory` — long before real memory pressure, and with no way to
 * recover except declaring smaller ceilings.
 *
 * Measured on the iOS 27 Simulator (iPhone 16 Pro, Safari 27 / WebKit
 * 605.1.15) on 2026-09-23, with host-side RSS sampling as a control:
 *
 * | held                                   | ceiling that fit |
 * |----------------------------------------|------------------|
 * | growable SharedArrayBuffers only       | ~16 GiB          |
 * | shared WebAssembly.Memory only         | ~4-6 GiB         |
 * | both (any shared wasm memory present)  | **~6 GiB**       |
 *
 * Resident memory stayed under 235 MiB while ~6 GiB of ceilings were held, so
 * the limit is reservation accounting, not physical memory. Plain
 * (non-growable) SharedArrayBuffers are not charged this way.
 *
 * A Kandelo machine declaring 1 GiB per process, 1 GiB for the kernel, and
 * 1 GiB for the root filesystem spends most of that pool on a single boot, so
 * the second machine in a page cannot allocate. V8 (Chrome, Node) reserves
 * address space lazily and has no comparable pool, which is why this only
 * surfaces on Safari and Bun.
 *
 * These profiles are honest resource budgets, not per-demo special cases: a
 * machine that does not fit its host's budget must fail visibly rather than be
 * papered over.
 */

import {
  DEFAULT_KERNEL_MAX_PAGES,
  DEFAULT_MAX_PAGES,
  WASM_PAGE_SIZE,
} from "./constants";
import {
  MAX_KERNEL_IO_BUDGET_BYTES,
  MAX_REPORTABLE_TRANSFER_BYTES,
  WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
  WPK_FORK_RESUME_MODULE_MAX_PAGES,
} from "./generated/abi";
import { GPU_EXECUTOR_MAX_PAGES } from "./kgpu/protocol";
import { isJavaScriptCoreUserAgent } from "./user-agent";

/**
 * The kgpu executor memory's declared ceiling, in bytes: one per running GPU
 * worker. The executor's memory is private (not shared), but its maximum is
 * still a declared ceiling, so it is budgeted here like the others. 16 MiB is
 * about four times the executor's worst-case slice-1 working set; see
 * `GPU_EXECUTOR_MAX_PAGES` (kgpu/protocol.ts) for the arithmetic. A machine
 * runs at most one GPU worker, started only when a guest first renders.
 */
export const GPU_EXECUTOR_RESERVATION_BYTES = GPU_EXECUTOR_MAX_PAGES * 65536;

/** The fork-resume generator's ceiling before its share for the resume map. */
export const FORK_RESUME_GENERATOR_BASE_BYTES = 64 * 1024 * 1024;

/**
 * The fork-resume generator memory's declared ceiling, in 64 KiB pages, for
 * a program whose resume map is `mapBytes` long. One per process worker that
 * has resumed an on-demand program (`kandelo.fork-resume.v1`): a forking
 * parent resumes after each of its forks and its children resume at birth,
 * and each keeps its generator for reuse. The memory is private, but its
 * maximum is still a declared ceiling, so it is budgeted here.
 *
 * The generator keeps the encoded map, a small index of it and each
 * function's type, and indexing briefly holds a second copy of the map: 4
 * bytes per map byte. The rest covers generating, whose working set grows
 * with the largest function body on the stack, measured at 100 to 190 bytes
 * per body byte (peaks of 8.8 MB for bash and 31.5 MB for an 11 MB CPython
 * build over every site), so 64 MiB covers bodies up to about 300 KB, the
 * largest in rustc. A larger body makes the generator trap, and the host
 * reports the trap with its memory use. The program's own size does not
 * count: the generator reads it through `fr_read` instead of holding it.
 *
 * Provisional: 64 MiB is a starting value for both profiles, not a
 * measurement of what a constrained host can afford
 * (docs/plans/2026-12-18-on-demand-fork-resume-design.md, "Risks and open
 * questions").
 */
export function forkResumeGeneratorMaxPages(mapBytes: number): number {
  if (!Number.isSafeInteger(mapBytes) || mapBytes < 0) {
    throw new Error(`invalid resume map size: ${mapBytes}`);
  }
  const needed = Math.ceil((FORK_RESUME_GENERATOR_BASE_BYTES + 4 * mapBytes) / WASM_PAGE_SIZE);
  return Math.min(
    WPK_FORK_RESUME_MODULE_MAX_PAGES,
    Math.max(WPK_FORK_RESUME_MODULE_INITIAL_PAGES, needed),
  );
}

export interface RuntimeMemoryProfile {
  /** Stable identifier, surfaced in diagnostics so the choice is visible. */
  readonly id: "desktop" | "constrained";
  /** Per-process wasm address-space ceiling, in 64 KiB pages. */
  readonly processMaxPages: number;
  /**
   * Kernel wasm address-space ceiling, in 64 KiB pages.
   *
   * This is also the filesystem budget: the kernel owns `/` and the tmpfs
   * scratch mounts, so every byte a guest writes, every lazy archive the host
   * fetches (kept whole, with the members extracted from it, for the life of
   * the machine) and the kernel's own heap share this one memory. The boot
   * image's own file bodies are not copied in; the kernel reads them from the
   * host through `host_image_read` until a guest modifies them.
   */
  readonly kernelMaxPages: number;
  /**
   * How many worker processes a pre-forking service should start.
   *
   * A pool like php-fpm's `pm.max_children` claims that many process address
   * spaces at once, each charged at `processMaxPages`. When the pool does not
   * fit, the service does not degrade gracefully: php-fpm's master SIGTERMs
   * the children it did start and exits, taking the demo's init tree with it.
   * Sizing the pool to the host is what keeps that from happening.
   */
  readonly preforkServiceProcesses: number;
  /**
   * Bytes all of a machine's memory groups together may reserve.
   *
   * The kernel creates groups and charges each one's whole budget against
   * this total when the group is created. A group's backing is one shared
   * memory whose declared maximum is the group's budget; it is constructed
   * at the group's first launch. JavaScriptCore commits that maximum at
   * construction, so on WebKit this is real reservation once groups run.
   */
  readonly memoryGroupTotalBytes: number;
  /** Most memory groups a machine may have at once. */
  readonly memoryGroupMaximumGroups: number;
}

export function selectKernelMaxPages(requested: number | undefined, ceiling = DEFAULT_KERNEL_MAX_PAGES): number {
  if (requested === undefined) return ceiling;
  if (!Number.isSafeInteger(requested) || requested <= 0 || requested > ceiling) {
    throw new RangeError(`kernelMaxPages must be a positive integer no greater than ${ceiling}`);
  }
  return requested;
}

export function selectRootfsMetadataBytes(requested: number | undefined, kernelMaxPages?: number): number {
  const pages = selectKernelMaxPages(kernelMaxPages);
  const ceiling = Math.min(64 * 1024 * 1024, Math.floor(pages * WASM_PAGE_SIZE / 8));
  if (requested === undefined) return ceiling;
  if (!Number.isSafeInteger(requested) || requested <= 0 || requested > ceiling) {
    throw new RangeError(`rootfsMetadataBytes must be a positive integer no greater than ${ceiling}`);
  }
  return requested;
}

export function selectRootfsJournalStateBytes(kernelMaxPages?: number): number {
  return Math.min(32 * 1024 * 1024, Math.floor(selectKernelMaxPages(kernelMaxPages) * WASM_PAGE_SIZE / 8));
}

export function selectRootfsIoBytes(kernelMaxPages?: number): number {
  // WHY: I/O admission owns retained mapping baselines and forked child state,
  // as well as cache/scratch. Bound it by the existing kernel ceiling; this
  // allowance neither allocates memory now nor enlarges a Wasm Memory maximum.
  return Math.min(MAX_KERNEL_IO_BUDGET_BYTES, Math.floor(selectKernelMaxPages(kernelMaxPages) * WASM_PAGE_SIZE / 8));
}

export function selectRootfsHostMetadataBytes(kernelMaxPages?: number): number {
  return Math.min(16 * 1024 * 1024, Math.floor(selectKernelMaxPages(kernelMaxPages) * WASM_PAGE_SIZE / 8));
}

export function selectVfsFileReadBytes(requested?: number, kernelMaxPages?: number): number {
  const ceiling = Math.min(MAX_REPORTABLE_TRANSFER_BYTES, selectKernelMaxPages(kernelMaxPages) * WASM_PAGE_SIZE);
  if (requested === undefined) return Math.min(64 * 1024 * 1024, Math.floor(ceiling / 4));
  if (!Number.isSafeInteger(requested) || requested <= 0 || requested > ceiling) {
    throw new RangeError(`maxVfsFileReadBytes must be a positive integer no greater than ${ceiling}`);
  }
  return requested;
}

/**
 * Engines that reserve address space lazily. Preserves the ceilings Kandelo
 * has always declared; nothing here is charged until pages are touched.
 */
export const DESKTOP_MEMORY_PROFILE: RuntimeMemoryProfile = {
  id: "desktop",
  processMaxPages: DEFAULT_MAX_PAGES,
  kernelMaxPages: DEFAULT_KERNEL_MAX_PAGES,
  preforkServiceProcesses: 6,
  // Starting values, not measurements. One desktop group of 512 MiB (the
  // budget the app passed by hand before the kernel owned groups) fits twice.
  memoryGroupTotalBytes: 1024 * 1024 * 1024,
  memoryGroupMaximumGroups: 8,
};

/**
 * Budget for hosts with a small reservation pool (measured: ~6 GiB on iOS
 * Safari once any shared wasm memory exists).
 *
 * 256 MiB per process is the ceiling several browser demo profiles already
 * select by hand for WebKit. The kernel gets 768 MiB because it holds the
 * filesystem's writable state as well as its heap (see `kernelMaxPages`):
 * that is the growth ceiling the largest shipped images (wordpress, lamp)
 * record, and it was the separate filesystem budget when the filesystem lived
 * in its own shared buffer beside a 256 MiB kernel. Folding the two keeps the
 * capacity and lowers the declared total from 1 GiB to 768 MiB. Checked on
 * the iOS 27 Simulator (iPhone 16 Pro, 2026-10-08) with the kernel-owned
 * filesystem: the lamp, nginx-php, wordpress-sqlite and quake machines each
 * booted in turn in one Safari session.
 */
export const CONSTRAINED_MEMORY_PROFILE: RuntimeMemoryProfile = {
  id: "constrained",
  processMaxPages: 4096,
  kernelMaxPages: 12288,
  // Measured on the iOS 27 Simulator with the nginx-php demo: six php-fpm
  // children reproducibly kill the pool (the master SIGTERMs its children
  // while forking the sixth and exits, and dinit follows it down), while four
  // serve normally. Five was not tested; four keeps a margin.
  preforkServiceProcesses: 4,
  // Starting values, not measurements: room for the one 512 MiB desktop
  // group the app passed by hand before the kernel owned groups, so a
  // desktop that started under this profile still does, in at most two
  // groups. WebKit commits a group's whole budget at its first launch, so
  // this is charged against the same small pool.
  memoryGroupTotalBytes: 512 * 1024 * 1024,
  memoryGroupMaximumGroups: 2,
};

export const RUNTIME_MEMORY_PROFILES: readonly RuntimeMemoryProfile[] = [
  DESKTOP_MEMORY_PROFILE,
  CONSTRAINED_MEMORY_PROFILE,
];

export function runtimeMemoryProfileById(
  id: string,
): RuntimeMemoryProfile | undefined {
  return RUNTIME_MEMORY_PROFILES.find((p) => p.id === id);
}

/** Total address space one machine declares under `profile`, in bytes,
 * with `gpuWorkers` (0 or 1) kgpu GPU workers running, `memoryGroupBytes`
 * of memory-group budget in groups that have launched a program, and
 * `forkResumeGeneratorPages` of fork-resume generator ceilings held by live
 * processes (each `forkResumeGeneratorMaxPages` of its program's map). The
 * machine's ceiling for the memory-group term is
 * `profile.memoryGroupTotalBytes`. */
export function declaredMachineReservationBytes(
  profile: RuntimeMemoryProfile,
  liveProcesses: number,
  gpuWorkers = 0,
  memoryGroupBytes = 0,
  forkResumeGeneratorPages = 0,
): number {
  if (!Number.isSafeInteger(liveProcesses) || liveProcesses < 0) {
    throw new Error(`invalid live process count: ${liveProcesses}`);
  }
  if (gpuWorkers !== 0 && gpuWorkers !== 1) {
    throw new Error(`invalid GPU worker count: ${gpuWorkers}`);
  }
  if (!Number.isSafeInteger(memoryGroupBytes) || memoryGroupBytes < 0
      || memoryGroupBytes > profile.memoryGroupTotalBytes) {
    throw new Error(`invalid memory-group reservation: ${memoryGroupBytes}`);
  }
  if (!Number.isSafeInteger(forkResumeGeneratorPages) || forkResumeGeneratorPages < 0
      || forkResumeGeneratorPages > liveProcesses * WPK_FORK_RESUME_MODULE_MAX_PAGES) {
    throw new Error(`invalid fork-resume generator reservation: ${forkResumeGeneratorPages}`);
  }
  return (
    profile.kernelMaxPages * WASM_PAGE_SIZE +
    liveProcesses * profile.processMaxPages * WASM_PAGE_SIZE +
    gpuWorkers * GPU_EXECUTOR_RESERVATION_BYTES +
    memoryGroupBytes +
    forkResumeGeneratorPages * WASM_PAGE_SIZE
  );
}

/** What the host can tell us about its engine and device. */
export interface RuntimeMemoryEnvironment {
  readonly userAgent?: string;
  /**
   * `navigator.maxTouchPoints`. Required to tell iPadOS from macOS: iPadOS
   * Safari deliberately advertises a Macintosh user agent, and touch points
   * are the signal it does not fake.
   */
  readonly maxTouchPoints?: number;
}

export interface RuntimeMemoryProfileSignals {
  /** Engine charges declared ceilings against a shared reservation pool. */
  readonly chargesDeclaredCeilings: boolean;
  /** That pool is small enough that a machine must budget against it. */
  readonly smallReservationPool: boolean;
}

/**
 * Classify this host's reservation-pool behavior.
 *
 * Two independent facts matter, and conflating them gets one of the hosts
 * wrong. The ENGINE decides whether declared ceilings are charged at all:
 * JavaScriptCore charges them everywhere it runs, V8 and SpiderMonkey nowhere.
 * The DEVICE decides whether that pool is small enough to budget against.
 * Measured 2026-09-23 with the same probe on both: macOS WebKit fits ~45-60
 * GiB of declared ceilings, the iOS Simulator only ~6 GiB. Treating all of
 * WebKit as constrained would shrink desktop Safari's address spaces tenfold
 * for no reason.
 */
export function runtimeMemoryProfileSignals(
  env: RuntimeMemoryEnvironment,
): RuntimeMemoryProfileSignals {
  const userAgent = env.userAgent;
  if (!isJavaScriptCoreUserAgent(userAgent)) {
    return { chargesDeclaredCeilings: false, smallReservationPool: false };
  }
  const claimsIos = /iPhone|iPod|iPad/.test(userAgent);
  // iPadOS reports a Macintosh user agent but still reports touch points;
  // a Mac reports none.
  const isTouchMac = /Macintosh/.test(userAgent) && (env.maxTouchPoints ?? 0) > 1;
  return {
    chargesDeclaredCeilings: true,
    smallReservationPool: claimsIos || isTouchMac,
  };
}

// One definition of the WebKit check, shared with the vblank clock.
export { isJavaScriptCoreUserAgent };

/**
 * Choose the memory profile for the running host.
 *
 * `override` comes from an explicit caller (a test, or a deliberate product
 * decision) and wins outright so the choice stays inspectable.
 */
export function detectRuntimeMemoryProfile(
  env: RuntimeMemoryEnvironment,
  override?: string,
): RuntimeMemoryProfile {
  if (override !== undefined) {
    const chosen = runtimeMemoryProfileById(override);
    if (chosen === undefined) {
      throw new Error(`unknown runtime memory profile: ${override}`);
    }
    return chosen;
  }
  return runtimeMemoryProfileSignals(env).smallReservationPool
    ? CONSTRAINED_MEMORY_PROFILE
    : DESKTOP_MEMORY_PROFILE;
}

/**
 * Clamp a caller-requested per-process ceiling to the host's budget.
 *
 * Returns the applied value and, when the request did not fit, the reason —
 * callers must surface that rather than silently shrinking a demo's address
 * space.
 */
export function clampProcessMaxPages(
  requested: number | undefined,
  profile: RuntimeMemoryProfile,
): { pages: number; clampedFrom?: number } {
  if (requested === undefined) return { pages: profile.processMaxPages };
  if (!Number.isSafeInteger(requested) || requested <= 0) {
    throw new Error(`invalid process maximum pages: ${requested}`);
  }
  if (requested <= profile.processMaxPages) return { pages: requested };
  return { pages: profile.processMaxPages, clampedFrom: requested };
}
