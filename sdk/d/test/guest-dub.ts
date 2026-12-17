import assert from "node:assert/strict";
import { readFileSync, statSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { ABI_CONTRACT_SECTION, readWasmCustomSectionPayload } from "../../../host/src/constants";
import { NodeKernelHost } from "../../../host/src/node-kernel-host";
import { readRustCompilerJob as readGuestJob } from "../../../host/test/fixtures/rust-guest-job";
import {
  buildDubGuestImage,
  DUB_GUEST_CWD,
  DUB_GUEST_ENV,
  DUB_GUEST_PROGRAMS,
  DUB_GUEST_STEPS,
  type GuestDToolchain,
} from "./guest-dub-image";

const args = process.argv.slice(2);
if (args.length !== 4) {
  console.error(
    "Usage: guest-dub.ts <kernel.wasm> <kandelo-sdk.zip> <wasm-fork-instrument.wasm> <guest D usr tree | d.zip>",
  );
  process.exit(2);
}
const [kernelFile, cSdk, instrumenter, dSdk] = args;
const bytes = (path: string | URL) => Uint8Array.from(readFileSync(path));
const kernel = bytes(kernelFile).buffer;
const kernelAbi = readWasmCustomSectionPayload(kernel, ABI_CONTRACT_SECTION);
assert.equal(kernelAbi?.byteLength, 32, "kernel is missing its program ABI contract");

// A staged tree is copied into the image. The d-browser-bundle package's
// d.zip, which stages the ldc package's output, is served here and mounted at /usr as a lazy archive.
let bundleServer: Server | undefined;
let d: GuestDToolchain;
if (statSync(dSdk).isDirectory()) {
  d = { tree: dSdk };
} else {
  const archive = bytes(dSdk);
  const server = createServer((_request, response) => {
    response.writeHead(200, { "content-length": String(archive.byteLength) });
    response.end(archive);
  });
  bundleServer = server;
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolve());
  });
  const { port } = server.address() as AddressInfo;
  d = { archive, url: `http://127.0.0.1:${port}/d.zip` };
}
const image = await buildDubGuestImage({ cSdk: bytes(cSdk), instrumenter: bytes(instrumenter), d });

let commandNumber = 0;
async function run(host: NodeKernelHost, argv: string[]) {
  const id = `d-guest-${++commandNumber}`;
  const timeoutMs = 600_000;
  console.log(argv.join(" "));
  const { exit } = await host.spawnFromVfs(argv[0], argv, {
    cwd: DUB_GUEST_CWD,
    env: DUB_GUEST_ENV,
    ownedJob: { id, timeoutMs },
  });
  void exit.catch(() => {});
  const result = await readGuestJob(host, id, timeoutMs + 30_000);
  process.stdout.write(result.stdout);
  process.stderr.write(result.stderr);
  assert.equal(result.status, "completed");
  assert.equal(result.exitCode, 0, argv.join(" "));
  return result;
}

const assertProgramAbi = async (host: NodeKernelHost, path: string) => {
  const program = await host.readFileFromVfs(path);
  assert(program, `${path} is missing`);
  const programAbi = readWasmCustomSectionPayload(Uint8Array.from(program).buffer, ABI_CONTRACT_SECTION);
  assert.deepEqual(programAbi, kernelAbi, `${path} has a different program ABI contract`);
};

try {
  const online = new NodeKernelHost({ rootfsImage: image, maxTotalProcessMemoryBytes: 10 * 1024 ** 3, enableTcpNetwork: true });
  let cachedImage: Uint8Array;
  try {
    await online.init(kernel.slice(0));
    for (const step of DUB_GUEST_STEPS) {
      const result = await run(online, step.argv);
      if (step.stdout) assert.match(result.stdout, step.stdout);
    }
    for (const program of DUB_GUEST_PROGRAMS) await assertProgramAbi(online, program);
    cachedImage = await online.exportRootfsImage();
  } finally {
    await online.destroy();
  }

  // Reboot the saved filesystem without network egress and rebuild from the
  // package cache.
  const offline = new NodeKernelHost({ rootfsImage: cachedImage, maxTotalProcessMemoryBytes: 10 * 1024 ** 3, offlineEgressLink: true });
  try {
    await offline.init(kernel.slice(0));
    const rebuild = await run(offline, ["/usr/bin/dub", "run", "--skip-registry=all", "--force", "--verbose"]);
    assert.match(rebuild.stdout, /Building taggedalgebraic 1\.0\.1/);
    assert.match(rebuild.stdout, /DUB guest result 42/);
    await assertProgramAbi(offline, DUB_GUEST_PROGRAMS[0]);
  } finally {
    await offline.destroy();
  }
} finally {
  bundleServer?.close();
}
