import type { Page, Worker } from "../../playwright-test";

// Live kgpu GPU workers across a computer switch (Rust GPU slice 6 Task 8,
// ruling H12, Review focus 3).
//
// The GPU worker is a nested worker: the kernel worker creates it
// (host/src/kgpu/browser/start.ts). Three observations, because the engines
// differ in what a test can see:
//
// - Playwright lists nested workers on Chromium and Firefox but not on
//   WebKit, so the listed GPU workers are evidence only where the engine
//   lists them (`nestedListed`). The probe names each listed worker, so a
//   switch is checked against the GPU worker seen before it, not against
//   one the next computer has already started.
// - The kernel worker is a top-level worker, which every engine lists.
//   Where `realmsInstrumented`, the probe wraps that realm's `Worker`
//   constructor when it appears. The wrapper reports each GPU worker the
//   realm creates, and each `terminate()` of one, on a BroadcastChannel
//   the page listens to from its first script, so the reports survive the
//   realm. Created == terminated for a realm shows that the host's own
//   retirement path (KgpuHost.terminate) ran.
// - A computer switch then terminates the kernel worker realm
//   (BrowserComputer.destroy), so the realm must leave the list.
//
// What no engine shows a test: the WebGL 2 context inside the GPU worker.
// It is the worker's own object, so it goes with the worker; on WebKit,
// where the GPU worker is not listed, the worker's own end is inferred from
// its terminate() and its parent realm's termination (HTML, "terminate a
// worker"), not observed.
//
// Firefox is not instrumented. On Playwright 1.66's Firefox 162,
// worker.evaluate() sent to a Worker that has not yet returned to its event
// loop (still running its first script, blocked in Atomics.wait, or loading
// imports) crashes the page's content process, and the kernel worker is in
// that state when it appears. No signal says when it has returned without
// changing the host, so there Firefox's listing is the evidence: the GPU
// worker leaves the list and its realm ends; that the host's terminate()
// ran is not checked. Firefox 159 (Playwright 1.65.2), Chromium and WebKit
// answer. This is a Playwright test-tooling defect, outside the
// runtime-workarounds registry. `playwright-worker-evaluate.spec.ts`, in
// the browser-memory gate and the cross-browser smoke specs, checks each
// engine against `realmsInstrumented` and fails when a Playwright release's
// Firefox answers.

const GPU_WORKER = /gpu-worker/;
const KERNEL_WORKER = /kernel-worker/;
const CHANNEL = "kandelo-test-kgpu-probe";

export interface RealmReport { created: number; terminated: number }

export interface GpuWorkerSnapshot {
  /** Whether the kernel realms report their GPU workers (`realmsInstrumented`). */
  instrumented: boolean;
  /** Ids of the GPU workers Playwright lists; meaningful only where `nestedListed`. */
  listed: string[];
  /** Every instrumented kernel realm, live or gone, by id. Empty where not instrumented. */
  realms: Record<string, RealmReport>;
  /** Ids of the kernel realms still listed, in the order they appeared. */
  liveRealms: string[];
  /** Instrumentation failures, so a missing realm is diagnosable. */
  errors: string[];
}

declare global {
  interface Window { __kgpuProbe?: { realms: Record<string, RealmReport>; errors: string[] } }
}

/** Whether this engine lists nested workers to Playwright. */
export function nestedListed(browserName: string): boolean {
  return browserName !== "webkit";
}

/** Whether the probe instruments kernel realms on this engine; see the
 * Firefox note above. */
export function realmsInstrumented(browserName: string): boolean {
  return browserName !== "firefox";
}

/** GPU workers alive by the realms' own reports. */
export function realmGpuWorkers(snapshot: GpuWorkerSnapshot): number {
  return Object.values(snapshot.realms).reduce((sum, realm) => sum + realm.created - realm.terminated, 0);
}

/** The live kernel realm of the display computer on screen: where realms are
 * instrumented, every live realm that has made a GPU worker; elsewhere the
 * newest live realm, since each boot starts its own. */
export function displayRealms(snapshot: GpuWorkerSnapshot): string[] {
  if (snapshot.instrumented) return snapshot.liveRealms.filter(id => (snapshot.realms[id]?.created ?? 0) > 0);
  return snapshot.liveRealms.slice(-1);
}

export interface Remains {
  /** The realms' reports; null where realms are not instrumented. */
  reports: RealmReport[] | null;
  realmLive: boolean;
  /** GPU workers from `during` still listed. */
  listed: number;
}

/** What is left, in `after`, of `realms` and the GPU workers listed in
 * `during`. */
