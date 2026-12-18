import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { findRepoRoot, tryResolveBinary } from "../src/binary-resolver";
import { ABI_CONTRACT_SECTION, readWasmCustomSectionPayload } from "../src/constants";
import { NodeKernelHost } from "../src/node-kernel-host";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { KANDELO_DEMO_CONFIG_PATH } from "../../web-libs/kandelo-session/src/demo-config";
import {
  DUB_SMOKE_OUTPUT,
  dubSmokeProbe,
  extendedShellImage,
  FORTRAN_SMOKE_OUTPUT,
  fortranSmokeProbe,
  imageLazyMembers,
  SWIFT_SMOKE_OUTPUT,
  swiftSmokeProbe,
  ZIG_SMOKE_OUTPUT,
  zigSmokeProbe,
} from "./fixtures/optional-shell-compilers";

// Boots the full shell built with optional compilers
// (`./run.sh local-build --with-package-group compilers-extra`,
// docs/package-management.md "Optional shell packages") and runs each
// compiler's existing check in that one machine: Fortran and Zig as in
// partial-image.test.ts, Swift as in sdk/swift/test/guest-swift.ts and D as in
// sdk/d/test/guest-dub.ts. Skipped unless the published shell records
// optional packages; KANDELO_REQUIRE_EXTENDED_SHELL=1 makes that a failure.
// It runs the check of every compiler the image records and fails on a
// recorded package it has no check for.
const repoRoot = findRepoRoot();
const extended = extendedShellImage(repoRoot);
const kernelPath = tryResolveBinary("kernel.wasm");
if (process.env.KANDELO_REQUIRE_EXTENDED_SHELL === "1" && (extended === null || kernelPath === null)) {
  throw new Error("Build the shell with ./run.sh local-build --with-package-group compilers-extra");
}

const COMPILERS = {
  "flang-browser-bundle": { member: "/usr/bin/flang", archive: "flang.zip" },
  "zig-browser-bundle": { member: "/usr/bin/zig", archive: "zig.zip" },
  "swift-browser-bundle": { member: "/usr/bin/swift-frontend", archive: "swift.zip" },
  "d-browser-bundle": { member: "/usr/bin/ldc2", archive: "d.zip" },
} as const;

function arrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

