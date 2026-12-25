import { BrowserKernel } from "@host/browser-kernel-host";
import kernelWasmUrl from "@kernel-wasm?url";
import { MeasuredMachine } from "../machine";

let kernel: BrowserKernel | undefined;
let output = "";
const machine = new MeasuredMachine(() => kernel!);

Object.assign(window, {
  bench: {
    async boot(imageUrl: string) {
      const vfsImage = new Uint8Array(await (await fetch(imageUrl)).arrayBuffer());
      output = "";
      kernel = new BrowserKernel({
        kernelOwnedFs: true,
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
    errors: () => output,
    async destroy() { await kernel?.destroy(); kernel = undefined; },
  },
});
document.title = "ready";
