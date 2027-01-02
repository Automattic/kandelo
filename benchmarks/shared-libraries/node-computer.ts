/** One measured Node computer in its own process, driven by measure.ts. */
import { readFileSync } from "node:fs";
import { NodeComputer, internals } from "../../host/src/owner/node/computer";
import { GPU_LAUNCH, MeasuredComputer } from "./computer";

let host: NodeComputer | undefined;
let errors = "";
const computer = new MeasuredComputer(() => internals(host!));
const methods: Record<string, (...args: any[]) => Promise<unknown>> = {
  async boot(image: string, gpu: boolean) {
    if (gpu) computer.launch = GPU_LAUNCH;
    host = new NodeComputer({
      maxWorkers: 4,
      onStdout: (_pid, data) => computer.write(data),
      onStderr: (_pid, data) => { errors += new TextDecoder().decode(data); },
      onHostDiagnostic: (diagnostic) => { errors += JSON.stringify(diagnostic); },
    }, {
      // Node has no WebGL 2, so GL measurements use the tests' double.
      ...(gpu ? { kgpuWebGL2Factory: new URL("../../host/test/support/kgpu-webgl2-double.ts", import.meta.url).href } : {}),
    });
    await host.start({ from: new Uint8Array(readFileSync(image)) });
  },
  run: (argv: string[]) => computer.run(argv),
  hold: (path: string) => computer.hold(path),
  groupMemory: () => computer.groupMemory(),
  errors: async () => errors,
  stats: () => internals(host!).getWasmModuleCacheStats(),
};
process.on("message", async ({ id, name, args }: any) => {
  try {
    process.send!({ id, value: await methods[name]!(...args) });
  } catch (error) {
    process.send!({ id, error: `${String(error)} ${errors}` });
  }
});
