import { describe, expect, it } from "vitest";
import { MEMORY_GROUP_MAXIMUM_PAGES, MEMORY_GROUP_PAGE_BYTES } from "../src/generated/program-extensions";
import {
  CONSTRAINED_MEMORY_PROFILE,
  clampProcessMaxPages,
  declaredMachineReservationBytes,
  DESKTOP_MEMORY_PROFILE,
  FORK_RESUME_GENERATOR_BASE_BYTES,
  forkResumeGeneratorMaxPages,
  GPU_EXECUTOR_RESERVATION_BYTES,
  detectRuntimeMemoryProfile,
  isJavaScriptCoreUserAgent,
  runtimeMemoryProfileById,
  runtimeMemoryProfileSignals,
  selectKernelMaxPages,
  selectRootfsJournalStateBytes,
  selectRootfsIoBytes,
  selectRootfsMetadataBytes,
} from "../src/runtime-memory-profile";
import { DEFAULT_KERNEL_MAX_PAGES, DEFAULT_MAX_PAGES, WASM_PAGE_SIZE } from "../src/constants";

describe("rootfs I/O budget", () => {
  it("admits retained mapping/fork state independently of namespace and journal state", () => {
    expect(selectRootfsIoBytes(undefined)).toBe(128 * 1024 * 1024);
    expect(selectRootfsIoBytes(1024)).toBe(8 * 1024 * 1024);
    expect(() => selectRootfsIoBytes(DEFAULT_KERNEL_MAX_PAGES + 1)).toThrow(RangeError);
  });

  it.each([
    [1, 8192],
    [1024, 8 * 1024 * 1024],
    [4096, 32 * 1024 * 1024],
    [8192, 64 * 1024 * 1024],
    [CONSTRAINED_MEMORY_PROFILE.kernelMaxPages, 96 * 1024 * 1024],
    [DESKTOP_MEMORY_PROFILE.kernelMaxPages, 128 * 1024 * 1024],
  ])("bounds %i kernel pages by one eighth and the I/O cap", (pages, expected) => {
    const selected = selectRootfsIoBytes(pages);
    expect(selected).toBe(expected);
    expect(selected).toBeLessThanOrEqual(Math.floor(pages * WASM_PAGE_SIZE / 8));
    expect(selected).toBeLessThanOrEqual(128 * 1024 * 1024);
  });

  it("leaves kernel/process constructor reservation ceilings unchanged", () => {
    expect(DESKTOP_MEMORY_PROFILE.kernelMaxPages * WASM_PAGE_SIZE).toBe(1024 * 1024 * 1024);
    expect(CONSTRAINED_MEMORY_PROFILE.kernelMaxPages * WASM_PAGE_SIZE).toBe(768 * 1024 * 1024);
    expect(declaredMachineReservationBytes(DESKTOP_MEMORY_PROFILE, 2)).toBe(3 * 1024 * 1024 * 1024);
    expect(declaredMachineReservationBytes(CONSTRAINED_MEMORY_PROFILE, 2)).toBe(1280 * 1024 * 1024);
  });
});

const SAFARI_MAC =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 " +
  "(KHTML, like Gecko) Version/26.0 Safari/605.1.15";

