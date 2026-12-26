import { readFileSync } from "node:fs";
import process from "node:process";

import { resolveBinary } from "../../src/binary-resolver";
import { NodeKernelHost } from "../../src/node-kernel-host";

function readArrayBuffer(path: string | URL): ArrayBuffer {
  const bytes = readFileSync(path);
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

let output = "";
let pid = 0;
let mappedBytes = 0;
const host = new NodeKernelHost({
  onStderr: (_pid, bytes) => process.stderr.write(bytes),
  onStdout: (_pid, bytes) => {
    output += new TextDecoder().decode(bytes);
    if (mappedBytes === 0 && output.endsWith("\n")) {
      mappedBytes = process.memoryUsage.rss();
      // End of input lets the program exit.
      host.setStdinData(pid, new Uint8Array());
    }
  },
});
await host.init(readArrayBuffer(resolveBinary("kernel.wasm")));
const beforeBytes = process.memoryUsage.rss();
try {
  const exitCode = await host.spawn(
    readArrayBuffer(new URL("./mmap-untouched-pages.wasm", import.meta.url)),
    ["mmap-untouched-pages"],
    { onStarted: (started) => { pid = started; } },
  );
  process.stdout.write(`${JSON.stringify({ beforeBytes, mappedBytes, output, exitCode })}\n`);
} finally {
  await host.destroy();
}
