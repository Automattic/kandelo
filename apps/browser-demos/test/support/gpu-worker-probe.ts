import type { Page, Worker } from "../../playwright-test";

// Live kgpu GPU workers across a machine switch (Rust GPU slice 6 Task 8,
// ruling H12, Review focus 3).
//
// The GPU worker is a nested worker: the kernel worker creates it
// (host/src/kgpu-browser.ts). Three observations, because the engines
// differ in what a test can see:
//
// - Playwright lists nested workers on Chromium and Firefox but not on
//   WebKit, so a count of listed GPU workers is evidence only where the
//   engine lists them (`nestedListed`).
// - The kernel worker is a top-level worker, which every engine lists.
//   When one appears the probe wraps that realm's `Worker` constructor. The
//   wrapper reports each GPU worker the realm creates, and each
//   `terminate()` of one, on a BroadcastChannel the page listens to from
//   its first script, so the reports survive the realm. Created ==
//   terminated for a realm shows that the host's own retirement path
//   (KgpuHost.terminate) ran on every engine.
// - A machine switch then terminates the kernel worker realm
//   (BrowserKernel.destroy), so the realm must leave the list.
//
// What no engine shows a test: the WebGL 2 context inside the GPU worker.
// It is the worker's own object, so it goes with the worker; on WebKit,
// where the GPU worker is not listed, the worker's own end is inferred from
// its terminate() and its parent realm's termination (HTML, "terminate a
// worker"), not observed.
//
// Known failure: on Playwright 1.66's Firefox 162, worker.evaluate() sent
// to a Worker that has not yet returned to its event loop (still running
// its first script, blocked in Atomics.wait, or loading imports) crashes
// the page's content process. The kernel worker is in that state when it
// appears, so specs using this probe crash on that Firefox. Firefox 159
// (Playwright 1.65.2), Chromium and WebKit answer. This is a Playwright
// test-tooling defect, outside the runtime-workarounds registry; drop this
// note when a Playwright release's Firefox answers.

const GPU_WORKER = /gpu-worker/;
const KERNEL_WORKER = /kernel-worker/;
const CHANNEL = "kandelo-test-kgpu-probe";

export interface RealmReport { created: number; terminated: number }

export interface GpuWorkerSnapshot {
  /** GPU workers Playwright lists; meaningful only where `nestedListed`. */
  listed: number;
  /** Every kernel realm the probe instrumented, live or gone, by id. */
  realms: Record<string, RealmReport>;
  /** Ids of the instrumented realms that are still listed. */
  liveRealms: string[];
  /** Instrumentation failures, so a missing realm is diagnosable. */
  errors: string[];
}

declare global {
  interface Window { __kgpuProbe?: { realms: Record<string, RealmReport>; errors: string[] } }
}

/** GPU workers alive by the realms' own reports. */
export function realmGpuWorkers(snapshot: GpuWorkerSnapshot): number {
  return Object.values(snapshot.realms).reduce((sum, realm) => sum + realm.created - realm.terminated, 0);
}

/** Install before the first machine boots. */
export async function installGpuWorkerProbe(page: Page): Promise<void> {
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
  const instrument = async (worker: Worker) => {
    if (!KERNEL_WORKER.test(worker.url())) return;
    const realm = await worker.evaluate(({ pattern, channelName }) => {
      const scope = self as unknown as { Worker: typeof Worker; __kgpuProbeRealm?: string };
      if (scope.__kgpuProbeRealm) return scope.__kgpuProbeRealm;
      const id = scope.__kgpuProbeRealm = crypto.randomUUID();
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
      return id;
    }, { pattern: GPU_WORKER.source, channelName: CHANNEL }).catch((error: unknown) => {
      // A realm that ended before it could be instrumented is not an error
      // of the probe; record every failure so a missing realm has a cause.
      const message = `${worker.url()}: ${error instanceof Error ? error.message : String(error)}`;
      return page.evaluate(m => { window.__kgpuProbe?.errors.push(m); }, message).catch(() => {}).then(() => null);
    });
    if (realm) realmByWorker.set(worker, realm);
  };
  const realmByWorker = new WeakMap<Worker, string>();
  probeRealms.set(page, realmByWorker);
  page.on("worker", worker => { void instrument(worker); });
  await Promise.all(page.workers().map(instrument));
}

const probeRealms = new WeakMap<Page, WeakMap<Worker, string>>();

export async function gpuWorkerSnapshot(page: Page): Promise<GpuWorkerSnapshot> {
  const byWorker = probeRealms.get(page);
  if (!byWorker) throw new Error("GPU worker probe was not installed");
  const reported = await page.evaluate(() => {
    if (!window.__kgpuProbe) throw new Error("GPU worker probe was not installed");
    return { realms: window.__kgpuProbe.realms, errors: window.__kgpuProbe.errors };
  });
  const liveRealms = page.workers().map(worker => byWorker.get(worker)).filter((id): id is string => !!id);
  return {
    listed: page.workers().filter(worker => GPU_WORKER.test(worker.url())).length,
    realms: reported.realms,
    liveRealms,
    errors: reported.errors,
  };
}

/** Whether this engine lists nested workers to Playwright. */
export function nestedListed(browserName: string): boolean {
  return browserName !== "webkit";
}
