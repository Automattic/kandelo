import { installBrowserSetImmediatePolyfill } from "../../host/src/browser-immediate-polyfill";
import { BrowserWorkerAdapter } from "../../host/src/worker-adapter-browser";
import { VirtualPlatformIO } from "../../host/src/vfs/vfs";
import { BrowserTimeProvider } from "../../host/src/vfs/time";
import { runSdkExecution } from "../../host/test/fixtures/grouped-sdk-execution";

installBrowserSetImmediatePolyfill();

async function read(path: string): Promise<ArrayBuffer> {
  const response = await fetch(path);
  if (!response.ok) throw Error(`Fetching ${path}: ${response.status}`);
  return response.arrayBuffer();
}

self.onmessage = async ({ data }: MessageEvent<{ grouped: boolean; batchSize: number }>) => {
  try {
    const { grouped } = data;
    const [kernelBytes, imageModuleBytes, ordinaryBytes, groupedBytes] = await Promise.all([
      read("/kernel.wasm"), read("/image.wasm"), read("/ordinary.wasm"),
      grouped ? read("/grouped.wasm") : null,
    ]);
    const result = await runSdkExecution({
      grouped, kernelBytes, imageModuleBytes, ordinaryBytes,
      programBytes: groupedBytes ?? ordinaryBytes,
      io: new VirtualPlatformIO([], new BrowserTimeProvider()),
      adapter: new BrowserWorkerAdapter(new URL("/process.mjs", self.location.href)),
      joinOnExit: false,
      relistenBatchSize: data.batchSize,
    });
    self.postMessage({ ...result, phaseRows: (globalThis as { phaseRows?: unknown }).phaseRows });
  } catch (error) {
    self.postMessage({ failure: String(error) });
  } finally {
    self.close();
  }
};
