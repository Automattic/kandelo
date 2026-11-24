// Compile, link and run a Swift program inside a Kandelo guest on Node.js.
//
// The guest has the Kandelo C/C++ SDK, wasm-fork-instrument and the /usr tree
// that sdk/swift/build-guest.sh stages: swift-frontend, the Swift resource
// directory and the static standard library.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { ABI_CONTRACT_SECTION, readWasmCustomSectionPayload } from "../../../host/src/constants";
import { NodeKernelHost } from "../../../host/src/node-kernel-host";
import { readRustCompilerJob as readGuestJob } from "../../../host/test/fixtures/rust-guest-job";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { installGuestToolchain } from "../../../images/vfs/scripts/build-kandelo-build-image";
import { walkAndWrite } from "../../../images/vfs/scripts/vfs-image-helpers";

const args = process.argv.slice(2);
if (args.length !== 4) {
  console.error("Usage: guest-swift.ts <kernel.wasm> <kandelo-sdk.zip> <wasm-fork-instrument.wasm> <guest Swift usr tree>");
  process.exit(2);
}
const [kernelFile, cSdk, instrumenter, swiftUsr] = args;
const bytes = (path: string | URL) => Uint8Array.from(readFileSync(path));
const kernel = bytes(kernelFile).buffer;
const kernelAbi = readWasmCustomSectionPayload(kernel, ABI_CONTRACT_SECTION);
assert.equal(kernelAbi?.byteLength, 32, "kernel is missing its program ABI contract");

const fs = KandeloImageFs.create();
fs.setImageCapacity(1536 * 1024 ** 2);
for (const dir of ["/usr", "/usr/bin", "/root", "/work"]) fs.mkdir(dir, 0o755);
fs.mkdir("/tmp", 0o1777);
installGuestToolchain(fs, bytes(cSdk));
fs.writeFile("/usr/bin/wasm-fork-instrument", bytes(instrumenter), 0o755);
walkAndWrite(fs, swiftUsr, "/usr", { preserveMode: true, preserveSymlinks: true });
fs.writeFile("/work/posix.swift", bytes(new URL("posix.swift", import.meta.url)), 0o644);

let commandNumber = 0;
async function run(host: NodeKernelHost, argv: string[]) {
  const id = `swift-guest-${++commandNumber}`;
  const timeoutMs = 900_000;
  console.log(argv.join(" "));
  const started = Date.now();
  const { exit } = await host.spawnFromVfs(argv[0], argv, {
    cwd: "/work",
    env: ["PATH=/usr/bin:/bin", "HOME=/root", "TMPDIR=/tmp"],
    ownedJob: { id, timeoutMs },
  });
  void exit.catch(() => {});
  const result = await readGuestJob(host, id, timeoutMs + 30_000);
  process.stdout.write(result.stdout);
  process.stderr.write(result.stderr);
  console.log(`  (${((Date.now() - started) / 1000).toFixed(1)} s)`);
  assert.equal(result.status, "completed");
  assert.equal(result.exitCode, 0, argv.join(" "));
  return result;
}

const targetArgs = readFileSync(`${swiftUsr}/share/swift/swiftc-target.args`, "utf8").trim().split("\n");
const staticDir = "/usr/lib/swift_static/kandelo";
const host = new NodeKernelHost({ rootfsImage: await fs.saveImage(), maxWorkers: 10 });
try {
  await host.init(kernel.slice(0));
  const version = await run(host, ["/usr/bin/swift-frontend", "--version"]);
  assert.match(version.stdout, /Swift version 6\.4\.2/);
  assert.match(version.stdout, /Target: wasm32-unknown-kandelo-musl/);
  await run(host, [
    "/usr/bin/swift-frontend", "-frontend", "-c", "-primary-file", "posix.swift",
    "-o", "posix.o", "-module-name", "posix", "-parse-as-library",
    "-target", "wasm32-unknown-kandelo-musl",
    "-sdk", "/usr/lib/kandelo/wasm32posix/sysroot", "-resource-dir", "/usr/lib/swift",
    "-disable-implicit-concurrency-module-import",
    "-disable-implicit-string-processing-module-import",
    ...targetArgs,
  ]);
  await run(host, [
    "/usr/bin/wasm32posix-cc", "-pthread", "-o", "posix.wasm", "posix.o",
    `${staticDir}/wasm32/swiftrt.o`, `-L${staticDir}`, `@${staticDir}/static-executable-args.lnk`,
  ]);
  const program = await host.readFileFromVfs("/work/posix.wasm");
  assert(program, "posix.wasm is missing");
  const programAbi = readWasmCustomSectionPayload(Uint8Array.from(program).buffer, ABI_CONTRACT_SECTION);
  assert.deepEqual(programAbi, kernelAbi, "posix.wasm has a different program ABI contract");
  const result = await run(host, ["/work/posix.wasm"]);
  assert.match(result.stdout, /Swift ARC and POSIX pipe passed/);
} finally {
  await host.destroy();
}