describe("rootfs metadata admission budget", () => {
  it("budgets journal state independently from a smaller live-namespace quota", () => {
    expect(selectRootfsJournalStateBytes()).toBe(32 * 1024 * 1024);
    expect(selectRootfsJournalStateBytes(1024)).toBe(8 * 1024 * 1024);
    expect(selectRootfsJournalStateBytes(1)).toBe(8192);
    expect(() => selectRootfsJournalStateBytes(0)).toThrow();
    expect(selectRootfsMetadataBytes(65536, 1024)).toBe(65536);
  });
  it("bounds retained metadata independently from logical disk capacity", () => {
    expect(selectRootfsMetadataBytes(undefined)).toBe(64 * 1024 * 1024);
    expect(selectRootfsMetadataBytes(undefined, 1024)).toBe(8 * 1024 * 1024);
    expect(selectRootfsMetadataBytes(undefined, 1)).toBe(8192);
    expect(selectRootfsMetadataBytes(65536, 1024)).toBe(65536);
  });

  it.each([0, -1, 1.5, NaN, Infinity, 8 * 1024 * 1024 + 1])("rejects an invalid or excessive budget %s", (bytes) => {
    expect(() => selectRootfsMetadataBytes(bytes, 1024)).toThrow(RangeError);
  });

  it("cannot raise the kernel memory ceiling while selecting metadata headroom", () => {
    expect(() => selectRootfsMetadataBytes(undefined, DEFAULT_KERNEL_MAX_PAGES + 1)).toThrow(RangeError);
    expect(selectRootfsMetadataBytes(undefined, CONSTRAINED_MEMORY_PROFILE.kernelMaxPages)).toBe(64 * 1024 * 1024);
  });
});

describe("kernel memory budget override", () => {
  it("preserves defaults and admits a smaller real kernel ceiling", () => {
    expect(selectKernelMaxPages(undefined)).toBe(DEFAULT_KERNEL_MAX_PAGES);
    expect(selectKernelMaxPages(undefined, CONSTRAINED_MEMORY_PROFILE.kernelMaxPages))
      .toBe(CONSTRAINED_MEMORY_PROFILE.kernelMaxPages);
    expect(selectKernelMaxPages(1024, CONSTRAINED_MEMORY_PROFILE.kernelMaxPages)).toBe(1024);
  });
  it.each([0, -1, 1.5, NaN, Infinity, DEFAULT_KERNEL_MAX_PAGES + 1])("rejects an invalid ceiling %s", (pages) => {
    expect(() => selectKernelMaxPages(pages)).toThrow(RangeError);
  });
  it("cannot raise a constrained profile's reservation", () => {
    expect(() => selectKernelMaxPages(DEFAULT_KERNEL_MAX_PAGES, CONSTRAINED_MEMORY_PROFILE.kernelMaxPages))
      .toThrow(RangeError);
  });
});
const SAFARI_IOS =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) " +
  "AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.0 Mobile/15E148 " +
  "Safari/604.1";
// iPadOS Safari advertises a Macintosh user agent; only touch points differ.
const SAFARI_IPADOS = SAFARI_MAC;
const CHROME_MAC =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 " +
  "(KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";
const CHROME_ANDROID =
  "Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 (KHTML, like Gecko) " +
  "Chrome/141.0.0.0 Mobile Safari/537.36";
const FIREFOX_MAC =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 14.7; rv:135.0) Gecko/20100101 " +
  "Firefox/135.0";