export function remains(during: GpuWorkerSnapshot, realms: string[], after: GpuWorkerSnapshot): Remains {
  return {
    reports: after.instrumented ? realms.map(id => after.realms[id]!) : null,
    realmLive: realms.some(id => after.liveRealms.includes(id)),
    listed: during.listed.filter(id => after.listed.includes(id)).length,
  };
}

/** `remains` once a switch has retired each realm's one GPU worker. */
export function retired(during: GpuWorkerSnapshot, realms: string[]): Remains {
  return { reports: during.instrumented ? realms.map(() => ({ created: 1, terminated: 1 })) : null, realmLive: false, listed: 0 };
}

/** How the retirement was observed on this engine, for annotations. */
export function retirementEvidence(snapshot: GpuWorkerSnapshot, listing: boolean): string {
  return [
    listing ? "listed 1 -> 0" : "nested workers not listed on this engine",
    snapshot.instrumented ? "realm created 1, terminated 1, then ended" : "realm ended (realms not instrumented on this engine)",
    ...(listing ? [] : ["the worker's end is inferred"]),
  ].join("; ");
}

interface ProbeState { instrumented: boolean; ids: WeakMap<Worker, string>; next: number }

const probes = new WeakMap<Page, ProbeState>();

/** Install before the first computer boots. */
export async function installGpuWorkerProbe(page: Page, browserName: string): Promise<void> {
  function listen(channelName: string): void {
    const probe = window.__kgpuProbe = { realms: {} as Record<string, RealmReport>, errors: [] as string[] };
    new BroadcastChannel(channelName).onmessage = event => {
      const { realm, kind } = event.data as { realm: string; kind: "realm" | "created" | "terminated" };
      const report = probe.realms[realm] ??= { created: 0, terminated: 0 };
      if (kind === "created") report.created++;
      if (kind === "terminated") report.terminated++;
    };
  }
  await page.addInitScript({ content: `(${listen.toString()})(${JSON.stringify(CHANNEL)});` });
  const state: ProbeState = { instrumented: realmsInstrumented(browserName), ids: new WeakMap(), next: 0 };
  probes.set(page, state);
  const instrument = async (worker: Worker) => {
    if (state.ids.has(worker)) return;
    const kernel = KERNEL_WORKER.test(worker.url());
    if (!kernel && !GPU_WORKER.test(worker.url())) return;
    // Zero-padded so the ids sort in the order the workers appeared.
    const id = `${kernel ? "kernel" : "gpu"}-${String(state.next++).padStart(4, "0")}`;
    state.ids.set(worker, id);
    if (!kernel || !state.instrumented) return;
    await worker.evaluate(({ id, pattern, channelName }) => {
      const scope = self as unknown as { Worker: typeof Worker; __kgpuProbeRealm?: string };
      if (scope.__kgpuProbeRealm) return;
      scope.__kgpuProbeRealm = id;
      const channel = new BroadcastChannel(channelName);
      channel.postMessage({ realm: id, kind: "realm" });
      const Native = scope.Worker;
      const match = new RegExp(pattern);
      scope.Worker = class extends Native {
        constructor(url: string | URL, options?: WorkerOptions) {
          super(url, options);
          if (!match.test(String(url))) return;
          channel.postMessage({ realm: id, kind: "created" });
          const terminate = this.terminate.bind(this);
          this.terminate = () => { channel.postMessage({ realm: id, kind: "terminated" }); terminate(); };
        }
      };
    }, { id, pattern: GPU_WORKER.source, channelName: CHANNEL }).catch((error: unknown) => {
      // A realm that ended before it could be instrumented is not an error
      // of the probe; record every failure so a missing realm has a cause.
      const message = `${worker.url()}: ${error instanceof Error ? error.message : String(error)}`;
      return page.evaluate(m => { window.__kgpuProbe?.errors.push(m); }, message).catch(() => {});
    });
  };
  page.on("worker", worker => { void instrument(worker); });
  await Promise.all(page.workers().map(instrument));
}

export async function gpuWorkerSnapshot(page: Page): Promise<GpuWorkerSnapshot> {
  const state = probes.get(page);
  if (!state) throw new Error("GPU worker probe was not installed");
  const reported = await page.evaluate(() => {
    if (!window.__kgpuProbe) throw new Error("GPU worker probe was not installed");
    return { realms: window.__kgpuProbe.realms, errors: window.__kgpuProbe.errors };
  });
  const listedIds = (pattern: RegExp) => page.workers()
    .filter(worker => pattern.test(worker.url()))
    .map(worker => state.ids.get(worker))
    .filter((id): id is string => !!id)
    .sort();
  return {
    instrumented: state.instrumented,
    listed: listedIds(GPU_WORKER),
    realms: reported.realms,
    liveRealms: listedIds(KERNEL_WORKER),
    errors: reported.errors,
  };
}
