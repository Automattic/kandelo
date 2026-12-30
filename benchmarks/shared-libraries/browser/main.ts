import { BrowserKernel, internals } from "@host/browser-kernel-host";
import kernelWasmUrl from "@kernel-wasm?url";
import { GPU_LAUNCH, MeasuredMachine } from "../machine";

let kernel: BrowserKernel | undefined;
let output = "";
const machine = new MeasuredMachine(() => internals(kernel!));

Object.assign(window, {
  bench: {
    async boot(imageUrl: string, gpu: boolean) {
      if (gpu) machine.launch = GPU_LAUNCH;
      const vfsImage = new Uint8Array(await (await fetch(imageUrl)).arrayBuffer());
      output = "";
      kernel = new BrowserKernel({
        onStdout: (_pid: number, data: Uint8Array) => machine.write(data),
        onStderr: (_pid: number, data: Uint8Array) => { output += new TextDecoder().decode(data); },
        onHostDiagnostic: (diagnostic: unknown) => { output += JSON.stringify(diagnostic); },
      }, {
        ...(gpu ? { gpuExecutorUrl: "/kandelo_gpu_executor32.wasm" } : {}),
      });
      await kernel.start({ from: vfsImage, kernel: await (await fetch(kernelWasmUrl)).arrayBuffer() });
    },
    run: (argv: string[]) => machine.run(argv),
    hold: (path: string) => machine.hold(path),
    stats: () => internals(kernel!).getWasmModuleCacheStats(),
    groupMemory: () => machine.groupMemory(),
    errors: () => output,
    async destroy() { await kernel?.destroy(); kernel = undefined; },
  },
});
document.title = "ready";