describe("detectRuntimeMemoryProfile", () => {
  it("preserves the historical ceilings on engines that reserve lazily", () => {
    expect(DESKTOP_MEMORY_PROFILE.processMaxPages).toBe(DEFAULT_MAX_PAGES);
    expect(DESKTOP_MEMORY_PROFILE.kernelMaxPages).toBe(
      DEFAULT_KERNEL_MAX_PAGES,
    );
    // The value php-fpm.conf carried before it was budgeted per host.
    expect(DESKTOP_MEMORY_PROFILE.preforkServiceProcesses).toBe(6);
  });

  it("pre-forks fewer service workers on a constrained host", () => {
    // `pm = static` claims every child at once, so this is a demand for that
    // many process address spaces, not a soft concurrency hint.
    expect(CONSTRAINED_MEMORY_PROFILE.preforkServiceProcesses).toBeLessThan(
      DESKTOP_MEMORY_PROFILE.preforkServiceProcesses,
    );
    expect(CONSTRAINED_MEMORY_PROFILE.preforkServiceProcesses)
      .toBeGreaterThan(0);
  });

  it.each([
    ["Chrome on macOS", CHROME_MAC, 0],
    ["Chrome on Android", CHROME_ANDROID, 5],
    ["Firefox on macOS", FIREFOX_MAC, 0],
    // macOS WebKit fits ~45-60 GiB of declared ceilings (measured), so it does
    // not need a budget even though JavaScriptCore charges them.
    ["Safari on macOS", SAFARI_MAC, 0],
  ])("uses the desktop budget for %s", (_label, userAgent, maxTouchPoints) => {
    expect(
      detectRuntimeMemoryProfile({ userAgent, maxTouchPoints }).id,
    ).toBe("desktop");
  });

  it.each([
    ["Safari on iOS", SAFARI_IOS, 5],
    ["Safari on iPadOS (Macintosh user agent)", SAFARI_IPADOS, 5],
  ])(
    "uses the constrained budget for %s",
    (_label, userAgent, maxTouchPoints) => {
      expect(
        detectRuntimeMemoryProfile({ userAgent, maxTouchPoints }).id,
      ).toBe("constrained");
    },
  );

  it("tells iPadOS from macOS by touch points, not the user agent", () => {
    // Both send the identical Macintosh user agent; only the device differs.
    expect(
      detectRuntimeMemoryProfile({ userAgent: SAFARI_MAC, maxTouchPoints: 0 })
        .id,
    ).toBe("desktop");
    expect(
      detectRuntimeMemoryProfile({ userAgent: SAFARI_MAC, maxTouchPoints: 5 })
        .id,
    ).toBe("constrained");
  });

  it("does not mistake a touch Chromebook or Android phone for iPadOS", () => {
    expect(
      detectRuntimeMemoryProfile({
        userAgent: CHROME_ANDROID,
        maxTouchPoints: 5,
      }).id,
    ).toBe("desktop");
  });

  it("reports that WebKit charges ceilings even where the pool is large", () => {
    const mac = runtimeMemoryProfileSignals({
      userAgent: SAFARI_MAC,
      maxTouchPoints: 0,
    });
    expect(mac.chargesDeclaredCeilings).toBe(true);
    expect(mac.smallReservationPool).toBe(false);
    const chrome = runtimeMemoryProfileSignals({ userAgent: CHROME_MAC });
    expect(chrome.chargesDeclaredCeilings).toBe(false);
  });

  it("identifies JavaScriptCore only from a real WebKit user agent", () => {
    expect(isJavaScriptCoreUserAgent(SAFARI_MAC)).toBe(true);
    expect(isJavaScriptCoreUserAgent(SAFARI_IOS)).toBe(true);
    expect(isJavaScriptCoreUserAgent(CHROME_MAC)).toBe(false);
    expect(isJavaScriptCoreUserAgent(CHROME_ANDROID)).toBe(false);
    expect(isJavaScriptCoreUserAgent(FIREFOX_MAC)).toBe(false);
    expect(isJavaScriptCoreUserAgent(undefined)).toBe(false);
  });

  it("falls back to the desktop budget with no user agent (Node)", () => {
    expect(detectRuntimeMemoryProfile({}).id).toBe("desktop");
  });

  it("lets an explicit override win so the choice stays inspectable", () => {
    expect(
      detectRuntimeMemoryProfile({ userAgent: CHROME_MAC }, "constrained").id,
    ).toBe("constrained");
    expect(
      detectRuntimeMemoryProfile(
        { userAgent: SAFARI_IOS, maxTouchPoints: 5 },
        "desktop",
      ).id,
    ).toBe("desktop");
  });

  it("rejects an unknown override rather than silently guessing", () => {
    expect(() =>
      detectRuntimeMemoryProfile({ userAgent: CHROME_MAC }, "tiny"),
    ).toThrow(/unknown runtime memory profile: tiny/);
    expect(runtimeMemoryProfileById("tiny")).toBeUndefined();
  });
});

