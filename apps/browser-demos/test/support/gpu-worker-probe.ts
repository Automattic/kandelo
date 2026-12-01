import type { Page, Worker } from "../../playwright-test";

// Live kgpu GPU workers across a machine switch (Rust GPU slice 6 Task 8,
// ruling H12, Review focus 3).
//
// WHY two observations: the GPU worker is a nested worker, which the
// kernel worker creates (host/src/kgpu-browser.ts). Playwright lists nested
// workers on Chromium and Firefox but not on WebKit, so on WebKit a count of
// listed GPU workers would be zero whether or not one lived.
//
// The kernel worker is a top-level worker, which every engine lists. When
// one appears the probe wraps that realm's `Worker` constructor and counts
// the GPU workers the realm creates and terminates. A machine switch
// terminates the old kernel worker realm (BrowserKernel.destroy), and
// terminating a worker terminates the dedicated workers it created (HTML,
// "terminate a worker"), so once that realm is gone from the list so are
// its GPU workers, and the WebGL 2 contexts that only they held. Where the
// engine lists nested workers the probe also requires the GPU workers to be
// gone from the list itself.

const GPU_WORKER = /gpu-worker/;
const KERNEL_WORKER = /kernel-worker/;

interface RealmCounts { created: number; terminated: number }

export interface GpuWorkerSnapshot {
  /** GPU workers Playwright lists (nested workers; none on WebKit). */
  listed: number;
  /** Each live kernel worker realm's GPU workers, created and terminated. */
  realms: RealmCounts[];
}

/** GPU workers alive by the kernel realms' own counts. */
export function realmGpuWorkers(snapshot: GpuWorkerSnapshot): number {
  return snapshot.realms.reduce((sum, realm) => sum + realm.created - realm.terminated, 0);
}

/** Install before the first machine boots: every kernel worker that appears
 * is instrumented. Its GPU worker starts at the program's first submission,
 * well after the realm is listed. */
export async function installGpuWorkerProbe(page: Page): Promise<void> {
  const instrument = async (worker: Worker) => {
    if (!KERNEL_WORKER.test(worker.url())) return;
    await worker.evaluate((pattern: string) => {
      const scope = self as unknown as { Worker: typeof Worker; __kgpuProbe?: { created: number; terminated: number } };
      if (scope.__kgpuProbe) return;
      const counts = scope.__kgpuProbe = { created: 0, terminated: 0 };
      const Native = scope.Worker;
      const match = new RegExp(pattern);
      scope.Worker = class extends Native {
        constructor(url: string | URL, options?: WorkerOptions) {
          super(url, options);
          if (!match.test(String(url))) return;
          counts.created++;
          const terminate = this.terminate.bind(this);
          this.terminate = () => { counts.terminated++; terminate(); };
        }
      };
    }, GPU_WORKER.source).catch(() => {});
  };
  page.on("worker", worker => { void instrument(worker); });
  await Promise.all(page.workers().map(instrument));
}

export async function gpuWorkerSnapshot(page: Page): Promise<GpuWorkerSnapshot> {
  const realms: RealmCounts[] = [];
  for (const worker of page.workers()) {
    if (!KERNEL_WORKER.test(worker.url())) continue;
    const counts = await worker.evaluate(() =>
      (self as unknown as { __kgpuProbe?: RealmCounts }).__kgpuProbe ?? null).catch(() => null);
    if (counts) realms.push(counts);
  }
  return { listed: page.workers().filter(worker => GPU_WORKER.test(worker.url())).length, realms };
}
