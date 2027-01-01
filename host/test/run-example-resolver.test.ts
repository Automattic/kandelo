import { describe, expect, it, vi } from "vitest";
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { gzipSync } from "node:zlib";
import { isWithinRealDirectory } from "../../examples/run-example-paths";
import { resolveRunExampleBuiltinPrograms } from "../../examples/run-example-builtins";
import { tryResolveBinary } from "../src/shared/binary-resolver";


// This file hands each guest a 45s budget via runCentralizedProgram's
// `timeout`. Vitest's 5s default wall budget is smaller than that, so on any
// machine slower than a quiet CI runner the wall clock fires first and reports
// "Test timed out in 5000ms" instead of the guest timeout the test declared.
// Give the wall budget room to contain the guest budget; the guest timeout
// still fails the test with its own stdout/stderr diagnostics.
vi.setConfig({ testTimeout: 90_000 });

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, "..", "..");
const runExample = join(repoRoot, "examples", "run-example.ts");
const spawnSmokeWasm = join(repoRoot, "examples", "spawn-smoke.wasm");

describe("run-example exec resolver", () => {
  it("runs an absolute program path that has no .wasm suffix", () => {
    // Cross-built programs for a target without an executable suffix are
    // still Wasm modules; FFmpeg's FATE launches `…/ffmpeg` this way via
    // --target-exec.
    const dir = mkdtempSync(join(tmpdir(), "run-example-nosuffix-"));
    try {
      const program = join(dir, "hello");
      writeFileSync(program, readFileSync(join(repoRoot, "examples", "hello.wasm")));
      const result = spawnSync(
        process.execPath,
        ["--experimental-wasm-exnref", "--import", "tsx/esm", runExample, program],
        {
          cwd: repoRoot,
          encoding: "utf8",
          timeout: 60_000,
          input: "",
          env: { ...process.env, KANDELO_RUNNER_BUILTINS: "explicit" },
        },
      );
      expect(result.status, result.stderr).toBe(0);
      expect(result.stdout).toContain("Hello from musl on kandelo!");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  const payload = Buffer.from("one\ntwo\nthree\n");
  it.for([
    // xz decides by the name it is started under; funzip is its own program.
    { name: "xzcat", program: "programs/xz.wasm", input: () => run(["xz"], payload) },
    { name: "funzip", program: "programs/unzip/funzip.wasm", input: () => gzipSync(payload) },
  ])("$name does what its own name says", ({ name, program, input }, context) => {
    if (!tryResolveBinary(program)) return context.skip();
    expect(run([name], input())).toEqual(payload);
  });

  function run(args: string[], input: Buffer): Buffer {
    const result = spawnSync(
      process.execPath,
      ["--experimental-wasm-exnref", "--import", "tsx/esm", runExample, ...args],
      { cwd: repoRoot, timeout: 60_000, input },
    );
    expect(result.status, result.stderr.toString()).toBe(0);
    return result.stdout;
  }

  it("skips generic built-in package resolution for explicit-only consumers", () => {
    const resolved = resolveRunExampleBuiltinPrograms(
      { KANDELO_RUNNER_BUILTINS: "explicit" },
      () => {
        throw new Error("legacy package resolver must not run");
      },
    );

    expect(resolved).toEqual({
      programs: {},
      snapshotNames: new Set(),
    });
  });

  it("rejects unknown built-in package modes", () => {
    expect(() =>
      resolveRunExampleBuiltinPrograms(
        { KANDELO_RUNNER_BUILTINS: "legacy-ish" },
        () => ({ programs: {}, snapshotNames: new Set() }),
      )
    ).toThrow(/KANDELO_RUNNER_BUILTINS/);
  });

  it("loads unrelated examples without probing legacy flat paths for multi-member packages", () => {
    const source = readFileSync(runExample, "utf8");
    const projection = JSON.parse(
      readFileSync(
        join(repoRoot, "packages", "registry", "program-packages.json"),
        "utf8",
      ),
    ) as {
      packages: Record<string, {
        members: Array<{ kind: string; mirrorPath: string }>;
      }>;
    };
    const probes = new Set(
      [...source.matchAll(/tryResolveBinary\("([^"]+)"\)/g)]
        .map((match) => match[1]),
    );
    const legacyMultiMemberProbes: string[] = [];
    for (const packageProjection of Object.values(projection.packages)) {
      if (packageProjection.members.length < 2) continue;
      for (const member of packageProjection.members) {
        if (member.kind !== "output") continue;
        const basename = member.mirrorPath.split("/").at(-1);
        if (basename && probes.has(`programs/${basename}`)) {
          legacyMultiMemberProbes.push(`programs/${basename}`);
        }
      }
    }
    expect(legacyMultiMemberProbes).toEqual([]);

    const cacheRoot = mkdtempSync(join(tmpdir(), "kandelo-run-example-load-"));
    try {
      const result = spawnSync(
        process.execPath,
        ["--import", "tsx/esm", runExample],
        {
          cwd: repoRoot,
          env: {
            ...process.env,
            // This intentionally does not match any checked-out binaries
            // mirror. No-argument usage must return before package probing;
            // otherwise this sentinel cache makes the test fail closed.
            WASM_POSIX_BINARY_CACHE_ROOT: cacheRoot,
            WASM_POSIX_DEPS_REGISTRY: "packages/registry",
          },
          encoding: "utf8",
          timeout: 30_000,
        },
      );

      expect(result.status).toBe(1);
      expect(result.stderr).toContain(
        "Usage: npx tsx examples/run-example.ts <name>",
      );
      expect(result.stderr).not.toContain("Legacy flat resolver path");
      expect(result.stderr).not.toContain("Package artifact closure");
    } finally {
      rmSync(cacheRoot, { recursive: true, force: true });
    }
  });

  it("compares canonical workdir paths without allowing symlink escapes", () => {
    const tempDir = mkdtempSync(join(tmpdir(), "kandelo-workdir-boundary-"));
    const realWorkdir = join(tempDir, "real-workdir");
    const workdirAlias = join(tempDir, "workdir-alias");
    const outsideDir = join(tempDir, "outside");
    const guestProgram = join(realWorkdir, "guest-program");
    const outsideProgram = join(outsideDir, "host-program");
    const escapedProgram = join(realWorkdir, "escaped-program");
    try {
      mkdirSync(realWorkdir);
      mkdirSync(outsideDir);
      writeFileSync(guestProgram, "guest");
      writeFileSync(outsideProgram, "host");
      symlinkSync(realWorkdir, workdirAlias, "dir");
      symlinkSync(outsideProgram, escapedProgram, "file");

      expect(isWithinRealDirectory(workdirAlias, guestProgram)).toBe(true);
      expect(isWithinRealDirectory(workdirAlias, escapedProgram)).toBe(false);
    } finally {
      rmSync(tempDir, { recursive: true, force: true });
    }
  });

  it("does not resolve native host executables outside KERNEL_CWD as guest programs", () => {
    const tempDir = mkdtempSync(join(tmpdir(), "kandelo-host-native-"));
    const nativeLikeBinary = join(tempDir, "host-tool");
    try {
      writeFileSync(nativeLikeBinary, Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0]));

      const result = spawnSync(
        process.execPath,
        [
          "--experimental-wasm-exnref",
          "--import",
          "tsx/esm",
          runExample,
          spawnSmokeWasm,
          nativeLikeBinary,
        ],
        {
          cwd: repoRoot,
          env: {
            ...process.env,
            KERNEL_CWD: repoRoot,
            TIMEOUT: "30000",
          },
          encoding: "utf8",
          timeout: 45_000,
        },
      );

      expect(result.status).toBe(1);
      expect(result.stderr).toContain("No such file or directory");
      expect(result.stderr).not.toContain("Exec format error");
      expect(result.stderr).not.toContain("WebAssembly.compile()");
    } finally {
      rmSync(tempDir, { recursive: true, force: true });
    }
  });

  it("materializes a rootfs executable without host exec mappings", () => {
    const result = spawnSync(
      process.execPath,
      [
        "--experimental-wasm-exnref",
        "--import",
        "tsx/esm",
        runExample,
        spawnSmokeWasm,
      ],
      {
        cwd: repoRoot,
        env: {
          ...process.env,
          KANDELO_RUNNER_VFS: "isolated",
          KANDELO_RUNNER_BUILTINS: "explicit",
          TIMEOUT: "30000",
        },
        encoding: "utf8",
        timeout: 45_000,
      },
    );

    expect(result.status, `${result.error ?? ""}\n${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("spawned-ok");
    expect(result.stdout).toContain("OK");
    expect(result.stderr).not.toContain("LazyHttpResponseError");
  }, 45_000);
});