describe("clampProcessMaxPages", () => {
  it("returns the profile default when the caller asks for nothing", () => {
    expect(clampProcessMaxPages(undefined, CONSTRAINED_MEMORY_PROFILE)).toEqual(
      { pages: CONSTRAINED_MEMORY_PROFILE.processMaxPages },
    );
  });

  it("honours a request that fits", () => {
    expect(clampProcessMaxPages(1024, CONSTRAINED_MEMORY_PROFILE)).toEqual({
      pages: 1024,
    });
  });

  it("reports the original request when it does not fit", () => {
    // A demo asking for 1 GiB on a constrained host really does get less
    // address space; callers must be able to say so.
    expect(clampProcessMaxPages(16384, CONSTRAINED_MEMORY_PROFILE)).toEqual({
      pages: 4096,
      clampedFrom: 16384,
    });
  });

  it("never clamps under the desktop budget", () => {
    expect(clampProcessMaxPages(16384, DESKTOP_MEMORY_PROFILE)).toEqual({
      pages: 16384,
    });
  });

  it("rejects nonsense page counts", () => {
    expect(() => clampProcessMaxPages(0, DESKTOP_MEMORY_PROFILE)).toThrow(
      /invalid process maximum pages/,
    );
    expect(() => clampProcessMaxPages(-1, DESKTOP_MEMORY_PROFILE)).toThrow(
      /invalid process maximum pages/,
    );
    expect(() => clampProcessMaxPages(1.5, DESKTOP_MEMORY_PROFILE)).toThrow(
      /invalid process maximum pages/,
    );
  });
});

describe("kernel memory holds the filesystem", () => {
  it("keeps the largest shipped image's recorded capacity within budget", () => {
    // The largest images Kandelo ships (wordpress, lamp) record 768 MiB; the
    // kernel now holds that writable state, so its ceiling must reach it.
    expect(CONSTRAINED_MEMORY_PROFILE.kernelMaxPages * 65536)
      .toBeGreaterThanOrEqual(768 * 1024 * 1024);
  });
});

