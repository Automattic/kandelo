// Compile, link and run a Swift program inside a Kandelo guest on Node.js.
// apps/browser-demos/test/swift-in-guest.spec.ts runs the same steps in the
// browser host, from the same image (host/test/fixtures/swift-compiler.ts).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { ABI_CONTRACT_SECTION, readWasmCustomSectionPayload } from "../../../host/src/constants";
import { NodeKernelHost } from "../../../host/src/node-kernel-host";
import { readRustCompilerJob as readGuestJob } from "../../../host/test/fixtures/rust-guest-job";
import {
  createSwiftCompilerImage, swiftCompileArgv, swiftCompilerEnv, swiftLinkArgv,
} from "../../../host/test/fixtures/swift-compiler";

const args = process.argv.slice(2);
if (args.length !== 5) {
  console.error("Usage: guest-swift.ts <kernel.wasm> <kandelo-sdk.zip> <wasm-fork-instrument.wasm> " +
    "<swift-frontend.wasm> <swift-usr.zip>");
  process.exit(2);
}
const [kernelFile, sdk, instrumenter, frontend, swiftUsr] = args.map(path => Uint8Array.from(readFileSync(path!)));
const kernel = kernelFile!.buffer;
const kernelAbi = readWasmCustomSectionPayload(kernel, ABI_CONTRACT_SECTION);
assert.equal(kernelAbi?.byteLength, 32, "kernel is missing its program ABI contract");
const { image, assets } = await createSwiftCompilerImage(frontend!, swiftUsr!, sdk!, instrumenter!);

let sequence = 0;
async function run(host: NodeKernelHost, path: string, argv: string[]) {
  const id = `swift-guest-${++sequence}`;
  console.log(argv.join(" "));
  const started = Date.now();
  const { exit } = await host.spawnFromVfs(path, argv, {
    uid: 1000, gid: 1000, cwd: "/home/maker", env: swiftCompilerEnv,
    ownedJob: { id, timeoutMs: 900_000 },
  });
  void exit.catch(() => {});
  const result = await readGuestJob(host, id, 930_000);
  process.stdout.write(result.stdout);
  process.stderr.write(result.stderr);
  console.log(`  exit ${result.exitCode} (${((Date.now() - started) / 1000).toFixed(1)} s)`);
  assert.equal(result.exitCode, 0, argv.join(" "));
  return result;
}

const host = new NodeKernelHost({ rootfsImage: image, rootfsLazyAssets: assets, maxWorkers: 8 });
try {
  await host.init(kernel.slice(0));
  const version = await run(host, "/usr/bin/swift-frontend", ["swift-frontend", "--version"]);
  assert.match(version.stdout, /Swift version 6\.4\.2/);
  assert.match(version.stdout, /Target: wasm32-unknown-kandelo-musl/);
  await run(host, "/usr/bin/swift-frontend", swiftCompileArgv("posix.swift", "posix.o", "posix"));
  await run(host, "/usr/bin/wasm32posix-cc", swiftLinkArgv(["posix.o"], "posix.wasm"));
  const program = await host.readFileFromVfs("/home/maker/posix.wasm");
  assert(program, "posix.wasm is missing");
  const programAbi = readWasmCustomSectionPayload(Uint8Array.from(program).buffer, ABI_CONTRACT_SECTION);
  assert.deepEqual(programAbi, kernelAbi, "posix.wasm has a different program ABI contract");
  const result = await run(host, "/home/maker/posix.wasm", ["posix"]);
  assert.match(result.stdout, /Swift ARC and POSIX pipe passed/);
} finally {
  await host.destroy();
}
