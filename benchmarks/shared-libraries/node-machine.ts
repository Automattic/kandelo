/** One measured Node machine in its own process, driven by measure.ts. */
import { readFileSync } from "node:fs";
import { NodeKernelHost } from "../../host/node/src/node-kernel-host";
import { GPU_LAUNCH, MeasuredMachine } from "./machine";

let host: NodeKernelHost | undefined;
let errors = "";
const machine = new MeasuredMachine(() => host!);
const methods: Record<string, (...args: any[]) => Promise<unknown>> = {
  async boot(image: string, gpu: boolean) {
    if (gpu) machine.launch = GPU_LAUNCH;
    host = new NodeKernelHost({
      maxWorkers: 4,
      // Node has no WebGL 2, so GL measurements use the tests' double.
      ...(gpu ? { kgpuWebGL2Factory: new URL("../../host/test/support/kgpu-webgl2-double.ts", import.meta.url).href } : {}),
      rootfsImage: new Uint8Array(readFileSync(image)),
      onStdout: (_pid, data) => machine.write(data),
      onStderr: (_pid, data) => { errors += new TextDecoder().decode(data); },
      onHostDiagnostic: (diagnostic) => { errors += JSON.stringify(diagnostic); },
    });
    await host.init();
  },
  run: (argv: string[]) => machine.run(argv),
  hold: (path: string) => machine.hold(path),
  groupMemory: () => machine.groupMemory(),
  errors: async () => errors,
  stats: () => host!.getWasmModuleCacheStats(),
};
process.on("message", async ({ id, name, args }: any) => {
  try {
    process.send!({ id, value: await methods[name]!(...args) });
  } catch (error) {
    process.send!({ id, error: `${String(error)} ${errors}` });
  }
});
