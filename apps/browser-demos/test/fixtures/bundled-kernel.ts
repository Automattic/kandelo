// The page bundled-process-churn.spec.ts builds for production: it runs one
// program of an image on a kernel of its own.
import { BrowserComputer } from "@host/owner/browser/computer";
import { WORKER_EXISTS_LOCK } from "@host/supervisor/life-lock";

interface BundledKernelRun {
  kernelWasm: ArrayBuffer;
  vfsImage: Uint8Array;
  directSyscalls: boolean;
  /** The program is `/bin/<argv[0]>`. */
  argv: string[];
}

declare global {
  interface Window {
    runBundledKernel(run: BundledKernelRun): Promise<{ status: number; workersEnded: boolean; stdout: string; stderr: string }>;
  }
}

/** Whether every Worker of a program ends. Only JavaScriptCore's hold the lock. */
const workersEnd = (): Promise<boolean> =>
  navigator.locks.request(WORKER_EXISTS_LOCK, { signal: AbortSignal.timeout(20_000) }, () => true).catch(() => false);

window.runBundledKernel = async ({ kernelWasm, vfsImage, directSyscalls, argv }) => {
  const output = { stdout: "", stderr: "" };
  const kernel = new BrowserComputer({
    onStdout: (_pid: number, data: Uint8Array) => { output.stdout += new TextDecoder().decode(data); },
    onStderr: (_pid: number, data: Uint8Array) => { output.stderr += new TextDecoder().decode(data); },
  }, {
    directSyscalls,
  });
  try {
    await kernel.start({ from: vfsImage, kernel: kernelWasm });
    const child = await kernel.spawn(`/bin/${argv[0]}`, argv, { uid: 1000, gid: 1000 });
    const status = await child.exit;
    return { status, workersEnded: await workersEnd(), ...output };
  } finally {
    await kernel.destroy();
  }
};
