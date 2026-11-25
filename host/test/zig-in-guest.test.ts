// Boots the shell image with the Zig tools, as the browser app does, and
// builds the smoke project with the guest Zig compiler. Lazy files and
// archives resolve to the published package members under local-binaries.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { findRepoRoot, tryResolveBinary } from "../src/binary-resolver";
import { ABI_CONTRACT_SECTION, readWasmCustomSectionPayload } from "../src/constants";
import { NodeKernelHost } from "../src/node-kernel-host";
import {
  zigPartialManifest, zigProjectExecutables, zigProjectOutput, zigProjectSeedCommand, zigProjectSteps,
} from "./fixtures/zig-in-guest";

const repoRoot = findRepoRoot();
const manifest = zigPartialManifest(repoRoot);
const kernelPath = tryResolveBinary("kernel.wasm");
if (manifest === null && process.env.KANDELO_REQUIRE_GUEST_ZIG === "1") {
  throw new Error("Build the partial shell with zig-toolchain, kandelo-sdk-browser-bundle and wasm-fork-instrument");
}

function abiDigest(wasm: Uint8Array): Uint8Array | null {
  return readWasmCustomSectionPayload(wasm.slice().buffer as ArrayBuffer, ABI_CONTRACT_SECTION);
}

describe.skipIf(manifest === null || kernelPath === null)("Zig in the partial shell", () => {
  it("builds and runs a Zig file and a zig build project", async () => {
    const kernel = new Uint8Array(readFileSync(kernelPath!));
    let stdout = "";
    let stderr = "";
    const decoder = { out: new TextDecoder(), err: new TextDecoder() };
    const host = new NodeKernelHost({
      maxWorkers: 4,
      rootfsImage: new Uint8Array(readFileSync(join(repoRoot, "local-binaries/partial", manifest!.file))),
      enableTcpNetwork: false,
      onStdout: (_pid, bytes) => { stdout += decoder.out.decode(bytes, { stream: true }); },
      onStderr: (_pid, bytes) => { stderr += decoder.err.decode(bytes, { stream: true }); },
    });
    try {
      await host.init(kernel.slice().buffer as ArrayBuffer);
      const script = [zigProjectSeedCommand(), ...zigProjectSteps].join("\n");
      const process = await host.spawnFromVfs("/bin/bash", ["bash", "-lc", script], {
        cwd: "/home/maker", uid: 1000, gid: 1000,
        env: ["PATH=/usr/bin:/bin", "HOME=/home/maker", "TMPDIR=/tmp"],
      });
      expect(await process.exit, `stdout=${stdout}\nstderr=${stderr}`).toBe(0);
      expect(stdout).toBe(`0.17.1\n${zigProjectOutput}\n${zigProjectOutput}\n`);
      const digest = abiDigest(kernel);
      expect(digest).not.toBeNull();
      for (const path of zigProjectExecutables) {
        const wasm = await host.readFileFromVfs(path);
        expect(wasm, path).toBeTruthy();
        expect(abiDigest(wasm!), path).toEqual(digest);
      }
    } finally {
      await host.destroy();
    }
  }, 1_800_000);
});