describe("declaredMachineReservationBytes", () => {
  const MiB = 1024 * 1024;

  it("shows the constrained budget fits several machines in WebKit's pool", () => {
    // Measured on iOS 27 Safari: once any shared wasm memory exists, declared
    // ceilings share a ~6 GiB pool. A two-process machine must leave room for
    // at least one more generation during a boot/destroy/boot cycle.
    const perMachine = declaredMachineReservationBytes(
      CONSTRAINED_MEMORY_PROFILE,
      2,
    );
    expect(perMachine).toBeLessThan(1.5 * 1024 * MiB);
    expect(perMachine * 3).toBeLessThan(6 * 1024 * MiB);
  });

  it("shows why the desktop budget exhausts that pool in one boot", () => {
    const perMachine = declaredMachineReservationBytes(
      DESKTOP_MEMORY_PROFILE,
      2,
    );
    // 1 GiB kernel (heap and filesystem) + 2 x 1 GiB process = 3 GiB, so a
    // second generation alongside the first fills a ~6 GiB pool completely.
    expect(perMachine).toBe(3 * 1024 * MiB);
    expect(perMachine * 2).toBeGreaterThanOrEqual(6 * 1024 * MiB);
  });

  it("keeps a constrained machine's pre-forked pool inside the pool", () => {
    // nginx-php on iOS: dinit + php-fpm master + nginx master + 2 nginx
    // workers, plus the pre-forked php children. Six children reproducibly
    // killed php-fpm on the iOS Simulator; the budgeted count must leave the
    // whole machine inside the measured ~6 GiB reservation pool.
    const live = 5 + CONSTRAINED_MEMORY_PROFILE.preforkServiceProcesses;
    const perMachine = declaredMachineReservationBytes(
      CONSTRAINED_MEMORY_PROFILE,
      live,
    );
    expect(perMachine).toBeLessThan(4 * 1024 * MiB);
  });

  it("charges a running kgpu GPU worker's executor ceiling", () => {
    // The executor's private memory still declares a maximum, which
    // JavaScriptCore charges at construction.
    expect(GPU_EXECUTOR_RESERVATION_BYTES).toBe(16 * MiB);
    const withGpu = declaredMachineReservationBytes(CONSTRAINED_MEMORY_PROFILE, 2, 1);
    expect(withGpu - declaredMachineReservationBytes(CONSTRAINED_MEMORY_PROFILE, 2)).toBe(16 * MiB);
    expect(withGpu * 3).toBeLessThan(6 * 1024 * MiB);
    expect(() => declaredMachineReservationBytes(DESKTOP_MEMORY_PROFILE, 1, 2)).toThrow(/invalid GPU worker count/);
  });

  it("charges the kernel's one fork-resume generator ceiling", () => {
    // Resume map sizes of the on-demand bash and CPython builds measured
    // 2026-12-19: the generator declares its base plus 4 bytes per map byte.
    const bash = forkResumeGeneratorMaxPages(166_033);
    const python = forkResumeGeneratorMaxPages(894_036);
    expect(FORK_RESUME_GENERATOR_BASE_BYTES).toBe(64 * MiB);
    expect(bash).toBe(Math.ceil((64 * MiB + 4 * 166_033) / 65536));
    expect(python * 65536).toBeLessThan(68 * MiB);
    // The nginx-php machine above with the kernel's one generator holding
    // both programs still leaves room in WebKit's ~6 GiB pool.
    const live = 5 + CONSTRAINED_MEMORY_PROFILE.preforkServiceProcesses;
    const base = declaredMachineReservationBytes(CONSTRAINED_MEMORY_PROFILE, live);
    const both = forkResumeGeneratorMaxPages(166_033 + 894_036);
    const withGenerator = declaredMachineReservationBytes(
      CONSTRAINED_MEMORY_PROFILE, live, 0, 0, both,
    );
    expect(withGenerator - base).toBe(both * 65536);
    expect(withGenerator).toBeLessThan(4 * 1024 * MiB);
    // One generator per kernel: no more than its module's maximum.
    expect(() => declaredMachineReservationBytes(CONSTRAINED_MEMORY_PROFILE, 4, 0, 0, 8193))
      .toThrow(/invalid fork-resume generator reservation/);
  });

  it("keeps the generator ceiling within the generator's own limits", () => {
    expect(forkResumeGeneratorMaxPages(0)).toBe(64 * MiB / 65536);
    // A map so large it would pass the module's declared maximum is
    // clamped to it; the generator then traps truthfully if it needs more.
    expect(forkResumeGeneratorMaxPages(1024 * MiB)).toBe(8192);
    expect(() => forkResumeGeneratorMaxPages(-1)).toThrow(/invalid resume map size/);
  });

  it("gives one display group all a constrained host has, and half of a desktop's total", () => {
    // Every KMS program of a machine shares one group. On a small
    // reservation pool nothing may exceed the total; elsewhere a user's own
    // groups must still fit beside a full-size display group.
    expect(CONSTRAINED_MEMORY_PROFILE.memoryGroupMaximumBytes).toBe(CONSTRAINED_MEMORY_PROFILE.memoryGroupTotalBytes);
    expect(DESKTOP_MEMORY_PROFILE.memoryGroupMaximumBytes).toBe(MEMORY_GROUP_MAXIMUM_PAGES * MEMORY_GROUP_PAGE_BYTES);
    expect(DESKTOP_MEMORY_PROFILE.memoryGroupTotalBytes).toBe(2 * DESKTOP_MEMORY_PROFILE.memoryGroupMaximumBytes);
  });

  it("rejects a nonsense process count", () => {
    expect(() =>
      declaredMachineReservationBytes(DESKTOP_MEMORY_PROFILE, -1),
    ).toThrow(/invalid live process count/);
  });
});
