// Browser memory harness page: boots BrowserKernel on an empty kernel-owned
// image and runs `sysbench hold`, resolving when every process is alive.
import { BrowserKernel } from "../../../host/src/browser-kernel-host";
import { createEmptyBuildFs, finalizeKernelOwnedImage } from "../../../apps/browser-demos/lib/kernel-owned-boot";

declare global {
  interface Window {
    hold: (opts: { kernelUrl: string; programUrl: string; procs: number; calls: number; seconds: number }) => Promise<Record<string, unknown>>;
  }
}

const bytes = async (url: string) => {
  const r = await fetch(url);
  if (!r.ok) throw new Error(`${url}: ${r.status}`);
  return r.arrayBuffer();
};

window.hold = async ({ kernelUrl, programUrl, procs, calls, seconds }) => {
  let out = "";
  let ready!: () => void;
  const readyP = new Promise<void>((r) => { ready = r; });
  const kernel = new BrowserKernel({
    kernelOwnedFs: true,
    onStdout: (d: Uint8Array) => { out += new TextDecoder().decode(d); if (out.includes("READY")) ready(); },
    onStderr: (d: Uint8Array) => { out += new TextDecoder().decode(d); },
  });
  const [kernelWasm, program] = await Promise.all([bytes(kernelUrl), bytes(programUrl)]);
  const vfsImage = await finalizeKernelOwnedImage(await createEmptyBuildFs());
  await kernel.initFromImage({ vfsImage, kernelWasm });
  // The driver samples idle memory now, then sets window.go.
  const w = window as unknown as { kernelReady: boolean; go?: boolean };
  w.kernelReady = true;
  while (!w.go) await new Promise((r) => setTimeout(r, 50));
  const exit = kernel.spawn(program, ["/bin/sysbench", "hold", String(calls), String(procs), String(seconds)], { env: [] });
  await Promise.race([readyP, exit.then((s: number) => { throw new Error(`exited ${s}: ${out}`); })]);
  let uaMemory: unknown = null;
  const perf = performance as unknown as { measureUserAgentSpecificMemory?: () => Promise<{ bytes: number; breakdown: { bytes: number; types: string[] }[] }> };
  if (perf.measureUserAgentSpecificMemory) {
    try {
      const m = await perf.measureUserAgentSpecificMemory();
      const byType: Record<string, number> = {};
      for (const b of m.breakdown) for (const t of b.types.length ? b.types : ["?"]) byType[t] = (byType[t] ?? 0) + b.bytes;
      uaMemory = { bytes: m.bytes, byType };
    } catch (e) { uaMemory = String(e); }
  }
  return { ready: true, uaMemory, exit };
};
