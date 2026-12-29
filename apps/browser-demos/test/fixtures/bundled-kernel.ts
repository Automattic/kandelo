// The page bundled-process-churn.spec.ts builds for production: it runs one
// program of an image on a kernel of its own.
import { BrowserKernel } from "../../../../host/web/src/browser-kernel-host";

interface BundledKernelRun {
  kernelWasm: ArrayBuffer;
  vfsImage: Uint8Array;
  directSyscalls: boolean;
  /** The program is `/bin/<argv[0]>`. */
  argv: string[];
}

declare global {
  interface Window {
    runBundledKernel(run: BundledKernelRun): Promise<{ status: number; stdout: string; stderr: string }>;
  }
}

window.runBundledKernel = async ({ kernelWasm, vfsImage, directSyscalls, argv }) => {
  const output = { stdout: "", stderr: "" };
  const kernel = new BrowserKernel({
    directSyscalls,
    onStdout: (data: Uint8Array) => { output.stdout += new TextDecoder().decode(data); },
    onStderr: (data: Uint8Array) => { output.stderr += new TextDecoder().decode(data); },
  });
  try {
    await kernel.initFromImage({ kernelWasm, vfsImage });
    const child = await kernel.spawnFromVfs(`/bin/${argv[0]}`, argv, { uid: 1000, gid: 1000 });
    return { status: await child.exit, ...output };
  } finally {
    await kernel.destroy();
  }
};
