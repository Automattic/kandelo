import { BrowserKernel } from "../../../host/web/src/browser-kernel-host";
import kernelWasmUrl from "@kernel-wasm?url";
import { GPU_LAUNCH, MeasuredMachine } from "../machine";

let kernel: BrowserKernel | undefined;
let output = "";
const machine = new MeasuredMachine(() => kernel!);

Object.assign(window, {
  bench: {
    async boot(imageUrl: string, gpu: boolean) {
      if (gpu) machine.launch = GPU_LAUNCH;
      const vfsImage = new Uint8Array(await (await fetch(imageUrl)).arrayBuffer());
      output = "";
      kernel = new BrowserKernel({
        kernelOwnedFs: true,
        ...(gpu ? { gpuExecutorUrl: "/kandelo_gpu_executor32.wasm" } : {}),
        onStdout: machine.write,
        onStderr: (data: Uint8Array) => { output += new TextDecoder().decode(data); },
        onHostDiagnostic: (diagnostic: unknown) => { output += JSON.stringify(diagnostic); },
      });
      await kernel.initFromImage({
        kernelWasm: await (await fetch(kernelWasmUrl)).arrayBuffer(), vfsImage,
      });
    },
    run: (argv: string[]) => machine.run(argv),
    hold: (path: string) => machine.hold(path),
    stats: () => kernel!.getWasmModuleCacheStats(),
    groupMemory: () => machine.groupMemory(),
    errors: () => output,
    async destroy() { await kernel?.destroy(); kernel = undefined; },
  },
});
document.title = "ready";
