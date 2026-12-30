import { BrowserComputer } from "../../../host/src/owner/browser/computer";
import { measureProgram, type ProgramWorkload, type ProgramSample } from "../../program-sample";

declare global {
  interface Window {
    prepareProgramBenchmark: (variantCount: number) => Promise<void>;
    runProgramBenchmark: (round: number, index: number, variant: string, workload: ProgramWorkload) => Promise<ProgramSample>;
  }
}

async function load(path: string): Promise<ArrayBuffer> {
  const response = await fetch(path);
  if (!response.ok) throw new Error(`Could not read benchmark asset ${path}: ${response.status}`);
  return response.arrayBuffer();
}

let kernel: ArrayBuffer;
let images: ArrayBuffer[];
window.prepareProgramBenchmark = async count => {
  [kernel, ...images] = await Promise.all([
    load("./kernel.wasm"),
    ...Array.from({ length: count }, (_, index) => load(`./image-${index}.kandelo-disk`)),
  ]);
};
window.runProgramBenchmark = (round, index, variant, workload) =>
  measureProgram(round, variant, workload, (onStdout, onStderr) => {
    const host = new BrowserComputer({ onStdout: (_pid, data) => onStdout(data), onStderr: (_pid, data) => onStderr(data) });
    return {
      ready: host.start({ from: new Uint8Array(images[index]), kernel: kernel.slice(0) }),
      run: async () => (await host.spawn(workload.argv[0], workload.argv, {
        cwd: workload.cwd, env: ["PATH=/usr/bin:/bin", "HOME=/tmp", "LC_ALL=C"],
      })).exit,
      destroy: () => host.destroy(),
    };
  });