describe.skipIf(extended === null || kernelPath === null)("shell with optional compilers", () => {
  const imageBytes = () => new Uint8Array(readFileSync(extended!.path));

  // The compilers this image carries. Every package it records must have a
  // check here, so a new optional package cannot go untested.
  const carried = () => extended!.optional.map((name) => {
    if (!(name in COMPILERS)) throw new Error(`no check for optional package ${name}`);
    return name as keyof typeof COMPILERS;
  });

  it("records its optional packages and keeps the standard shell", () => {
    expect(carried().length).toBeGreaterThan(0);
    const fs = KandeloImageFs.create();
    fs.loadImage(imageBytes());
    // The standard demo config, byte for byte: optional packages add no
    // activity and remove none.
    const shellDir = join(repoRoot, "packages/registry/shell");
    const composed = mkdtempSync(join(tmpdir(), "kandelo-shell-demo-"));
    try {
      execFileSync(process.env.WASM_POSIX_XTASK_BIN!, [
        "vfs-image", "prepare-shell-demo",
        join(shellDir, "source-rootfs-shell-demo.json"),
        join(shellDir, "source-rootfs-shell-demo-profiles.json"),
        join(composed, "demo.json"),
      ], { stdio: "pipe" });
      expect(Buffer.from(fs.readFile(KANDELO_DEMO_CONFIG_PATH)))
        .toEqual(readFileSync(join(composed, "demo.json")));
    } finally {
      rmSync(composed, { recursive: true, force: true });
    }
    for (const path of ["/usr/bin/ffmpeg", "/usr/bin/scummvm", "/usr/bin/kandelo-cc"]) {
      expect(() => fs.lstat(path), path).not.toThrow();
    }
    for (const [name, { member }] of Object.entries(COMPILERS)) {
      if (carried().includes(name as keyof typeof COMPILERS)) expect(fs.isPathDeferred(member), member).toBe(true);
      else expect(() => fs.lstat(member), `${member} without ${name}`).toThrow();
    }
    for (const [uri, path] of imageLazyMembers(repoRoot, imageBytes())) {
      expect(statSync(path, { throwIfNoEntry: false })?.isFile(), `${uri} must name a published member at ${path}`)
        .toBe(true);
    }
  });

  it("runs every optional compiler in one machine", async () => {
    let stdout = "";
    let stderr = "";
    const lazy: string[] = [];
    const host = new NodeKernelHost({
      maxTotalProcessMemoryBytes: 10 * 1024 ** 3,
      rootfsImage: imageBytes(),
      // DUB fetches its dependency from code.dlang.org.
      enableTcpNetwork: true,
      onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
      onStderr: (_pid, data) => { stderr += new TextDecoder().decode(data); },
      onLazyDownload: (event) => {
        if (event.status !== "progress") lazy.push(`${event.status} ${event.url}`);
      },
    });
    const kernel = new Uint8Array(readFileSync(kernelPath!));
    await host.init(arrayBuffer(kernel));
    try {
      for (const { archive } of Object.values(COMPILERS)) {
        expect(lazy.some((event) => event.includes(archive)), `${archive} before first use`).toBe(false);
      }
      const probes = ([
        ["flang-browser-bundle", fortranSmokeProbe(repoRoot), [FORTRAN_SMOKE_OUTPUT]],
        ["zig-browser-bundle", zigSmokeProbe(repoRoot), [ZIG_SMOKE_OUTPUT]],
        ["swift-browser-bundle", swiftSmokeProbe(repoRoot), SWIFT_SMOKE_OUTPUT],
        ["d-browser-bundle", dubSmokeProbe(repoRoot), DUB_SMOKE_OUTPUT],
      ] as Array<[keyof typeof COMPILERS, string, RegExp[]]>).filter(([name]) => carried().includes(name));
      for (const [name, probe, expected] of probes) {
        stdout = "";
        stderr = "";
        const started = Date.now();
        const run = await host.spawnFromVfs("/bin/bash", ["bash", "-c", `set -eu\n${probe}`], {
          env: ["PATH=/usr/bin:/bin", "HOME=/home/maker", "TERM=xterm", "TMPDIR=/tmp"],
          cwd: "/home/maker",
          uid: 1000,
          gid: 1000,
          stdin: new Uint8Array(),
        });
        const status = await run.exit;
        console.log(`${name}: exit ${status} in ${((Date.now() - started) / 1000).toFixed(1)} s\n${stdout}`);
        expect(status, `${name}\nstdout=${stdout}\nstderr=${stderr}`).toBe(0);
        for (const pattern of expected) expect(stdout, name).toMatch(pattern);
        const archive = COMPILERS[name as keyof typeof COMPILERS].archive;
        expect(lazy.some((event) => event.startsWith("complete ") && event.includes(archive)), archive).toBe(true);
      }
      // Programs the guest compilers wrote carry the running kernel's ABI.
      const kernelAbi = readWasmCustomSectionPayload(kernel.buffer, ABI_CONTRACT_SECTION);
      const programs: Record<keyof typeof COMPILERS, string> = {
        "flang-browser-bundle": "/home/maker/fortran-smoke",
        "zig-browser-bundle": "/home/maker/zig-smoke/main.wasm",
        "swift-browser-bundle": "/home/maker/swift-smoke/posix.wasm",
        "d-browser-bundle": "/home/maker/d-smoke/kandelo-dub-check.wasm",
      };
      for (const program of carried().map((name) => programs[name])) {
        const bytes = await host.readFileFromVfs(program);
        expect(bytes, program).toBeTruthy();
        expect(readWasmCustomSectionPayload(Uint8Array.from(bytes!).buffer, ABI_CONTRACT_SECTION), program)
          .toEqual(kernelAbi);
      }
    } finally {
      await host.destroy().catch(() => {});
    }
  }, 3_600_000);
});
