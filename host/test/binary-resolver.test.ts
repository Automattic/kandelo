import { parseManifest } from "../../tools/mkrootfs/src/manifest.ts";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { createHash, randomUUID } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  realpathSync,
  renameSync,
  rmdirSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { execFileSync } from "node:child_process";
import { basename, dirname, join, relative } from "node:path";
import { tmpdir } from "node:os";
import {
  binariesDir,
  binaryLibraryCacheRoot,
  binaryProgramCacheRoot,
  findRepoRoot,
  LAZY_BINARIES_URL_PREFIX,
  localBinariesDir,
  programOutputClosureRelPaths,
  programWasmArtifactPolicy,
  resetBinaryResolverManifestCacheForTests,
  resolveBinary,
  resolveDirectProgramPackageArtifact,
  resolveProgramOriginalWasmArtifact,
  resolveLazyAssetPath,
  resolveLazyAssetPaths,
  resolveIndependentBinaries,
  setBundledProgramPackageIndexPathForTests,
  setProgramIndexContextCheckerForTests,
  sourceOnlyBinaryRoot,
  tryResolveBinary,
  tryResolveBinaries,
  tryResolveBinarySet,
} from "../src/binary-resolver";
import {
  ABI_VERSION,
  HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS,
} from "../src/generated/abi";
import {
  resolvePolicyBoundVfsWasmArtifact,
  tryResolveVfsArtifact,
} from "../../images/vfs/scripts/shell-vfs-build";

const cleanupDirs = new Set<string>();
const cleanupEmptyDirs = new Set<string>();
let savedXdgCacheHome: string | undefined;
let savedBinaryCacheRoot: string | undefined;
let hadSavedBinaryCacheRoot = false;
let savedRegistry: string | undefined;
let hadSavedRegistry = false;
let savedResolverRepoRoot: string | undefined;
let hadSavedResolverRepoRoot = false;
let savedResolutionPolicy: string | undefined;
let hadSavedResolutionPolicy = false;
let savedSourceOnlyBinaryRoot: string | undefined;
let hadSavedSourceOnlyBinaryRoot = false;
let fixtureRegistryRoot = "";
let fixtureRegistryIdentities: Record<string, unknown> = {};
let fixtureRegistryPackages: Record<string, unknown> = {};

beforeEach(() => {
  hadSavedBinaryCacheRoot = Object.prototype.hasOwnProperty.call(
    process.env,
    "WASM_POSIX_BINARY_CACHE_ROOT",
  );
  savedBinaryCacheRoot = process.env.WASM_POSIX_BINARY_CACHE_ROOT;
  delete process.env.WASM_POSIX_BINARY_CACHE_ROOT;
  savedXdgCacheHome = process.env.XDG_CACHE_HOME;
  const cacheHome = mkdtempSync(join(tmpdir(), "kandelo-resolver-xdg-cache-"));
  cleanupDirs.add(cacheHome);
  process.env.XDG_CACHE_HOME = cacheHome;
  hadSavedRegistry = Object.prototype.hasOwnProperty.call(
    process.env,
    "WASM_POSIX_DEPS_REGISTRY",
  );
  savedRegistry = process.env.WASM_POSIX_DEPS_REGISTRY;
  hadSavedResolverRepoRoot = Object.prototype.hasOwnProperty.call(
    process.env,
    "WASM_POSIX_BINARY_RESOLVER_REPO_ROOT",
  );
  savedResolverRepoRoot = process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT;
  delete process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT;
  hadSavedResolutionPolicy = Object.prototype.hasOwnProperty.call(
    process.env,
    "WASM_POSIX_RESOLUTION_POLICY",
  );
  savedResolutionPolicy = process.env.WASM_POSIX_RESOLUTION_POLICY;
  delete process.env.WASM_POSIX_RESOLUTION_POLICY;
  hadSavedSourceOnlyBinaryRoot = Object.prototype.hasOwnProperty.call(
    process.env,
    "WASM_POSIX_SOURCE_ONLY_BINARY_ROOT",
  );
  savedSourceOnlyBinaryRoot = process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT;
  delete process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT;
  fixtureRegistryRoot = mkdtempSync(
    join(tmpdir(), "kandelo-resolver-registry-"),
  );
  cleanupDirs.add(fixtureRegistryRoot);
  fixtureRegistryIdentities = {};
  fixtureRegistryPackages = {};
  writeFixtureRegistryIndex();
  process.env.WASM_POSIX_DEPS_REGISTRY = fixtureRegistryRoot;
  setBundledProgramPackageIndexPathForTests(null);
  setProgramIndexContextCheckerForTests(() => {});
  resetBinaryResolverManifestCacheForTests();
});

afterEach(() => {
  for (const dir of cleanupDirs) {
    rmSync(dir, { recursive: true, force: true });
  }
  for (const dir of cleanupEmptyDirs) {
    try {
      rmdirSync(dir);
    } catch {
      // Keep any non-empty resolver cache directories owned by the user.
    }
  }
  cleanupDirs.clear();
  cleanupEmptyDirs.clear();
  setBundledProgramPackageIndexPathForTests(null);
  setProgramIndexContextCheckerForTests(null);
  resetBinaryResolverManifestCacheForTests();
  if (savedXdgCacheHome === undefined) {
    delete process.env.XDG_CACHE_HOME;
  } else {
    process.env.XDG_CACHE_HOME = savedXdgCacheHome;
  }
  if (hadSavedBinaryCacheRoot) {
    process.env.WASM_POSIX_BINARY_CACHE_ROOT = savedBinaryCacheRoot ?? "";
  } else {
    delete process.env.WASM_POSIX_BINARY_CACHE_ROOT;
  }
  if (hadSavedRegistry) {
    process.env.WASM_POSIX_DEPS_REGISTRY = savedRegistry ?? "";
  } else {
    delete process.env.WASM_POSIX_DEPS_REGISTRY;
  }
  if (hadSavedResolverRepoRoot) {
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT =
      savedResolverRepoRoot ?? "";
  } else {
    delete process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT;
  }
  if (hadSavedResolutionPolicy) {
    process.env.WASM_POSIX_RESOLUTION_POLICY = savedResolutionPolicy ?? "";
  } else {
    delete process.env.WASM_POSIX_RESOLUTION_POLICY;
  }
  if (hadSavedSourceOnlyBinaryRoot) {
    process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT =
      savedSourceOnlyBinaryRoot ?? "";
  } else {
    delete process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT;
  }
});

function uleb128(n: number): number[] {
  const bytes: number[] = [];
  do {
    let byte = n & 0x7f;
    n >>>= 7;
    if (n !== 0) byte |= 0x80;
    bytes.push(byte);
  } while (n !== 0);
  return bytes;
}

function sleb128I32(n: number): number[] {
  const bytes: number[] = [];
  for (;;) {
    let byte = n & 0x7f;
    n >>= 7;
    const signBit = (byte & 0x40) !== 0;
    if ((n === 0 && !signBit) || (n === -1 && signBit)) {
      bytes.push(byte);
      return bytes;
    }
    bytes.push(byte | 0x80);
  }
}

function section(id: number, payload: number[]): number[] {
  return [id, ...uleb128(payload.length), ...payload];
}

function nameBytes(name: string): number[] {
  const encoded = new TextEncoder().encode(name);
  return [...uleb128(encoded.length), ...encoded];
}

function functionBody(instructions: number[]): number[] {
  const body = [0x00, ...instructions, 0x0b];
  return [...uleb128(body.length), ...body];
}

function executableWasmWithAbi(abi: number): Uint8Array {
  const bytes: number[] = [
    0x00, 0x61, 0x73, 0x6d,
    0x01, 0x00, 0x00, 0x00,
  ];

  bytes.push(...section(1, [0x01, 0x60, 0x00, 0x01, 0x7f]));
  bytes.push(...section(3, [0x02, 0x00, 0x00]));
  bytes.push(...section(7, [
    0x02,
    ...nameBytes("__abi_version"), 0x00, 0x00,
    ...nameBytes("_start"), 0x00, 0x01,
  ]));
  bytes.push(...section(10, [
    0x02,
    ...functionBody([0x41, ...sleb128I32(abi)]),
    ...functionBody([0x41, 0x00]),
  ]));

  return new Uint8Array(bytes);
}

/**
 * A library side module's grouped variant in miniature: it exports a library
 * function, has no `_start` and imports the shared memory of a memory group,
 * so the executable-program policy refuses it on two counts.
 */
function groupedSideModuleWasm(): Uint8Array {
  const bytes: number[] = [
    0x00, 0x61, 0x73, 0x6d,
    0x01, 0x00, 0x00, 0x00,
  ];
  bytes.push(...section(1, [0x01, 0x60, 0x00, 0x01, 0x7f]));
  bytes.push(...section(2, [
    0x01,
    ...nameBytes("kandelo.memory-group.v3"), ...nameBytes("memory"),
    0x02, 0x03, 0x01, 0x01,
  ]));
  bytes.push(...section(3, [0x01, 0x00]));
  bytes.push(...section(7, [0x01, ...nameBytes("udev_new"), 0x00, 0x00]));
  bytes.push(...section(10, [0x01, ...functionBody([0x41, 0x00])]));
  return new Uint8Array(bytes);
}

function kernelWasmWithExports(
  abi: number,
  exportNames: readonly string[] = HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS,
): Uint8Array {
  const bytes: number[] = [
    0x00, 0x61, 0x73, 0x6d,
    0x01, 0x00, 0x00, 0x00,
  ];

  bytes.push(...section(1, [0x01, 0x60, 0x00, 0x01, 0x7f]));
  bytes.push(...section(3, [0x01, 0x00]));
  bytes.push(...section(7, [
    ...uleb128(exportNames.length),
    ...exportNames.flatMap((name) => [...nameBytes(name), 0x00, 0x00]),
  ]));
  bytes.push(...section(10, [
    0x01,
    ...functionBody([0x41, ...sleb128I32(abi)]),
  ]));

  return new Uint8Array(bytes);
}

function fixtureClosureRelPaths(names: readonly string[]): string[] {
  const testRoot = "programs/wasm32/__binary_resolver_test__";
  const dir = `${testRoot}/${randomUUID()}`;
  cleanupDirs.add(join(localBinariesDir(), dir));
  cleanupDirs.add(join(binariesDir(), dir));
  for (const root of [localBinariesDir(), binariesDir()]) {
    cleanupEmptyDirs.add(join(root, testRoot));
    cleanupEmptyDirs.add(join(root, "programs/wasm32"));
    cleanupEmptyDirs.add(join(root, "programs"));
    cleanupEmptyDirs.add(root);
  }
  return names.map((name) => `${dir}/${name}`);
}

function fixtureRelPath(extension: ".wasm" | ".vfs" | ".kandelo-disk" | ".dat"): string {
  return fixtureClosureRelPaths([`artifact${extension}`])[0];
}

function candidatePath(root: string, relPath: string): string {
  return join(root, relPath);
}

function writeCandidate(root: string, relPath: string, bytes: Uint8Array): string {
  const path = candidatePath(root, relPath);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, bytes);
  return path;
}

interface MultiOutputFixture {
  name: string;
  members: Array<{
    relPath: string;
    sourceArtifact: string;
  }>;
}

function fixturePackageName(): string {
  return `binary-resolver-test-${randomUUID()}`;
}

function fixturePackageDirectory(name: string): string {
  const directory = join(fixtureRegistryRoot, name);
  cleanupDirs.add(directory);
  return directory;
}

function writeFixturePackageManifest(name: string, manifest: string): string {
  const directory = fixturePackageDirectory(name);
  mkdirSync(directory, { recursive: true });
  const manifestPath = join(directory, "package.toml");
  writeFileSync(manifestPath, manifest);
  resetBinaryResolverManifestCacheForTests();
  return manifestPath;
}

interface FixtureProjectionMember {
  kind: "output" | "runtime-file";
  sourceArtifact: string;
  mirrorPath: string;
  outputName?: string;
  forkInstrumentation?: "auto" | "disabled";
  originalWasm?: string;
  guestPath?: string;
  mode?: number;
  sideModule?: true;
}

interface FixtureDependencyIdentity {
  packageName: string;
  manifestSha256: string;
  cacheKey: string;
}

function fixtureCacheKey(packageName: string, arch = "wasm32"): string {
  return createHash("sha256")
    .update(`binary-resolver fixture:${packageName}:${arch}`)
    .digest("hex");
}

function writeFixtureRegistryIndex(): void {
  writeFileSync(
    join(fixtureRegistryRoot, "program-packages.json"),
    `${JSON.stringify({
      format: "kandelo-program-packages-v2",
      identities: fixtureRegistryIdentities,
      packages: fixtureRegistryPackages,
    }, null, 2)}\n`,
  );
  resetBinaryResolverManifestCacheForTests();
}

function writeFixturePackageProjection(
  name: string,
  members: FixtureProjectionMember[],
  arches = ["wasm32"],
  cacheKeys = Object.fromEntries(
    arches.map((arch) => [arch, fixtureCacheKey(name, arch)]),
  ),
  dependencyClosures: Record<string, FixtureDependencyIdentity[]> =
    Object.fromEntries(arches.map((arch) => [arch, []])),
): void {
  const manifestPath = join(fixturePackageDirectory(name), "package.toml");
  const manifestSha256 = createHash("sha256")
    .update(readFileSync(manifestPath))
    .digest("hex");
  fixtureRegistryIdentities[name] = {
    manifestSha256,
    cacheKeys: {
      wasm32: cacheKeys.wasm32 ?? fixtureCacheKey(name, "wasm32"),
      wasm64: cacheKeys.wasm64 ?? fixtureCacheKey(name, "wasm64"),
    },
  };
  fixtureRegistryPackages[name] = {
    manifestSha256,
    arches,
    cacheKeys,
    dependencyClosures,
    members,
  };
  writeFixtureRegistryIndex();
}

function writeFixturePackageIdentity(
  name: string,
  cacheKeys: Record<string, string> = {
    wasm32: fixtureCacheKey(name, "wasm32"),
    wasm64: fixtureCacheKey(name, "wasm64"),
  },
): FixtureDependencyIdentity {
  const manifestPath = join(fixturePackageDirectory(name), "package.toml");
  const manifestSha256 = createHash("sha256")
    .update(readFileSync(manifestPath))
    .digest("hex");
  fixtureRegistryIdentities[name] = { manifestSha256, cacheKeys };
  writeFixtureRegistryIndex();
  return {
    packageName: name,
    manifestSha256,
    cacheKey: cacheKeys.wasm32!,
  };
}

describe("kernel artifact exec authority", () => {
  it.each([
    {
      description: "exports legacy exec entrypoints alongside target-aware ones",
      exports: [
        ...HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS,
        "kernel_exec_prepare",
        "kernel_exec_setup",
        "kernel_exec_setup_for_thread",
        "kernel_execve",
        "kernel_execveat",
      ],
    },
    {
      description: "lacks a required child-allocation export",
      exports: HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS.filter(
        (name) => name !== "kernel_fork_process",
      ),
    },
  ])("rejects a kernel that $description", ({ exports }) => {
    const sourceRepo = mkdtempSync(join(tmpdir(), "kandelo-kernel-resolver-"));
    cleanupDirs.add(sourceRepo);
    writeFileSync(join(sourceRepo, "Cargo.toml"), "[workspace]\n");
    writeFileSync(
      join(sourceRepo, "package.json"),
      JSON.stringify({ name: "kandelo" }),
    );
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = sourceRepo;

    writeCandidate(
      join(sourceRepo, "local-binaries"),
      "kernel.wasm",
      kernelWasmWithExports(ABI_VERSION, exports),
    );
    const targetAware = writeCandidate(
      join(sourceRepo, "binaries"),
      "kernel.wasm",
      kernelWasmWithExports(ABI_VERSION),
    );

    expect(resolveBinary("kernel.wasm")).toBe(targetAware);
  });
});

describe("program package source freshness boundary", () => {
  it("checks every public program-resolution boundary without duplicate nested checks", () => {
    const relPath = fixtureRelPath(".dat");
    const path = writeCandidate(
      localBinariesDir(),
      relPath,
      new TextEncoder().encode("program data"),
    );
    const calls: Array<{ sourceRepoRoot: string; registryRoots: string[] }> = [];
    setProgramIndexContextCheckerForTests((sourceRepoRoot, registryRoots) => {
      calls.push({ sourceRepoRoot, registryRoots: [...registryRoots] });
    });

    expect(programOutputClosureRelPaths(relPath)).toBeNull();
    expect(programWasmArtifactPolicy(relPath)).toBeNull();
    expect(resolveBinary(relPath)).toBe(path);
    expect(tryResolveBinary(relPath)).toBe(path);
    expect(tryResolveBinaries([relPath])).toEqual([path]);
    expect(tryResolveBinarySet([relPath])).toEqual([path]);

    expect(calls).toHaveLength(6);
    for (const call of calls) {
      expect(call.sourceRepoRoot).toBe(findRepoRoot());
      expect(call.registryRoots).toEqual([fixtureRegistryRoot]);
    }
  });

  it("reports executable Wasm policy from the selected generated projection", () => {
    const fixture = createScalarOutputFixture();

    expect(programWasmArtifactPolicy(fixture.relPath)).toEqual({
      packageName: fixture.name,
      relPath: fixture.relPath,
      sourceArtifact: fixture.sourceArtifact,
      cacheKey: fixtureCacheKey(fixture.name),
      forkInstrumentation: "auto",
    });
  });

  it("binds a direct dependency override to its projected cache generation and source artifact", () => {
    const fixture = createScalarOutputFixture("disabled");
    const envName =
      `WASM_POSIX_DEP_${fixture.name.replaceAll("-", "_").toUpperCase()}_DIR`;
    const hadPrevious = Object.prototype.hasOwnProperty.call(
      process.env,
      envName,
    );
    const previous = process.env[envName];
    const acceptedBytes = executableWasmWithAbi(ABI_VERSION);

    try {
      const arbitraryRoot = fixtureArbitraryRoot();
      writeFileSync(
        join(arbitraryRoot, basename(fixture.relPath)),
        acceptedBytes,
      );
      process.env[envName] = arbitraryRoot;
      expect(
        tryResolveVfsArtifact(fixture.relPath, fixture.name),
      ).toBe(join(arbitraryRoot, basename(fixture.relPath)));
      expect(() =>
        resolvePolicyBoundVfsWasmArtifact(
          fixture.relPath,
          fixture.name,
          "disabled",
        )
      ).toThrow(/does not name its selected immutable package generation/);

      const wrongCacheRoot = fixtureCanonicalRoot(
        fixture.name,
        "wasm32",
        "f".repeat(64),
      );
      writeCanonicalMember(
        wrongCacheRoot,
        fixture.sourceArtifact,
        acceptedBytes,
      );
      process.env[envName] = wrongCacheRoot;
      expect(() =>
        resolvePolicyBoundVfsWasmArtifact(
          fixture.relPath,
          fixture.name,
          "disabled",
        )
      ).toThrow(/does not name its selected immutable package generation/);

      const canonicalRoot = fixtureCanonicalRoot(fixture.name);
      // This is the same basename the former fast path accepted, but it is
      // not the source-artifact path declared by the package projection.
      writeFileSync(
        join(canonicalRoot, basename(fixture.relPath)),
        acceptedBytes,
      );
      process.env[envName] = canonicalRoot;
      expect(() =>
        resolvePolicyBoundVfsWasmArtifact(
          fixture.relPath,
          fixture.name,
          "disabled",
        )
      ).toThrow(/member .* is invalid/);

      const expected = writeCanonicalMember(
        canonicalRoot,
        fixture.sourceArtifact,
        acceptedBytes,
      );
      expect(
        resolvePolicyBoundVfsWasmArtifact(
          fixture.relPath,
          fixture.name,
          "disabled",
        ),
      ).toBe(realpathSync(expected));
    } finally {
      if (hadPrevious) {
        process.env[envName] = previous ?? "";
      } else {
        delete process.env[envName];
      }
    }
  });

  it.each(["source-only-v1", "default"])("resolves a direct original under %s without needing an aggregate", (policy) => {
    const fixture = createScalarOutputFixture("disabled");
    const originalArtifact = "originals/nested/input.wasm";
    const manifestPath = join(fixturePackageDirectory(fixture.name), "package.toml");
    writeFileSync(manifestPath, `${readFileSync(manifestPath, "utf8")}\noriginal_wasm = "${originalArtifact}"\n`);
    writeFixturePackageProjection(fixture.name, [{ kind: "output", sourceArtifact: fixture.sourceArtifact,
      mirrorPath: basename(fixture.relPath), outputName: basename(fixture.relPath, ".wasm"), forkInstrumentation: "disabled", originalWasm: originalArtifact }]);
    const root = fixtureCanonicalRoot(fixture.name);
    const executable = writeCanonicalMember(root, fixture.sourceArtifact, executableWasmWithAbi(ABI_VERSION));
    const originalBytes = Buffer.from("\0asm\x01\0\0\0");
    const original = writeCanonicalMember(root, originalArtifact, originalBytes);
    chmodSync(original, 0o444);
    process.env.WASM_POSIX_RESOLUTION_POLICY = policy;
    delete process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT;
    const result = resolveProgramOriginalWasmArtifact(fixture.relPath, fixture.name, executable, root)!;
    expect(result.path).toBe(realpathSync(original));
    expect(result.size).toBe(originalBytes.length);
    expect(result.sha256).toBe(createHash("sha256").update(originalBytes).digest("hex"));
    expect(result.relPath).toBe(`programs/wasm32/.originals/${fixture.name}/${fixtureCacheKey(fixture.name)}/${originalArtifact}`);
    expect(result.mode).toBe(0o444);
    if (policy === "default") {
      const mirror = join(binariesDir(), fixture.relPath);
      mkdirSync(dirname(mirror), { recursive: true });
      symlinkSync(executable, mirror);
      expect(resolveProgramOriginalWasmArtifact(fixture.relPath, fixture.name, executable)).toEqual(result);
      expect(programOutputClosureRelPaths(fixture.relPath)).toEqual([fixture.relPath, result.relPath]);
      expect(resolveBinary(result.relPath)).toBe(realpathSync(original));
      expect(resolveLazyAssetPath(`kandelo-lazy:${result.relPath}`)).toBe(realpathSync(original));
      expect(tryResolveBinaries([fixture.relPath, result.relPath])).toEqual([realpathSync(executable), realpathSync(original)]);
      expect(tryResolveBinarySet([fixture.relPath, result.relPath])).toEqual([realpathSync(executable), realpathSync(original)]);
      expect(programOutputClosureRelPaths(result.relPath)).toEqual([fixture.relPath, result.relPath]);
      expect(() => programWasmArtifactPolicy(result.relPath)).toThrow(/not a declared executable/);
      expect(() => resolveBinary(result.relPath.replace(fixtureCacheKey(fixture.name), "b".repeat(64)))).toThrow(/selected package generation/);
      const independent = resolveIndependentBinaries([
        result.relPath.replace(fixtureCacheKey(fixture.name), "b".repeat(64)),
        "../invalid",
        fixture.relPath,
        result.relPath,
      ]);
      expect(independent[0]).toBeInstanceOf(Error);
      expect((independent[0] as Error).message).toMatch(/selected package generation/);
      expect(independent[1]).toBeInstanceOf(Error);
      expect((independent[1] as Error).message).toMatch(/normalized portable relative path/);
      expect(independent.slice(2)).toEqual([realpathSync(executable), realpathSync(original)]);
      expect(() => resolveBinary(`${result.relPath}/extra`)).toThrow(/selected package generation/);
      expect(() => resolveBinary(result.relPath.replace("/nested/", "/../"))).toThrow(/normalized portable relative path/);
      rmSync(mirror);
      const literal = writeCandidate(binariesDir(), result.relPath, originalBytes);
      chmodSync(literal, 0o444);
      cleanupDirs.add(join(binariesDir(), "programs/wasm32/.originals", fixture.name));
      const url = `binaries/${result.relPath}`;
      expect(() => resolveLazyAssetPath(url)).toThrow(/failed to resolve/);
      expect(resolveLazyAssetPaths([url]).get(url)).toHaveProperty("error");
    }
    const unrelated = writeCanonicalMember(root, "unrelated.wasm", executableWasmWithAbi(ABI_VERSION));
    expect(() => resolveProgramOriginalWasmArtifact(fixture.relPath, fixture.name, unrelated, root)).toThrow(/does not match/);
    const wrongRoot = fixtureCanonicalRoot(fixture.name, "wasm32", "f".repeat(64));
    writeCanonicalMember(wrongRoot, fixture.sourceArtifact, executableWasmWithAbi(ABI_VERSION));
    expect(() => resolveProgramOriginalWasmArtifact(fixture.relPath, fixture.name, executable, wrongRoot)).toThrow(/selected immutable package generation/);
    chmodSync(original, 0o644);
    expect(() => resolveProgramOriginalWasmArtifact(fixture.relPath, fixture.name, executable, root)).toThrow(/read-only/);
  });

  it("resolves an original through the generation that supplied the executable", () => {
    const repo = makeTempRepo();
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    const fixture = createScalarOutputFixture("disabled");
    const originalWasm = "originals/input.wasm";
    const manifestPath = join(fixturePackageDirectory(fixture.name), "package.toml");
    writeFileSync(manifestPath, `${readFileSync(manifestPath, "utf8")}\noriginal_wasm = "${originalWasm}"\n`);
    const members: FixtureProjectionMember[] = [{
      kind: "output",
      sourceArtifact: fixture.sourceArtifact,
      mirrorPath: basename(fixture.relPath),
      outputName: basename(fixture.relPath, ".wasm"),
      forkInstrumentation: "disabled",
      originalWasm,
    }];
    writeFixturePackageProjection(fixture.name, members);

    const root = writeSourceOnlyProjectionWithKernel(join(repo, "local-binaries/source-only-v1"));
    const cacheKey = "6".repeat(64);
    const originalRelPath = `programs/wasm32/.originals/${fixture.name}/${cacheKey}/${originalWasm}`;
    const legacyRelPath = originalRelPath.replace(cacheKey, fixtureCacheKey(fixture.name));
    const projected = fixtureRegistryPackages[fixture.name] as { manifestSha256: string };
    const manifestSha256 = projected.manifestSha256;
    const authorityPath = join(root, ".kandelo/source-only-program-projection-v1.json");
    const authority = JSON.parse(readFileSync(authorityPath, "utf8"));
    authority.projection.identities[fixture.name] = { manifestSha256,
      cacheKeys: { wasm32: cacheKey, wasm64: "7".repeat(64) } };
    authority.projection.packages[fixture.name] = { ...projected, cacheKeys: { wasm32: cacheKey } };

    const artifacts = [
      [originalRelPath, originalWasm, Buffer.from("\0asm\x01\0\0\0")],
      [fixture.relPath, fixture.sourceArtifact, executableWasmWithAbi(ABI_VERSION)],
    ] as const;
    const materialized = artifacts.map(([mirrorPath, sourceArtifact, bytes]) => {
      const path = writeCandidate(root, mirrorPath, bytes);
      chmodSync(path, 0o444);
      return { mirrorPath, sourceArtifact, mode: 0o444, size: bytes.length,
        sha256: createHash("sha256").update(bytes).digest("hex") };
    });
    authority.nodes.push({
      node: { kind: "package", name: fixture.name, targetArch: "wasm32" },
      manifestSha256, cacheKeySha256: cacheKey, cacheReceiptSha256: "8".repeat(64),
      members: materialized,
    });
    authority.nodes.sort((left: { node: { name: string } }, right: { node: { name: string } }) =>
      left.node.name < right.node.name ? -1 : 1
    );
    writeFileSync(authorityPath, JSON.stringify(authority));

    const paths = [fixture.relPath, originalRelPath];
    expect(programOutputClosureRelPaths(fixture.relPath)).toEqual(paths);
    expect(tryResolveBinaries(paths)).toEqual(paths.map(path => join(root, path)));
    expect(tryResolveBinarySet(paths)).toEqual(paths.map(path => join(root, path)));
    expect(resolveLazyAssetPath(`kandelo-lazy:${originalRelPath}`)).toBe(join(root, originalRelPath));
    expect(() => resolveBinary(legacyRelPath)).toThrow(/association changed/);
  });

  // The dev server serves an image's lazy libudev.so.1 and its grouped
  // variant from the source-only projection. Each is a declared run-time
  // file, a side module rather than an executable, so the executable-program
  // policy does not judge it even though the variant's name ends in `.wasm`.
  // Slice 7 round 8: the policy refused the variant (no `_start`, memory-group
  // imports), which refused the whole package, so the browser read
  // /usr/lib/libudev.so.1 as an I/O error and SDL found no keyboard.
  // The exemption covers only members the projection marks `sideModule`
  // (a library's `[[side_modules]]`); the same bytes as an unmarked
  // run-time file (a program's `[[runtime_files]]`) are judged as an
  // executable and refused (review 9h M7).
  it.each([
    ["source-only-v1", true], ["ambient", true], ["source-only-v1", false], ["ambient", false],
  ] as const)("serves a library's side modules from the source-only projection (%s, sideModule %s)", (policy, sideModule) => {
    const repo = makeTempRepo();
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    const name = fixturePackageName();
    writeFixturePackageManifest(name, `kind = "library"
name = "${name}"
version = "1.0.0"
depends_on = []

[source]
url = "https://example.invalid/${name}.tar.gz"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

[license]
spdx = "MIT"

[outputs]
libs = ["lib/libudev.a", "lib/libudev.so"]

[[side_modules]]
artifact = "lib/libudev.so"
guest_path = "/usr/lib/libudev.so.1"
`);
    const declared = ["lib/libudev-shared.wasm", "lib/libudev.so"];
    writeFixturePackageProjection(name, declared.map((artifact) => ({
      kind: "runtime-file" as const,
      sourceArtifact: artifact,
      mirrorPath: `${name}/${artifact}`,
      guestPath: "/usr/lib/libudev.so.1",
      mode: 0o755,
      ...(sideModule ? { sideModule: true as const } : {}),
    })));
    const root = writeSourceOnlyProjectionWithKernel(join(repo, "local-binaries/source-only-v1"));
    const cacheKey = "6".repeat(64);
    const projected = fixtureRegistryPackages[name] as { manifestSha256: string };
    const authorityPath = join(root, ".kandelo/source-only-program-projection-v1.json");
    const authority = JSON.parse(readFileSync(authorityPath, "utf8"));
    authority.projection.identities[name] = { manifestSha256: projected.manifestSha256,
      cacheKeys: { wasm32: cacheKey, wasm64: "7".repeat(64) } };
    authority.projection.packages[name] = { ...projected, cacheKeys: { wasm32: cacheKey } };
    const contents = [groupedSideModuleWasm(), Buffer.from("\0asm\x01\0\0\0")];
    const materialized = declared.map((artifact, index) => {
      const mirrorPath = `programs/wasm32/${name}/${artifact}`;
      const bytes = contents[index]!;
      const path = writeCandidate(root, mirrorPath, bytes);
      chmodSync(path, 0o755);
      return { mirrorPath, sourceArtifact: artifact, mode: 0o755, size: bytes.length,
        sha256: createHash("sha256").update(bytes).digest("hex") };
    });
    authority.nodes.push({
      node: { kind: "package", name, targetArch: "wasm32" },
      manifestSha256: projected.manifestSha256, cacheKeySha256: cacheKey, cacheReceiptSha256: "8".repeat(64),
      members: materialized,
    });
    authority.nodes.sort((left: { node: { name: string } }, right: { node: { name: string } }) =>
      left.node.name < right.node.name ? -1 : 1
    );
    writeFileSync(authorityPath, JSON.stringify(authority));
    if (policy === "source-only-v1") {
      process.env.WASM_POSIX_RESOLUTION_POLICY = "source-only-v1";
      process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT = root;
    }

    const paths = materialized.map((member) => member.mirrorPath);
    if (!sideModule) {
      // The variant (no _start, memory-group imports) fails the policy.
      expect(() => tryResolveBinarySet(paths)).toThrow(/artifact policy/);
      return;
    }
    expect(tryResolveBinarySet(paths)).toEqual(paths.map((path) => join(root, path)));
    for (const path of paths) {
      expect(resolveLazyAssetPath(`kandelo-lazy:${path}`)).toBe(join(root, path));
    }
  });

  it("rejects a direct dependency whose projected package closure is incomplete", () => {
    const fixture = createMultiOutputFixture();
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    for (const member of fixture.members.slice(0, -1)) {
      writeCanonicalMember(
        canonicalRoot,
        member.sourceArtifact,
        member.relPath,
      );
    }

    expect(() =>
      resolveDirectProgramPackageArtifact(
        fixture.members[0]!.relPath,
        fixture.name,
        canonicalRoot,
      )
    ).toThrow(
      new RegExp(
        `member "${fixture.members.at(-1)!.relPath}" is invalid`,
      ),
    );
  });

  it("rejects a direct dependency member that escapes through a symlinked parent", () => {
    const fixture = createMultiOutputFixture();
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    for (const member of fixture.members.slice(0, -1)) {
      writeCanonicalMember(
        canonicalRoot,
        member.sourceArtifact,
        member.relPath,
      );
    }
    const escapedMember = fixture.members.at(-1)!;
    const escapedParent = fixtureArbitraryRoot();
    writeFileSync(
      join(escapedParent, basename(escapedMember.sourceArtifact)),
      escapedMember.relPath,
    );
    symlinkSync(
      escapedParent,
      join(canonicalRoot, dirname(escapedMember.sourceArtifact)),
    );

    expect(() =>
      resolveDirectProgramPackageArtifact(
        fixture.members[0]!.relPath,
        fixture.name,
        canonicalRoot,
      )
    ).toThrow(
      new RegExp(
        `member "${escapedMember.relPath}" is invalid: ` +
          "member does not occupy declared source artifact",
      ),
    );
  });

  it("checks one projection once for a batch of independent optional artifacts", () => {
    const [presentRelPath, absentRelPath] = fixtureClosureRelPaths([
      "present.dat",
      "absent.dat",
    ]);
    const presentPath = writeCandidate(
      localBinariesDir(),
      presentRelPath!,
      new TextEncoder().encode("program data"),
    );
    const calls: string[][] = [];
    setProgramIndexContextCheckerForTests((_sourceRepoRoot, registryRoots) => {
      calls.push([...registryRoots]);
    });

    expect(tryResolveBinaries([presentRelPath!, absentRelPath!])).toEqual([
      presentPath,
      null,
    ]);
    expect(calls).toEqual([[fixtureRegistryRoot]]);
  });

  it("passes the exact configured registry order to the Rust checker", () => {
    const upperRoot = mkdtempSync(
      join(tmpdir(), "kandelo-resolver-upper-registry-"),
    );
    cleanupDirs.add(upperRoot);
    writeFileSync(
      join(upperRoot, "program-packages.json"),
      '{"format":"kandelo-program-packages-v2","identities":{},"packages":{}}\n',
    );
    process.env.WASM_POSIX_DEPS_REGISTRY =
      `${upperRoot}:${fixtureRegistryRoot}`;
    const calls: string[][] = [];
    setProgramIndexContextCheckerForTests((_sourceRepoRoot, registryRoots) => {
      calls.push([...registryRoots]);
    });

    expect(
      programOutputClosureRelPaths(
        "programs/wasm32/not-selected/not-selected.wasm",
      ),
    ).toBeNull();

    expect(calls).toEqual([[upperRoot, fixtureRegistryRoot]]);
  });

  it("does not consume source projection policy after the exact checker fails", () => {
    setProgramIndexContextCheckerForTests(() => {
      throw new Error("injected stale program projection");
    });

    expect(() =>
      programOutputClosureRelPaths(
        "programs/wasm32/stale-package/stale.wasm",
      )
    ).toThrow("injected stale program projection");
  });

  it("uses one prepared checker across every public resolver boundary without host tools", () => {
    const relPath = fixtureRelPath(".dat");
    const path = writeCandidate(
      localBinariesDir(),
      relPath,
      new TextEncoder().encode("program data"),
    );
    const checkerRoot = mkdtempSync(
      join(tmpdir(), "kandelo-resolver-prepared-checker-"),
    );
    cleanupDirs.add(checkerRoot);
    const checkerPath = join(checkerRoot, "xtask");
    const checkerLog = join(checkerRoot, "calls");
    writeFileSync(
      checkerPath,
      `#!/bin/sh
[ "$#" = 4 ]
[ "$1" = build-deps ]
[ "$2" = program-index-context-ensure ]
[ "$3" = --source-repo-root ]
[ "$4" = "${realpathSync(findRepoRoot())}" ]
[ "$WASM_POSIX_DEPS_REGISTRY" = "${fixtureRegistryRoot}" ]
printf 'checked\\n' >>"${checkerLog}"
`,
    );
    chmodSync(checkerPath, 0o755);
    const savedXtask = process.env.WASM_POSIX_XTASK_BIN;
    const hadSavedXtask = Object.prototype.hasOwnProperty.call(
      process.env,
      "WASM_POSIX_XTASK_BIN",
    );
    const savedPath = process.env.PATH;
    const hadSavedPath = Object.prototype.hasOwnProperty.call(
      process.env,
      "PATH",
    );
    process.env.WASM_POSIX_XTASK_BIN = checkerPath;
    // WHY: an empty PATH makes this the same least-authority environment as
    // Formula tests: the explicit checker must work without finding Bash,
    // Cargo, rustc, Nix, or scripts/dev-shell.sh.
    process.env.PATH = "";
    setProgramIndexContextCheckerForTests(null);
    try {
      expect(programOutputClosureRelPaths(relPath)).toBeNull();
      expect(resolveBinary(relPath)).toBe(path);
      expect(tryResolveBinary(relPath)).toBe(path);
      expect(tryResolveBinaries([relPath])).toEqual([path]);
      expect(tryResolveBinarySet([relPath])).toEqual([path]);
      expect(readFileSync(checkerLog, "utf8").trim().split("\n")).toEqual([
        "checked",
        "checked",
        "checked",
        "checked",
        "checked",
      ]);
    } finally {
      if (hadSavedXtask) {
        process.env.WASM_POSIX_XTASK_BIN = savedXtask ?? "";
      } else {
        delete process.env.WASM_POSIX_XTASK_BIN;
      }
      if (hadSavedPath) {
        process.env.PATH = savedPath ?? "";
      } else {
        delete process.env.PATH;
      }
      setProgramIndexContextCheckerForTests(() => {});
    }
  });

  it("executes the production checker command and fails closed on its error", () => {
    const checkerRoot = mkdtempSync(
      join(tmpdir(), "kandelo-resolver-checker-command-"),
    );
    cleanupDirs.add(checkerRoot);
    const checkerPath = join(checkerRoot, "xtask");
    writeFileSync(
      checkerPath,
      `#!/bin/sh
printf 'checker args: %s\\n' "$*" >&2
printf 'registry: %s\\n' "$WASM_POSIX_DEPS_REGISTRY" >&2
exit 23
`,
    );
    chmodSync(checkerPath, 0o755);
    const savedXtask = process.env.WASM_POSIX_XTASK_BIN;
    const hadSavedXtask = Object.prototype.hasOwnProperty.call(
      process.env,
      "WASM_POSIX_XTASK_BIN",
    );
    process.env.WASM_POSIX_XTASK_BIN = checkerPath;
    setProgramIndexContextCheckerForTests(null);
    try {
      const sourceRepoRootPattern = realpathSync(findRepoRoot()).replace(
        /[.*+?^${}()|[\]\\]/g,
        "\\$&",
      );
      expect(() =>
        programOutputClosureRelPaths(
          "programs/wasm32/production-check/production-check.wasm",
        )
      ).toThrow(
        new RegExp(
          "program-index-context-ensure --source-repo-root "
            + `${sourceRepoRootPattern} failed with status 23[\\s\\S]*`
            + "checker args: build-deps program-index-context-ensure "
            + `--source-repo-root ${sourceRepoRootPattern}`,
        ),
      );
    } finally {
      if (hadSavedXtask) {
        process.env.WASM_POSIX_XTASK_BIN = savedXtask ?? "";
      } else {
        delete process.env.WASM_POSIX_XTASK_BIN;
      }
      setProgramIndexContextCheckerForTests(() => {});
    }
  });
});

interface StandaloneRegistryEntry {
  manifest: string;
  cacheKeys: Record<"wasm32" | "wasm64", string>;
  projection?: {
    arches: Array<"wasm32" | "wasm64">;
    dependencyClosures: Record<string, FixtureDependencyIdentity[]>;
    members: FixtureProjectionMember[];
  };
}

function writeStandaloneRegistry(
  root: string,
  entries: Record<string, StandaloneRegistryEntry>,
  contextualEntries: Record<string, StandaloneRegistryEntry> = {},
): void {
  const identities: Record<string, unknown> = {};
  const packages: Record<string, unknown> = {};
  const addProjection = (
    packageName: string,
    entry: StandaloneRegistryEntry,
  ) => {
    const manifestSha256 = createHash("sha256")
      .update(entry.manifest)
      .digest("hex");
    identities[packageName] = {
      manifestSha256,
      cacheKeys: entry.cacheKeys,
    };
    if (entry.projection) {
      packages[packageName] = {
        manifestSha256,
        arches: entry.projection.arches,
        cacheKeys: Object.fromEntries(
          entry.projection.arches.map(
            (arch) => [arch, entry.cacheKeys[arch]],
          ),
        ),
        dependencyClosures: entry.projection.dependencyClosures,
        members: entry.projection.members,
      };
    }
  };
  for (const [packageName, entry] of Object.entries(contextualEntries)) {
    addProjection(packageName, entry);
  }
  for (const [packageName, entry] of Object.entries(entries)) {
    const packageRoot = join(root, packageName);
    mkdirSync(packageRoot, { recursive: true });
    writeFileSync(join(packageRoot, "package.toml"), entry.manifest);
    addProjection(packageName, entry);
  }
  writeFileSync(
    join(root, "program-packages.json"),
    `${JSON.stringify({
      format: "kandelo-program-packages-v2",
      identities,
      packages,
    }, null, 2)}\n`,
  );
}

function standaloneDependencyIdentity(
  packageName: string,
  manifest: string,
  cacheKey: string,
): FixtureDependencyIdentity {
  return {
    packageName,
    manifestSha256: createHash("sha256").update(manifest).digest("hex"),
    cacheKey,
  };
}

function createMultiOutputFixture(): MultiOutputFixture {
  const name = fixturePackageName();
  writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
version = "1.0.0"
kernel_abi = ${ABI_VERSION}
depends_on = []

[source]
url = "https://example.invalid/source.tar.gz"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

[license]
spdx = "MIT"

[[outputs]]
name = "image"
wasm = "artifacts/image.zip"

[[outputs]]
name = "bootstrap"
wasm = "support/bootstrap.zip"

[[runtime_files]]
artifact = "share/runtime.dat"
guest_path = "/usr/share/runtime.dat"
`);
  const members = [
    {
      relPath: `programs/wasm32/${name}/image.zip`,
      sourceArtifact: "artifacts/image.zip",
    },
    {
      relPath: `programs/wasm32/${name}/bootstrap.zip`,
      sourceArtifact: "support/bootstrap.zip",
    },
    {
      relPath: `programs/wasm32/${name}/share/runtime.dat`,
      sourceArtifact: "share/runtime.dat",
    },
  ];
  writeFixturePackageProjection(name, [
    {
      kind: "output",
      sourceArtifact: "artifacts/image.zip",
      mirrorPath: `${name}/image.zip`,
      outputName: "image",
      forkInstrumentation: "auto",
    },
    {
      kind: "output",
      sourceArtifact: "support/bootstrap.zip",
      mirrorPath: `${name}/bootstrap.zip`,
      outputName: "bootstrap",
      forkInstrumentation: "auto",
    },
    {
      kind: "runtime-file",
      sourceArtifact: "share/runtime.dat",
      mirrorPath: `${name}/share/runtime.dat`,
      guestPath: "/usr/share/runtime.dat",
      mode: 0o644,
    },
  ]);
  for (const root of [
    localBinariesDir(),
    binariesDir(),
    join(findRepoRoot(), "host", "wasm"),
  ]) {
    cleanupDirs.add(join(root, "programs", "wasm32", name));
  }
  return { name, members };
}

function createScalarOutputFixture(
  forkInstrumentation: "auto" | "disabled" = "auto",
): {
  name: string;
  relPath: string;
  sourceArtifact: string;
} {
  const name = fixturePackageName();
  const outputName = `command-${randomUUID()}`;
  const sourceArtifact = `bin/${outputName}.wasm`;
  const relPath = `programs/wasm32/${outputName}.wasm`;
  writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
version = "1.0.0"
kernel_abi = ${ABI_VERSION}
depends_on = []

[source]
url = "https://example.invalid/${name}.tar.gz"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

[license]
spdx = "MIT"

[[outputs]]
name = "${outputName}"
wasm = "${sourceArtifact}"
${forkInstrumentation === "disabled" ? 'fork_instrumentation = "disabled"' : ""}
`);
  writeFixturePackageProjection(name, [{
    kind: "output",
    sourceArtifact,
    mirrorPath: `${outputName}.wasm`,
    outputName,
    forkInstrumentation,
  }]);
  for (const root of [localBinariesDir(), binariesDir()]) {
    cleanupDirs.add(join(root, relPath));
  }
  return { name, relPath, sourceArtifact };
}

function fixtureCanonicalRoot(
  packageName: string,
  arch = "wasm32",
  cacheKey = fixtureCacheKey(packageName, arch),
): string {
  const root = join(
    binaryProgramCacheRoot(),
    `${packageName}-1.0.0-rev1-${arch}-abi1-${cacheKey}`,
  );
  mkdirSync(root, { recursive: true });
  cleanupDirs.add(root);
  return root;
}

function fixtureLocalCanonicalRoot(
  packageName: string,
  arch = "wasm32",
  cacheKey = fixtureCacheKey(packageName, arch),
): string {
  const packageGenerations = join(
    localBinariesDir(),
    ".kandelo-local-generations",
    arch,
    packageName,
    cacheKey,
  );
  const root = join(packageGenerations, randomUUID());
  mkdirSync(root, { recursive: true });
  cleanupDirs.add(packageGenerations);
  cleanupEmptyDirs.add(dirname(packageGenerations));
  cleanupEmptyDirs.add(dirname(dirname(packageGenerations)));
  cleanupEmptyDirs.add(dirname(dirname(dirname(packageGenerations))));
  return root;
}

function fixtureArbitraryRoot(): string {
  const root = mkdtempSync(join(tmpdir(), "kandelo-binary-resolver-arbitrary-"));
  cleanupDirs.add(root);
  return root;
}

function writeCanonicalMember(
  canonicalRoot: string,
  sourceArtifact: string,
  contents: string | Uint8Array,
): string {
  const target = join(canonicalRoot, ...sourceArtifact.split("/"));
  mkdirSync(dirname(target), { recursive: true });
  writeFileSync(target, contents);
  return target;
}

function linkClosureMember(
  mirrorRoot: string,
  member: MultiOutputFixture["members"][number],
  canonicalRoot: string,
  contents: string | Uint8Array = member.relPath,
): string {
  const target = writeCanonicalMember(
    canonicalRoot,
    member.sourceArtifact,
    contents,
  );
  const mirror = join(mirrorRoot, member.relPath);
  mkdirSync(dirname(mirror), { recursive: true });
  symlinkSync(target, mirror);
  return mirror;
}

/**
 * A standalone source checkout root for resolver-policy tests that need to
 * control `binaryCandidateTiers()`'s repo discovery directly, independent of
 * the shared `fixtureRegistryRoot`. Mirrors the `Cargo.toml`/`package.json`
 * markers `isRepoRoot` requires. Realpath'd up front so a later
 * `local-binaries/source-only-v1` root under it satisfies the source-only
 * policy's canonical-path check (macOS `tmpdir()` sits behind a `/var` ->
 * `/private/var` symlink).
 */
function makeTempRepo(): string {
  const repo = realpathSync(
    mkdtempSync(join(tmpdir(), "kandelo-resolver-tier-repo-")),
  );
  cleanupDirs.add(repo);
  writeFileSync(join(repo, "Cargo.toml"), "[workspace]\n");
  writeFileSync(
    join(repo, "package.json"),
    JSON.stringify({ name: "kandelo" }),
  );
  return repo;
}

/** Write a plain, ABI-current kernel artifact directly into `dir`. */
function writeKernelArtifact(dir: string): string {
  return writeCandidate(
    dir,
    "kernel.wasm",
    kernelWasmWithExports(ABI_VERSION),
  );
}

/**
 * Build a minimal valid source-only-v1 projection authority (per
 * `readSourceOnlyProjection` in `binary-resolver.ts`) that materializes one
 * root-mirror `kernel` node, mirroring `writeSourceOnlyProjection` in
 * `scripts/build-local-vfs-asset-group.test.ts`. `packages`/`identities` stay
 * empty because a root-mirror node (package name `kernel`, one slash-free
 * member) is not itself a projected program package.
 */
function writeSourceOnlyProjectionWithKernel(root: string): string {
  mkdirSync(root, { recursive: true });
  const kernelBytes = kernelWasmWithExports(ABI_VERSION);
  const kernelPath = join(root, "kernel.wasm");
  writeFileSync(kernelPath, kernelBytes, { mode: 0o644 });
  chmodSync(kernelPath, 0o644);
  const metadataDir = join(root, ".kandelo");
  mkdirSync(metadataDir, { recursive: true, mode: 0o755 });
  const authorityPath = join(
    metadataDir,
    "source-only-program-projection-v1.json",
  );
  writeFileSync(
    authorityPath,
    `${JSON.stringify({
      format: "kandelo-source-only-program-projection-v1",
      graphAuthoritySha256: "e".repeat(64),
      nodes: [
        {
          node: { kind: "package", name: "kernel", targetArch: "wasm32" },
          manifestSha256: "a".repeat(64),
          cacheKeySha256: "b".repeat(64),
          cacheReceiptSha256: "c".repeat(64),
          members: [
            {
              sourceArtifact: "kernel.wasm",
              mirrorPath: "kernel.wasm",
              mode: 0o644,
              size: kernelBytes.byteLength,
              sha256: createHash("sha256").update(kernelBytes).digest("hex"),
            },
          ],
        },
      ],
      projection: {
        format: "kandelo-program-packages-v2",
        identities: {},
        packages: {},
      },
    }, null, 2)}\n`,
    { mode: 0o644 },
  );
  chmodSync(authorityPath, 0o644);
  return root;
}

describe("binary resolver policy selection (characterization)", () => {
  // The policy-selection surface (`sourceOnlyPolicyEnabled`,
  // `sourceOnlyBinaryRoot`, and the `if (sourceOnlyPolicyEnabled())`
  // branches throughout binary-resolver.ts) had zero host tests before this
  // describe. These characterize CURRENT behavior against the unchanged
  // resolver so the Stage 2 tier collapse cannot silently alter it.

  it("uses the source-only root when WASM_POSIX_RESOLUTION_POLICY=source-only-v1", () => {
    const repo = makeTempRepo();
    const root = join(repo, "local-binaries/source-only-v1");
    writeSourceOnlyProjectionWithKernel(root);
    process.env.WASM_POSIX_RESOLUTION_POLICY = "source-only-v1";
    process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT = root;
    expect(resolveBinary("kernel.wasm")).toContain("source-only-v1");
  });

  it("keeps SourceOnly lazy reads independent of the mutable registry freshness checker", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-source-only-lazy-"));
    cleanupDirs.add(root);
    writeSourceOnlyProjectionWithKernel(root);
    process.env.WASM_POSIX_RESOLUTION_POLICY = "source-only-v1";
    process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT = root;
    setProgramIndexContextCheckerForTests(() => {
      throw new Error("SourceOnly must not regenerate the default registry");
    });
    // This archive is absent from the verified generation. That must stay a
    // per-asset resolution failure, without invoking another policy's checker.
    const result = resolveLazyAssetPaths(["kandelo-lazy:programs/wasm32/composer.zip"]);
    expect(result.get("kandelo-lazy:programs/wasm32/composer.zip")).toHaveProperty("error");
  });

  it("isolates SourceOnly owner failures while retaining healthy and unowned outcomes", () => {
    const root = writeSourceOnlyProjectionWithKernel(join(makeTempRepo(), "local-binaries/source-only-v1"));
    const authorityPath = join(root, ".kandelo/source-only-program-projection-v1.json");
    const authority = JSON.parse(readFileSync(authorityPath, "utf8")) as {
      nodes: { node: { targetArch: string }; members: { sourceArtifact: string; mirrorPath: string }[] }[];
    };
    const healthy = structuredClone(authority.nodes[0]!);
    healthy.node.targetArch = "wasm64";
    healthy.members[0]!.sourceArtifact = "kernel-copy.bin";
    healthy.members[0]!.mirrorPath = "kernel-copy.bin";
    authority.nodes.push(healthy);
    copyFileSync(join(root, "kernel.wasm"), join(root, "kernel-copy.bin"));
    chmodSync(join(root, "kernel-copy.bin"), 0o644);
    writeFileSync(authorityPath, JSON.stringify(authority));
    const damaged = readFileSync(join(root, "kernel.wasm"));
    damaged[0] = damaged[0]! ^ 1;
    writeFileSync(join(root, "kernel.wasm"), damaged);
    process.env.WASM_POSIX_RESOLUTION_POLICY = "source-only-v1";
    process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT = root;
    setProgramIndexContextCheckerForTests(() => { throw new Error("unexpected mutable-index freshness check"); });
    const results = resolveIndependentBinaries([
      "kernel.wasm", "kernel-copy.bin", "kernel.wasm", "programs/wasm32/unowned.zip", "../invalid",
    ]);
    expect(results[0]).toBeInstanceOf(Error);
    expect((results[0] as Error).message).toMatch(/member sha256/);
    expect(results[1]).toBe(join(root, "kernel-copy.bin"));
    expect(results[2]).toBe(results[0]);
    expect(results[3]).toBeNull();
    expect(results[4]).toBeInstanceOf(Error);
  });

  it("throws when source-only policy is on but WASM_POSIX_SOURCE_ONLY_BINARY_ROOT is unset", () => {
    process.env.WASM_POSIX_RESOLUTION_POLICY = "source-only-v1";
    delete process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT;
    expect(() => sourceOnlyBinaryRoot()).toThrow(
      /requires WASM_POSIX_SOURCE_ONLY_BINARY_ROOT/,
    );
  });

  it("rejects a non-absolute source-only root", () => {
    process.env.WASM_POSIX_RESOLUTION_POLICY = "source-only-v1";
    process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT = "relative/path";
    expect(() => sourceOnlyBinaryRoot()).toThrow();
  });

  it("default policy (no env) reads local-binaries then binaries, not source-only", () => {
    delete process.env.WASM_POSIX_RESOLUTION_POLICY;
    const repo = makeTempRepo();
    writeKernelArtifact(join(repo, "local-binaries"));
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(resolveBinary("kernel.wasm")).toContain("local-binaries");
  });
});

describe("binary resolver unified tier", () => {
  it("resolves a kernel present only in the source-only tier under the default policy", () => {
    delete process.env.WASM_POSIX_RESOLUTION_POLICY; // default policy
    const repo = makeTempRepo();
    writeKernelArtifact(join(repo, "local-binaries/source-only-v1")); // abi-current
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(resolveBinary("kernel.wasm")).toContain(
      "local-binaries/source-only-v1",
    );
  });
});

describe("image-relative lazy asset paths", () => {
  it("resolves shell placeholders and package archives through the shared image grammar", () => {
    const repo = makeTempRepo();
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    for (const [url, artifact] of [
      ["kandelo-lazy:programs/php/php.dat", "programs/wasm32/php/php.dat"],
      ["kandelo-lazy:programs/wasm32/composer.zip", "programs/wasm32/composer.zip"],
      ["kandelo-lazy:programs/love/share/love-examples.zip", "programs/wasm32/love/share/love-examples.zip"],
      ["binaries/programs/wasm32/qux.zip", "programs/wasm32/qux.zip"],
    ]) {
      const local = writeCandidate(join(repo, "local-binaries"), artifact!, new Uint8Array([1, 2, 3]));
      expect(resolveLazyAssetPath(url!)).toBe(local);
    }
  });

  it("serves a binaries/ lazy URL from the resolver tiers, not only the literal tree", () => {
    const repo = makeTempRepo();
    const local = writeCandidate(
      join(repo, "local-binaries"),
      "programs/wasm32/qux.dat",
      new TextEncoder().encode("qux"),
    );
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(resolveLazyAssetPath("binaries/programs/wasm32/qux.dat")).toBe(
      local,
    );
  });

  it("keeps the literal repo path for a binaries/ URL the resolver does not carry", () => {
    const repo = makeTempRepo();
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(resolveLazyAssetPath("binaries/programs/wasm32/waldo.dat")).toBe(
      join(repo, "binaries/programs/wasm32/waldo.dat"),
    );
  });

  it("keeps the literal repo path for a relative URL outside binaries/", () => {
    const repo = makeTempRepo();
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(resolveLazyAssetPath("assets/garply.dat")).toBe(
      join(repo, "assets/garply.dat"),
    );
  });

  it("strips leading slashes before the prefix check and the literal join", () => {
    const repo = makeTempRepo();
    const local = writeCandidate(
      join(repo, "local-binaries"),
      "programs/wasm32/qux.dat",
      new TextEncoder().encode("qux"),
    );
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(resolveLazyAssetPath("/binaries/programs/wasm32/qux.dat")).toBe(
      local,
    );
    expect(resolveLazyAssetPath("//assets/garply.dat")).toBe(
      join(repo, "assets/garply.dat"),
    );
  });

  it("decodes the percent-encoded segments the image builder produces", () => {
    const repo = makeTempRepo();
    const local = writeCandidate(
      join(repo, "local-binaries"),
      "programs/wasm32/qux+qux.dat",
      new TextEncoder().encode("qux"),
    );
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(resolveLazyAssetPath("binaries/programs/wasm32/qux%2Bqux.dat")).toBe(
      local,
    );
  });

  it("keeps the literal repo path for malformed percent-encoding", () => {
    const repo = makeTempRepo();
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(resolveLazyAssetPath("binaries/programs/wasm32/%zz.dat")).toBe(
      join(repo, "binaries/programs/wasm32/%zz.dat"),
    );
  });

  it("rejects a lazy URL that escapes the repository root", () => {
    const repo = makeTempRepo();
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(() => resolveLazyAssetPath("binaries/../secrets.dat")).toThrow(
      /inside the repository root/,
    );
    expect(() => resolveLazyAssetPath("assets/../../garply.dat")).toThrow(
      /inside the repository root/,
    );
    expect(() => resolveLazyAssetPath("assets/gar\0ply.dat")).toThrow(
      /inside the repository root/,
    );
  });

  it("surfaces a resolver rejection instead of serving the literal bytes", () => {
    const repo = makeTempRepo();
    writeCandidate(
      join(repo, "local-binaries"),
      "programs/wasm32/corge.wasm",
      new TextEncoder().encode("not a Wasm module"),
    );
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    expect(() =>
      resolveLazyAssetPath("binaries/programs/wasm32/corge.wasm")
    ).toThrow(/failed to resolve.*rejected by artifact policy/s);
  });

  it("resolves a URL batch with per-URL outcomes instead of one thrown failure", () => {
    const repo = makeTempRepo();
    const local = writeCandidate(
      join(repo, "local-binaries"),
      "programs/wasm32/qux.dat",
      new TextEncoder().encode("qux"),
    );
    writeCandidate(
      join(repo, "local-binaries"),
      "programs/wasm32/corge.wasm",
      new TextEncoder().encode("not a Wasm module"),
    );
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = repo;
    const resolutions = resolveLazyAssetPaths([
      "binaries/programs/wasm32/qux.dat",
      "binaries/programs/wasm32/corge.wasm",
      "assets/garply.dat",
    ]);
    expect(resolutions.get("binaries/programs/wasm32/qux.dat")).toEqual({
      path: local,
    });
    const rejected = resolutions.get("binaries/programs/wasm32/corge.wasm");
    expect(rejected && "error" in rejected ? rejected.error.message : "").toMatch(
      /rejected by artifact policy/,
    );
    expect(resolutions.get("assets/garply.dat")).toEqual({
      path: join(repo, "assets/garply.dat"),
    });
  });

  it("matches the image builder's lazy_url_prefix", () => {
    const manifest = readFileSync(
      new URL("../../images/rootfs/packages.kandelo-manifest", import.meta.url), "utf8",
    );
    const lazy = parseManifest(manifest).flatMap(entry =>
      entry.kind === "node" && entry.lazyUrl ? [entry.lazyUrl] : []);
    expect(lazy.length).toBeGreaterThan(0);
    expect(lazy.every(url => url.startsWith(LAZY_BINARIES_URL_PREFIX))).toBe(true);
  });
});

describe("binary resolver artifact policy", () => {
  it("does not mistake an installed package consumer workspace for Kandelo", () => {
    const consumer = mkdtempSync(join(tmpdir(), "kandelo-consumer-root-"));
    cleanupDirs.add(consumer);
    const installedModule = join(
      consumer,
      "node_modules",
      "@automattic",
      "wasm-posix-host",
      "dist",
    );
    mkdirSync(installedModule, { recursive: true });
    writeFileSync(join(consumer, "Cargo.toml"), "[workspace]\nmembers = []\n");
    writeFileSync(
      join(consumer, "package.json"),
      '{"name":"unrelated-consumer","private":true}\n',
    );

    expect(() => findRepoRoot(installedModule)).toThrow(
      /Could not find repo root/,
    );
    writeFileSync(
      join(consumer, "package.json"),
      '{"name":"kandelo","private":true}\n',
    );
    expect(findRepoRoot(installedModule)).toBe(consumer);
  });

  // No `.vfs`/`.kandelo-disk` tier-choice cases: the resolver no longer reads an
  // image's declared kernel ABI. The kernel refuses an image built for another
  // ABI when it loads it (`image_policy::check_declared_abi`, reached from
  // `rootfs::load_image`), which is the layer that owns that contract. Wasm
  // artifact policy is still the resolver's, so the `.wasm` cases stay.

  it("keeps skipping a stale local .wasm when a fetched ABI-matching candidate exists", () => {
    const relPath = fixtureRelPath(".wasm");
    const staleLocal = executableWasmWithAbi(ABI_VERSION - 1);
    const fetched = executableWasmWithAbi(ABI_VERSION);

    writeCandidate(localBinariesDir(), relPath, staleLocal);
    const fetchedPath = writeCandidate(binariesDir(), relPath, fetched);

    expect(resolveBinary(relPath)).toBe(fetchedPath);
  });

  it("skips an uninspectable local .wasm for a valid fetched candidate", () => {
    const relPath = fixtureRelPath(".wasm");
    const fetched = executableWasmWithAbi(ABI_VERSION);

    writeCandidate(
      localBinariesDir(),
      relPath,
      new TextEncoder().encode("not a Wasm module"),
    );
    const fetchedPath = writeCandidate(binariesDir(), relPath, fetched);

    expect(resolveBinary(relPath)).toBe(fetchedPath);
  });

  it("prefers a local declared runtime data file over the fetched candidate", () => {
    const relPath = fixtureRelPath(".dat");
    const localPath = writeCandidate(
      localBinariesDir(),
      relPath,
      new TextEncoder().encode("local-runtime"),
    );
    writeCandidate(
      binariesDir(),
      relPath,
      new TextEncoder().encode("fetched-runtime"),
    );

    expect(resolveBinary(relPath)).toBe(localPath);
  });

  it("returns null only for a genuinely absent scalar artifact", () => {
    const missing = fixtureRelPath(".dat");
    expect(tryResolveBinary(missing)).toBeNull();

    const rejected = fixtureRelPath(".wasm");
    writeCandidate(
      localBinariesDir(),
      rejected,
      new TextEncoder().encode("not a Wasm module"),
    );
    expect(() => tryResolveBinary(rejected)).toThrow(
      /exists but was rejected by artifact policy/,
    );

    const dangling = fixtureRelPath(".dat");
    const danglingPath = candidatePath(localBinariesDir(), dangling);
    mkdirSync(dirname(danglingPath), { recursive: true });
    symlinkSync(`${danglingPath}.missing-target`, danglingPath);
    expect(() => tryResolveBinary(dangling)).toThrow(
      /exists but was rejected by artifact policy/,
    );
  });
});

describe("binary resolver package closures", () => {
  it("rejects noncanonical path spellings at every public resolver entry", () => {
    const fixture = createMultiOutputFixture();
    const canonical = fixture.members[0]!.relPath;
    const packagePrefix = `programs/wasm32/${fixture.name}`;
    const aliases = [
      `${packagePrefix}/./image.zip`,
      `${packagePrefix}//image.zip`,
      `${packagePrefix}/../${fixture.name}/image.zip`,
      canonical.replaceAll("/", "\\"),
      `/absolute/${canonical}`,
      `C:/${canonical}`,
    ];

    for (const alias of aliases) {
      expect(() => programOutputClosureRelPaths(alias)).toThrow(
        /normalized portable relative path/,
      );
      expect(() => resolveBinary(alias)).toThrow(
        /normalized portable relative path/,
      );
      expect(() => tryResolveBinary(alias)).toThrow(
        /normalized portable relative path/,
      );
      expect(() => tryResolveBinarySet([alias])).toThrow(
        /normalized portable relative path/,
      );
    }
  });

  it("leaves a nested path with no registry package directory on the single-artifact path", () => {
    const name = fixturePackageName();
    const relPath = `programs/wasm32/${name}/standalone.dat`;
    cleanupDirs.add(join(localBinariesDir(), "programs", "wasm32", name));
    const localPath = writeCandidate(
      localBinariesDir(),
      relPath,
      new TextEncoder().encode("standalone"),
    );

    expect(programOutputClosureRelPaths(relPath)).toBeNull();
    expect(resolveBinary(relPath)).toBe(localPath);
  });

  it("accepts a complete default identity context", () => {
    const name = fixturePackageName();
    const sourceArtifact = `${name}.wasm`;
    const relPath = `programs/wasm32/${sourceArtifact}`;
    const manifest = `kind = "program"
name = "${name}"
version = "1.0.0"
`;
    writeFixturePackageManifest(name, manifest);
    writeFixturePackageProjection(name, [{
      kind: "output",
      sourceArtifact,
      mirrorPath: sourceArtifact,
      outputName: name,
      forkInstrumentation: "disabled",
    }]);

    // The checked-in Default projection carries a complete first-hit registry
    // context, including the root boot artifact that is not a guest program.
    fixtureRegistryIdentities.kernel = {
      manifestSha256: "a".repeat(64),
      cacheKeys: {
        wasm32: "b".repeat(64),
        wasm64: "c".repeat(64),
      },
    };
    writeFixtureRegistryIndex();

    expect(programOutputClosureRelPaths(relPath)).toEqual([relPath]);
  });

  it("accepts a package row that reports its declared fictions, and rejects a malformed one", () => {
    const name = fixturePackageName();
    const sourceArtifact = `${name}.wasm`;
    const relPath = `programs/wasm32/${sourceArtifact}`;
    writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
version = "1.0.0"
`);
    writeFixturePackageProjection(name, [{
      kind: "output",
      sourceArtifact,
      mirrorPath: sourceArtifact,
      outputName: name,
      forkInstrumentation: "disabled",
    }]);
    fixtureRegistryIdentities.kernel = {
      manifestSha256: "a".repeat(64),
      cacheKeys: { wasm32: "b".repeat(64), wasm64: "c".repeat(64) },
    };
    const row = fixtureRegistryPackages[name] as Record<string, unknown>;
    row.fictions = [{
      name: "mprotect",
      reason: "fiber stack guard pages",
      selection: "mprotect:prot_none=accept-unenforced,prot_none_max=65536",
    }];
    writeFixtureRegistryIndex();
    expect(programOutputClosureRelPaths(relPath)).toEqual([relPath]);

    for (const fictions of [
      [],
      [{ name: "mprotect", reason: " ", selection: "mprotect:prot_none=accept-unenforced" }],
      [{ name: "mprotect", reason: "r", selection: "mmap:x=1" }],
      [{ name: "mprotect", reason: "r", selection: "mprotect:a=b", extra: 1 }],
    ]) {
      row.fictions = fictions;
      writeFixtureRegistryIndex();
      expect(() => programOutputClosureRelPaths(relPath)).toThrow(/malformed fictions/);
    }
    delete row.fictions;
    writeFixtureRegistryIndex();
  });

  it("matches Rust first-hit semantics by ignoring a directory without package.toml", () => {
    const name = fixturePackageName();
    mkdirSync(fixturePackageDirectory(name), { recursive: true });
    const relPath = `programs/wasm32/${name}/image.zip`;
    const localPath = writeCandidate(
      localBinariesDir(),
      relPath,
      new TextEncoder().encode("not-a-package"),
    );

    expect(programOutputClosureRelPaths(relPath)).toBeNull();
    expect(resolveBinary(relPath)).toBe(localPath);
  });

  it("matches Rust first-hit semantics when package.toml is not a file", () => {
    const name = fixturePackageName();
    const directory = fixturePackageDirectory(name);
    mkdirSync(join(directory, "package.toml"), { recursive: true });
    const relPath = `programs/wasm32/${name}/image.zip`;
    const localPath = writeCandidate(
      localBinariesDir(),
      relPath,
      new TextEncoder().encode("not-a-package"),
    );

    expect(programOutputClosureRelPaths(relPath)).toBeNull();
    expect(resolveBinary(relPath)).toBe(localPath);
  });

  it("does not parse an unrelated malformed manifest at runtime", () => {
    const malformedName = fixturePackageName();
    writeFixturePackageManifest(malformedName, `kind = "program"
name = "${malformedName}"
[[outputs]
name = "one"
wasm = "one.zip"
[[outputs]]
name = "two"
wasm = "two.zip"
`);
    const fixture = createMultiOutputFixture();
    expect(programOutputClosureRelPaths(fixture.members[0]!.relPath)).toEqual(
      fixture.members.map((member) => member.relPath),
    );
    expect(() => programOutputClosureRelPaths(
      `programs/wasm32/${malformedName}/one.zip`,
    )).toThrow(/absent from program-packages\.json/);

    const incompleteName = fixturePackageName();
    writeFixturePackageManifest(incompleteName, `kind = "program"
name = "${incompleteName}"
[[outputs]]
name = "one"
wasm = "one.zip"
[[outputs]]
name = "two"
`);
    expect(() => programOutputClosureRelPaths(
      `programs/wasm32/${incompleteName}/one.zip`,
    )).toThrow(/absent from program-packages\.json/);
  });

  it("discovers every output and runtime file in a multi-member package", () => {
    const fixture = createMultiOutputFixture();
    const expected = fixture.members.map((member) => member.relPath);

    for (const member of fixture.members) {
      expect(programOutputClosureRelPaths(member.relPath)).toEqual(expected);
    }
    expect(() => programOutputClosureRelPaths(
      `programs/wasm32/${fixture.name}/not-declared.zip`,
    )).toThrow(/is not a declared member of package/);
  });

  it("discovers Rust-valid package and output path components", () => {
    const name = `.binary resolver ${randomUUID()}`;
    writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
[[outputs]]
name = "image one"
wasm = "artifacts/image.zip"
[[outputs]]
name = ".bootstrap"
wasm = "support/bootstrap.zip"
`);
    writeFixturePackageProjection(name, [
      {
        kind: "output",
        sourceArtifact: "artifacts/image.zip",
        mirrorPath: `${name}/image one.zip`,
        outputName: "image one",
        forkInstrumentation: "auto",
      },
      {
        kind: "output",
        sourceArtifact: "support/bootstrap.zip",
        mirrorPath: `${name}/.bootstrap.zip`,
        outputName: ".bootstrap",
        forkInstrumentation: "auto",
      },
    ]);
    const members = [
      {
        relPath: `programs/wasm32/${name}/image one.zip`,
        sourceArtifact: "artifacts/image.zip",
      },
      {
        relPath: `programs/wasm32/${name}/.bootstrap.zip`,
        sourceArtifact: "support/bootstrap.zip",
      },
    ];
    for (const root of [localBinariesDir(), binariesDir()]) {
      cleanupDirs.add(join(root, "programs", "wasm32", name));
    }
    const canonicalRoot = fixtureCanonicalRoot(name);
    const targets = members.map((member) => realpathSync(
      linkClosureMember(binariesDir(), member, canonicalRoot),
    ));

    expect(programOutputClosureRelPaths(members[0]!.relPath)).toEqual(
      members.map((member) => member.relPath),
    );
    expect(resolveBinary(members[0]!.relPath)).toBe(targets[0]);
  });

  it("treats one output plus a runtime file as one package generation", () => {
    const name = fixturePackageName();
    writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
[[outputs]]
name = "${name}"
wasm = "${name}.wasm"
[[runtime_files]]
artifact = "share/runtime.dat"
guest_path = "/usr/share/runtime.dat"
`);
    writeFixturePackageProjection(name, [
      {
        kind: "output",
        sourceArtifact: `${name}.wasm`,
        mirrorPath: `${name}/${name}.wasm`,
        outputName: name,
        forkInstrumentation: "auto",
      },
      {
        kind: "runtime-file",
        sourceArtifact: "share/runtime.dat",
        mirrorPath: `${name}/share/runtime.dat`,
        guestPath: "/usr/share/runtime.dat",
        mode: 0o644,
      },
    ]);
    const members = [
      {
        relPath: `programs/wasm32/${name}/${name}.wasm`,
        sourceArtifact: `${name}.wasm`,
      },
      {
        relPath: `programs/wasm32/${name}/share/runtime.dat`,
        sourceArtifact: "share/runtime.dat",
      },
    ];
    for (const root of [localBinariesDir(), binariesDir()]) {
      cleanupDirs.add(join(root, "programs", "wasm32", name));
    }
    const canonicalRoot = fixtureCanonicalRoot(name);
    const targets = members.map((member, index) => {
      const mirror = linkClosureMember(
        binariesDir(),
        member,
        canonicalRoot,
        index === 0 ? executableWasmWithAbi(ABI_VERSION) : "runtime",
      );
      return realpathSync(mirror);
    });

    for (const member of members) {
      expect(programOutputClosureRelPaths(member.relPath)).toEqual(
        members.map((entry) => entry.relPath),
      );
    }
    expect(resolveBinary(members[0]!.relPath)).toBe(targets[0]);
    expect(tryResolveBinarySet(members.map((member) => member.relPath))).toEqual(
      targets,
    );

    const legacyFlatPath = `programs/wasm32/${name}.wasm`;
    expect(() => programOutputClosureRelPaths(legacyFlatPath)).toThrow(
      new RegExp(`Legacy flat resolver path.*${name}/${name}\\.wasm`),
    );
    expect(() => resolveBinary(legacyFlatPath)).toThrow(
      /Legacy flat resolver path/,
    );
    expect(() => tryResolveBinary(legacyFlatPath)).toThrow(
      /Legacy flat resolver path/,
    );
    expect(() => tryResolveBinarySet([legacyFlatPath])).toThrow(
      /Legacy flat resolver path/,
    );
    expect(() => programOutputClosureRelPaths(
      `programs/wasm64/${name}/${name}.wasm`,
    )).toThrow(/does not declare resolver artifacts for wasm64/);
  });

  it("rejects a stale nested directory after a package becomes scalar", () => {
    const name = fixturePackageName();
    writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
[[outputs]]
name = "${name}"
wasm = "${name}.wasm"
`);
    writeFixturePackageProjection(name, [
      {
        kind: "output",
        sourceArtifact: `${name}.wasm`,
        mirrorPath: `${name}.wasm`,
        outputName: name,
        forkInstrumentation: "auto",
      },
    ]);
    const staleNested = `programs/wasm32/${name}/${name}.wasm`;
    writeCandidate(
      localBinariesDir(),
      staleNested,
      executableWasmWithAbi(ABI_VERSION),
    );

    expect(() => programOutputClosureRelPaths(staleNested)).toThrow(
      /is not a declared member of package/,
    );
    expect(() => resolveBinary(staleNested)).toThrow(
      /is not a declared member of package/,
    );
  });

  it("fails a selected package when its generated projection is stale", () => {
    const fixture = createMultiOutputFixture();
    const manifestPath = join(
      fixtureRegistryRoot,
      fixture.name,
      "package.toml",
    );
    writeFileSync(
      manifestPath,
      `${readFileSync(manifestPath, "utf8")}\n# changed after projection\n`,
    );

    expect(() => programOutputClosureRelPaths(
      fixture.members[0]!.relPath,
    )).toThrow(/projection is stale/);
  });

  it("uses the requested arch when a scalar owner shares a legacy flat name", () => {
    const sharedOutput = `shared-${randomUUID()}`;
    const packageOwnedName = fixturePackageName();
    writeFixturePackageManifest(packageOwnedName, `kind = "program"
name = "${packageOwnedName}"
arches = ["wasm32", "wasm64"]
[[outputs]]
name = "${sharedOutput}"
wasm = "${sharedOutput}.wasm"
[[runtime_files]]
artifact = "share/runtime.dat"
guest_path = "/usr/share/runtime.dat"
`);
    writeFixturePackageProjection(
      packageOwnedName,
      [
        {
          kind: "output",
          sourceArtifact: `${sharedOutput}.wasm`,
          mirrorPath: `${packageOwnedName}/${sharedOutput}.wasm`,
          outputName: sharedOutput,
          forkInstrumentation: "auto",
        },
        {
          kind: "runtime-file",
          sourceArtifact: "share/runtime.dat",
          mirrorPath: `${packageOwnedName}/share/runtime.dat`,
          guestPath: "/usr/share/runtime.dat",
          mode: 0o644,
        },
      ],
      ["wasm32", "wasm64"],
    );
    const scalarName = fixturePackageName();
    writeFixturePackageManifest(scalarName, `kind = "program"
name = "${scalarName}"
arches = ["wasm32"]
[[outputs]]
name = "${sharedOutput}"
wasm = "${sharedOutput}.wasm"
`);
    writeFixturePackageProjection(scalarName, [
      {
        kind: "output",
        sourceArtifact: `${sharedOutput}.wasm`,
        mirrorPath: `${sharedOutput}.wasm`,
        outputName: sharedOutput,
        forkInstrumentation: "auto",
      },
    ]);

    expect(programOutputClosureRelPaths(
      `programs/wasm32/${sharedOutput}.wasm`,
    )).toEqual([`programs/wasm32/${sharedOutput}.wasm`]);
    expect(() => programOutputClosureRelPaths(
      `programs/wasm64/${sharedOutput}.wasm`,
    )).toThrow(/Legacy flat resolver path/);
  });

  it("does not merge a lower external registry over a first-hit package", () => {
    const name = fixturePackageName();
    writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
[[outputs]
name = "broken"
wasm = "broken.wasm"
`);

    const lowerRoot = mkdtempSync(join(tmpdir(), "kandelo-lower-registry-"));
    cleanupDirs.add(lowerRoot);
    const lowerDirectory = join(lowerRoot, name);
    mkdirSync(lowerDirectory, { recursive: true });
    const lowerManifest = `kind = "program"
name = "${name}"
[[outputs]]
name = "lower"
wasm = "lower.wasm"
[[runtime_files]]
artifact = "share/lower.dat"
guest_path = "/share/lower.dat"
`;
    writeFileSync(join(lowerDirectory, "package.toml"), lowerManifest);
    writeFileSync(
      join(lowerRoot, "program-packages.json"),
      `${JSON.stringify({
        format: "kandelo-program-packages-v2",
        identities: {
          [name]: {
            manifestSha256: createHash("sha256")
              .update(lowerManifest)
              .digest("hex"),
            cacheKeys: {
              wasm32: fixtureCacheKey(name),
              wasm64: fixtureCacheKey(name, "wasm64"),
            },
          },
        },
        packages: {
          [name]: {
            manifestSha256: createHash("sha256")
              .update(lowerManifest)
              .digest("hex"),
            arches: ["wasm32"],
            cacheKeys: {
              wasm32: fixtureCacheKey(name),
            },
            dependencyClosures: { wasm32: [] },
            members: [
              {
                kind: "output",
                sourceArtifact: "lower.wasm",
                mirrorPath: `${name}/lower.wasm`,
                outputName: "lower",
                forkInstrumentation: "auto",
              },
              {
                kind: "runtime-file",
                sourceArtifact: "share/lower.dat",
                mirrorPath: `${name}/share/lower.dat`,
                guestPath: "/share/lower.dat",
                mode: 0o644,
              },
            ],
          },
        },
      }, null, 2)}\n`,
    );
    process.env.WASM_POSIX_DEPS_REGISTRY =
      `${fixtureRegistryRoot}:${lowerRoot}`;
    resetBinaryResolverManifestCacheForTests();

    expect(() => programOutputClosureRelPaths(
      `programs/wasm32/${name}/lower.wasm`,
    )).toThrow(/absent from program-packages\.json/);
  });

  it("keeps a shadowed lower scalar program path fail-closed", () => {
    const upperRoot = mkdtempSync(join(tmpdir(), "kandelo-upper-library-shadow-"));
    const lowerRoot = mkdtempSync(join(tmpdir(), "kandelo-lower-program-shadow-"));
    cleanupDirs.add(upperRoot);
    cleanupDirs.add(lowerRoot);
    const name = fixturePackageName();
    const outputName = `shadowed-${randomUUID()}`;
    const upperManifest = `kind = "library"
name = "${name}"
version = "1.0.0"
`;
    const lowerManifest = `kind = "program"
name = "${name}"
version = "1.0.0"
`;
    writeStandaloneRegistry(upperRoot, {
      [name]: {
        manifest: upperManifest,
        cacheKeys: {
          wasm32: "1".repeat(64),
          wasm64: "2".repeat(64),
        },
      },
    });
    writeStandaloneRegistry(lowerRoot, {
      [name]: {
        manifest: lowerManifest,
        cacheKeys: {
          wasm32: "3".repeat(64),
          wasm64: "4".repeat(64),
        },
        projection: {
          arches: ["wasm32"],
          dependencyClosures: { wasm32: [] },
          members: [{
            kind: "output",
            sourceArtifact: `${outputName}.wasm`,
            mirrorPath: `${outputName}.wasm`,
            outputName,
            forkInstrumentation: "auto",
          }],
        },
      },
    });
    process.env.WASM_POSIX_DEPS_REGISTRY = `${upperRoot}:${lowerRoot}`;
    const relPath = `programs/wasm32/${outputName}.wasm`;
    writeCandidate(
      binariesDir(),
      relPath,
      executableWasmWithAbi(ABI_VERSION),
    );

    expect(() => programOutputClosureRelPaths(relPath)).toThrow(
      /selected at .* but is absent from program-packages\.json/,
    );
    expect(() => resolveBinary(relPath)).toThrow(
      /selected at .* but is absent from program-packages\.json/,
    );
  });

  it("accepts identical first-hit shadows and an external program generated against external:main", () => {
    const upperRoot = mkdtempSync(join(tmpdir(), "kandelo-upper-context-"));
    const lowerRoot = mkdtempSync(join(tmpdir(), "kandelo-lower-context-"));
    cleanupDirs.add(upperRoot);
    cleanupDirs.add(lowerRoot);
    const contextId = randomUUID();
    const dependencyName = `z-context-dependency-${contextId}`;
    const auxiliaryName = `a-context-dependency-${contextId}`;
    const externalName = fixturePackageName();
    const lowerProgramName = fixturePackageName();
    const dependencyManifest = `kind = "library"
name = "${dependencyName}"
version = "1.0.0"
depends_on = []
`;
    const auxiliaryManifest = `kind = "source"
name = "${auxiliaryName}"
version = "1.0.0"
depends_on = []
`;
    const externalManifest = `kind = "program"
name = "${externalName}"
version = "1.0.0"
depends_on = ["${dependencyName}@1.0.0"]
`;
    const lowerProgramManifest = `kind = "program"
name = "${lowerProgramName}"
version = "1.0.0"
depends_on = ["${dependencyName}@1.0.0"]
`;
    const dependencyKeys = {
      wasm32: "1".repeat(64),
      wasm64: "2".repeat(64),
    };
    const expectedDependency = standaloneDependencyIdentity(
      dependencyName,
      dependencyManifest,
      dependencyKeys.wasm32,
    );
    const auxiliaryKeys = {
      wasm32: "7".repeat(64),
      wasm64: "8".repeat(64),
    };
    const expectedAuxiliary = standaloneDependencyIdentity(
      auxiliaryName,
      auxiliaryManifest,
      auxiliaryKeys.wasm32,
    );
    const scalarProjection = (
      packageName: string,
      dependencyClosures: Record<string, FixtureDependencyIdentity[]>,
    ) => ({
      arches: ["wasm32"] as Array<"wasm32">,
      dependencyClosures,
      members: [{
        kind: "output" as const,
        sourceArtifact: `${packageName}.wasm`,
        mirrorPath: `${packageName}.wasm`,
        outputName: packageName,
        forkInstrumentation: "auto" as const,
      }],
    });

    writeStandaloneRegistry(
      upperRoot,
      {
        [dependencyName]: {
          manifest: dependencyManifest,
          cacheKeys: dependencyKeys,
        },
        [auxiliaryName]: {
          manifest: auxiliaryManifest,
          cacheKeys: auxiliaryKeys,
        },
        [externalName]: {
          manifest: externalManifest,
          cacheKeys: {
            wasm32: "3".repeat(64),
            wasm64: "4".repeat(64),
          },
          projection: scalarProjection(externalName, {
            // Deliberately z-before-a: dependency order is non-semantic.
            wasm32: [expectedDependency, expectedAuxiliary],
          }),
        },
      },
      {
        [lowerProgramName]: {
          manifest: lowerProgramManifest,
          cacheKeys: {
            wasm32: "5".repeat(64),
            wasm64: "6".repeat(64),
          },
          projection: scalarProjection(lowerProgramName, {
            wasm32: [expectedDependency],
          }),
        },
      },
    );
    writeStandaloneRegistry(lowerRoot, {
      [dependencyName]: {
        manifest: dependencyManifest,
        cacheKeys: dependencyKeys,
      },
      [lowerProgramName]: {
        manifest: lowerProgramManifest,
        cacheKeys: {
          wasm32: "5".repeat(64),
          wasm64: "6".repeat(64),
        },
        projection: scalarProjection(lowerProgramName, {
          wasm32: [expectedDependency],
        }),
      },
    });
    process.env.WASM_POSIX_DEPS_REGISTRY = `${upperRoot}:${lowerRoot}`;

    expect(programOutputClosureRelPaths(
      `programs/wasm32/${externalName}.wasm`,
    )).toEqual([`programs/wasm32/${externalName}.wasm`]);
    expect(programOutputClosureRelPaths(
      `programs/wasm32/${lowerProgramName}.wasm`,
    )).toEqual([`programs/wasm32/${lowerProgramName}.wasm`]);
  });

  it("accepts an external program generated against a changed transitive external:main context", () => {
    const upperRoot = mkdtempSync(join(tmpdir(), "kandelo-upper-external-context-"));
    const lowerRoot = mkdtempSync(join(tmpdir(), "kandelo-lower-external-context-"));
    cleanupDirs.add(upperRoot);
    cleanupDirs.add(lowerRoot);
    const leafName = fixturePackageName();
    const middleName = fixturePackageName();
    const externalName = fixturePackageName();
    const lowerLeafManifest = `kind = "source"
name = "${leafName}"
version = "1.0.0"
depends_on = []
[source]
url = "https://example.test/${leafName}.tar.gz"
sha256 = "${"0".repeat(64)}"
[license]
spdx = "MIT"
`;
    const upperLeafManifest = lowerLeafManifest.replace(
      "0".repeat(64),
      "1".repeat(64),
    );
    const middleManifest = `kind = "library"
name = "${middleName}"
version = "1.0.0"
depends_on = ["${leafName}@1.0.0"]
`;
    const externalManifest = `kind = "program"
name = "${externalName}"
version = "1.0.0"
depends_on = ["${middleName}@1.0.0"]
`;
    const upperLeafKeys = {
      wasm32: "1".repeat(64),
      wasm64: "2".repeat(64),
    };
    const combinedMiddleKeys = {
      wasm32: "3".repeat(64),
      wasm64: "4".repeat(64),
    };
    const externalKeys = {
      wasm32: "5".repeat(64),
      wasm64: "6".repeat(64),
    };
    const expectedLeaf = standaloneDependencyIdentity(
      leafName,
      upperLeafManifest,
      upperLeafKeys.wasm32,
    );
    const expectedMiddle = standaloneDependencyIdentity(
      middleName,
      middleManifest,
      combinedMiddleKeys.wasm32,
    );
    writeStandaloneRegistry(
      upperRoot,
      {
        [leafName]: {
          manifest: upperLeafManifest,
          cacheKeys: upperLeafKeys,
        },
        [externalName]: {
          manifest: externalManifest,
          cacheKeys: externalKeys,
          projection: {
            arches: ["wasm32"],
            dependencyClosures: {
              wasm32: [expectedLeaf, expectedMiddle],
            },
            members: [{
              kind: "output",
              sourceArtifact: `${externalName}.wasm`,
              mirrorPath: `${externalName}.wasm`,
              outputName: externalName,
              forkInstrumentation: "auto",
            }],
          },
        },
      },
      {
        [middleName]: {
          manifest: middleManifest,
          cacheKeys: combinedMiddleKeys,
        },
      },
    );
    writeStandaloneRegistry(lowerRoot, {
      [leafName]: {
        manifest: lowerLeafManifest,
        cacheKeys: {
          wasm32: "7".repeat(64),
          wasm64: "8".repeat(64),
        },
      },
      [middleName]: {
        manifest: middleManifest,
        cacheKeys: {
          wasm32: "9".repeat(64),
          wasm64: "a".repeat(64),
        },
      },
    });
    process.env.WASM_POSIX_DEPS_REGISTRY = `${upperRoot}:${lowerRoot}`;

    expect(programOutputClosureRelPaths(
      `programs/wasm32/${externalName}.wasm`,
    )).toEqual([`programs/wasm32/${externalName}.wasm`]);

    writeFileSync(
      join(lowerRoot, middleName, "package.toml"),
      `${middleManifest}build_input = "changed-after-projection"\n`,
    );
    expect(() =>
      programOutputClosureRelPaths(`programs/wasm32/${externalName}.wasm`)
    ).toThrow(new RegExp(`identity is stale.*${middleName}`));
  });

  it("uses the complete top projection for a lower program whose direct dependency is overridden", () => {
    const upperRoot = mkdtempSync(join(tmpdir(), "kandelo-upper-direct-shadow-"));
    const lowerRoot = mkdtempSync(join(tmpdir(), "kandelo-lower-direct-shadow-"));
    cleanupDirs.add(upperRoot);
    cleanupDirs.add(lowerRoot);
    const dependencyName = fixturePackageName();
    const programName = fixturePackageName();
    const lowerDependencyManifest = `kind = "library"
name = "${dependencyName}"
version = "1.0.0"
depends_on = []
[source]
url = "https://example.test/${dependencyName}.tar.gz"
sha256 = "${"0".repeat(64)}"
[license]
spdx = "MIT"
`;
    const upperDependencyManifest = lowerDependencyManifest.replace(
      "0".repeat(64),
      "1".repeat(64),
    );
    const programManifest = `kind = "program"
name = "${programName}"
version = "1.0.0"
depends_on = ["${dependencyName}@1.0.0"]
`;
    const upperDependencyIdentity = standaloneDependencyIdentity(
      dependencyName,
      upperDependencyManifest,
      "7".repeat(64),
    );
    const programProjection = (
      dependency: FixtureDependencyIdentity,
    ): StandaloneRegistryEntry["projection"] => ({
      arches: ["wasm32"],
      dependencyClosures: { wasm32: [dependency] },
      members: [{
        kind: "output",
        sourceArtifact: `${programName}.wasm`,
        mirrorPath: `${programName}.wasm`,
        outputName: programName,
        forkInstrumentation: "auto",
      }],
    });
    writeStandaloneRegistry(
      upperRoot,
      {
        [dependencyName]: {
          manifest: upperDependencyManifest,
          cacheKeys: {
            wasm32: "7".repeat(64),
            wasm64: "8".repeat(64),
          },
        },
      },
      {
        [programName]: {
          manifest: programManifest,
          cacheKeys: {
            wasm32: "d".repeat(64),
            wasm64: "e".repeat(64),
          },
          projection: programProjection(upperDependencyIdentity),
        },
      },
    );
    writeStandaloneRegistry(lowerRoot, {
      [dependencyName]: {
        manifest: lowerDependencyManifest,
        cacheKeys: {
          wasm32: "9".repeat(64),
          wasm64: "a".repeat(64),
        },
      },
      [programName]: {
        manifest: programManifest,
        cacheKeys: {
          wasm32: "b".repeat(64),
          wasm64: "c".repeat(64),
        },
        projection: programProjection(standaloneDependencyIdentity(
          dependencyName,
          lowerDependencyManifest,
          "9".repeat(64),
        )),
      },
    });
    process.env.WASM_POSIX_DEPS_REGISTRY = `${upperRoot}:${lowerRoot}`;

    expect(programOutputClosureRelPaths(
      `programs/wasm32/${programName}.wasm`,
    )).toEqual([`programs/wasm32/${programName}.wasm`]);

    process.env.WASM_POSIX_DEPS_REGISTRY = lowerRoot;
    expect(programOutputClosureRelPaths(
      `programs/wasm32/${programName}.wasm`,
    )).toEqual([`programs/wasm32/${programName}.wasm`]);
  });

  it("uses the complete top projection when a lower program's transitive dependency is overridden", () => {
    const upperRoot = mkdtempSync(join(tmpdir(), "kandelo-upper-transitive-shadow-"));
    const lowerRoot = mkdtempSync(join(tmpdir(), "kandelo-lower-transitive-shadow-"));
    cleanupDirs.add(upperRoot);
    cleanupDirs.add(lowerRoot);
    const leafName = fixturePackageName();
    const intermediateName = fixturePackageName();
    const programName = fixturePackageName();
    const lowerLeafManifest = `kind = "source"
name = "${leafName}"
version = "1.0.0"
depends_on = []
[source]
url = "https://example.test/${leafName}.tar.gz"
sha256 = "${"0".repeat(64)}"
[license]
spdx = "MIT"
`;
    const upperLeafManifest = lowerLeafManifest.replace(
      "0".repeat(64),
      "1".repeat(64),
    );
    const intermediateManifest = `kind = "library"
name = "${intermediateName}"
version = "1.0.0"
depends_on = ["${leafName}@1.0.0"]
`;
    const programManifest = `kind = "program"
name = "${programName}"
version = "1.0.0"
depends_on = ["${intermediateName}@1.0.0"]
`;
    const lowerLeafIdentity = standaloneDependencyIdentity(
      leafName,
      lowerLeafManifest,
      "d".repeat(64),
    );
    const intermediateIdentity = standaloneDependencyIdentity(
      intermediateName,
      intermediateManifest,
      "e".repeat(64),
    );
    const combinedLeafIdentity = standaloneDependencyIdentity(
      leafName,
      upperLeafManifest,
      "f".repeat(64),
    );
    const combinedIntermediateIdentity = standaloneDependencyIdentity(
      intermediateName,
      intermediateManifest,
      "4".repeat(64),
    );
    const programMembers: FixtureProjectionMember[] = [{
      kind: "output",
      sourceArtifact: `${programName}.wasm`,
      mirrorPath: `${programName}.wasm`,
      outputName: programName,
      forkInstrumentation: "auto",
    }];
    writeStandaloneRegistry(
      upperRoot,
      {
        [leafName]: {
          manifest: upperLeafManifest,
          cacheKeys: {
            wasm32: "f".repeat(64),
            wasm64: "f".repeat(64),
          },
        },
      },
      {
        [intermediateName]: {
          manifest: intermediateManifest,
          cacheKeys: {
            wasm32: "4".repeat(64),
            wasm64: "5".repeat(64),
          },
        },
        [programName]: {
          manifest: programManifest,
          cacheKeys: {
            wasm32: "6".repeat(64),
            wasm64: "7".repeat(64),
          },
          projection: {
            arches: ["wasm32"],
            dependencyClosures: {
              wasm32: [
                combinedIntermediateIdentity,
                combinedLeafIdentity,
              ].sort(
                (left, right) =>
                  left.packageName.localeCompare(right.packageName),
              ),
            },
            members: programMembers,
          },
        },
      },
    );
    writeStandaloneRegistry(lowerRoot, {
      [leafName]: {
        manifest: lowerLeafManifest,
        cacheKeys: {
          wasm32: lowerLeafIdentity.cacheKey,
          wasm64: lowerLeafIdentity.cacheKey,
        },
      },
      [intermediateName]: {
        manifest: intermediateManifest,
        cacheKeys: {
          wasm32: intermediateIdentity.cacheKey,
          wasm64: "1".repeat(64),
        },
      },
      [programName]: {
        manifest: programManifest,
        cacheKeys: {
          wasm32: "2".repeat(64),
          wasm64: "3".repeat(64),
        },
        projection: {
          arches: ["wasm32"],
          dependencyClosures: {
            wasm32: [intermediateIdentity, lowerLeafIdentity].sort(
              (left, right) => left.packageName.localeCompare(right.packageName),
            ),
          },
          members: programMembers,
        },
      },
    });
    process.env.WASM_POSIX_DEPS_REGISTRY = `${upperRoot}:${lowerRoot}`;

    expect(programOutputClosureRelPaths(
      `programs/wasm32/${programName}.wasm`,
    )).toEqual([`programs/wasm32/${programName}.wasm`]);
  });

  it("rejects unknown projection fields instead of widening the policy schema", () => {
    const name = fixturePackageName();
    writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
[[outputs]]
name = "${name}"
wasm = "${name}.wasm"
`);
    writeFixturePackageProjection(name, [{
      kind: "output",
      sourceArtifact: `${name}.wasm`,
      mirrorPath: `${name}.wasm`,
      outputName: name,
      forkInstrumentation: "auto",
    }]);
    const projected = fixtureRegistryPackages[name] as Record<string, unknown>;
    projected.unreviewedPolicy = true;
    writeFixtureRegistryIndex();

    expect(() => programOutputClosureRelPaths(
      `programs/wasm32/${name}.wasm`,
    )).toThrow(/malformed package/);
  });

  it("rejects a projection that invents a noncanonical scalar mirror layout", () => {
    const name = fixturePackageName();
    writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
[[outputs]]
name = "${name}"
wasm = "${name}.wasm"
`);
    writeFixturePackageProjection(name, [{
      kind: "output",
      sourceArtifact: `${name}.wasm`,
      mirrorPath: `${name}/${name}.wasm`,
      outputName: name,
      forkInstrumentation: "auto",
    }]);

    expect(() => programOutputClosureRelPaths(
      `programs/wasm32/${name}/${name}.wasm`,
    )).toThrow(/violate scalar\/package-directory layout/);
  });

  it("observes package additions and shape changes without a process restart", () => {
    const name = fixturePackageName();
    const nested = `programs/wasm32/${name}/first.wasm`;
    expect(programOutputClosureRelPaths(nested)).toBeNull();

    writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
[[outputs]]
name = "first"
wasm = "first.wasm"
[[outputs]]
name = "second"
wasm = "second.wasm"
`);
    writeFixturePackageProjection(name, [
      {
        kind: "output",
        sourceArtifact: "first.wasm",
        mirrorPath: `${name}/first.wasm`,
        outputName: "first",
        forkInstrumentation: "auto",
      },
      {
        kind: "output",
        sourceArtifact: "second.wasm",
        mirrorPath: `${name}/second.wasm`,
        outputName: "second",
        forkInstrumentation: "auto",
      },
    ]);
    expect(programOutputClosureRelPaths(nested)).toEqual([
      nested,
      `programs/wasm32/${name}/second.wasm`,
    ]);

    writeFixturePackageManifest(name, `kind = "program"
name = "${name}"
[[outputs]]
name = "first"
wasm = "first.wasm"
`);
    writeFixturePackageProjection(name, [{
      kind: "output",
      sourceArtifact: "first.wasm",
      mirrorPath: "first.wasm",
      outputName: "first",
      forkInstrumentation: "auto",
    }]);
    expect(() => programOutputClosureRelPaths(nested)).toThrow(
      /not a declared member/,
    );
    expect(programOutputClosureRelPaths(
      "programs/wasm32/first.wasm",
    )).toEqual(["programs/wasm32/first.wasm"]);
  });

  it("rejects cross-package file and package-directory mirror collisions", () => {
    const scalarName = fixturePackageName();
    const directoryName = fixturePackageName();
    writeFixturePackageManifest(scalarName, `kind = "program"
name = "${scalarName}"
[[outputs]]
name = "${directoryName}"
wasm = "artifact"
`);
    writeFixturePackageProjection(scalarName, [{
      kind: "output",
      sourceArtifact: "artifact",
      mirrorPath: directoryName,
      outputName: directoryName,
      forkInstrumentation: "auto",
    }]);
    writeFixturePackageManifest(directoryName, `kind = "program"
name = "${directoryName}"
[[outputs]]
name = "first"
wasm = "first.wasm"
[[outputs]]
name = "second"
wasm = "second.wasm"
`);
    writeFixturePackageProjection(directoryName, [
      {
        kind: "output",
        sourceArtifact: "first.wasm",
        mirrorPath: `${directoryName}/first.wasm`,
        outputName: "first",
        forkInstrumentation: "auto",
      },
      {
        kind: "output",
        sourceArtifact: "second.wasm",
        mirrorPath: `${directoryName}/second.wasm`,
        outputName: "second",
        forkInstrumentation: "auto",
      },
    ]);

    expect(() => programOutputClosureRelPaths(
      `programs/wasm32/${directoryName}/first.wasm`,
    )).toThrow(/conflict between selected packages/);
  });

  it("accepts Rust-valid literal-string metadata through the generated projection", () => {
    const name = fixturePackageName();
    writeFixturePackageManifest(name, `kind = 'program'
name = '${name}'
[[outputs]]
name = '${name}'
wasm = '${name}.wasm'
[[runtime_files]]
artifact = 'share/runtime.dat'
guest_path = '/usr/share/runtime.dat'
`);
    writeFixturePackageProjection(name, [
      {
        kind: "output",
        sourceArtifact: `${name}.wasm`,
        mirrorPath: `${name}/${name}.wasm`,
        outputName: name,
        forkInstrumentation: "auto",
      },
      {
        kind: "runtime-file",
        sourceArtifact: "share/runtime.dat",
        mirrorPath: `${name}/share/runtime.dat`,
        guestPath: "/usr/share/runtime.dat",
        mode: 0o644,
      },
    ]);

    const nested = `programs/wasm32/${name}/${name}.wasm`;
    expect(programOutputClosureRelPaths(nested)).toEqual([
      nested,
      `programs/wasm32/${name}/share/runtime.dat`,
    ]);
    expect(() => programOutputClosureRelPaths(
      `programs/wasm32/${name}.wasm`,
    )).toThrow(/Legacy flat resolver path/);
  });

  it("accepts mirror symlinks that all target one canonical generation", () => {
    const fixture = createMultiOutputFixture();
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    const mirrors = fixture.members.map((member) =>
      linkClosureMember(binariesDir(), member, canonicalRoot)
    );

    const targets = mirrors.map((mirror) => realpathSync(mirror));
    expect(resolveBinary(fixture.members[0]!.relPath)).toBe(targets[0]);
    expect(tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    )).toEqual(targets);

    const localCanonicalRoot = fixtureLocalCanonicalRoot(fixture.name);
    const localMirrors = fixture.members.map((member) => {
      const target = writeCanonicalMember(
        localCanonicalRoot,
        member.sourceArtifact,
        `local:${member.relPath}`,
      );
      const mirror = join(localBinariesDir(), member.relPath);
      mkdirSync(dirname(mirror), { recursive: true });
      symlinkSync(relative(dirname(mirror), target), mirror);
      return mirror;
    });
    const localTargets = localMirrors.map((mirror) => realpathSync(mirror));
    expect(resolveBinary(fixture.members[0]!.relPath)).toBe(localTargets[0]);
    expect(tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    )).toEqual(localTargets);
  });

  it("shares an explicit package cache root with archive-stage consumers", () => {
    const explicitCacheRoot = mkdtempSync(
      join(tmpdir(), "kandelo-explicit-package-cache-"),
    );
    cleanupDirs.add(explicitCacheRoot);
    process.env.WASM_POSIX_BINARY_CACHE_ROOT = explicitCacheRoot;
    const fixture = createMultiOutputFixture();
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    const mirrors = fixture.members.map((member) =>
      linkClosureMember(binariesDir(), member, canonicalRoot)
    );
    const targets = mirrors.map((mirror) => realpathSync(mirror));

    expect(binaryProgramCacheRoot()).toBe(join(explicitCacheRoot, "programs"));
    expect(resolveBinary(fixture.members[0]!.relPath)).toBe(targets[0]);
    expect(tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    )).toEqual(targets);
  });

  it("accepts a relocated prepared workspace with relative links into one package generation", () => {
    const relocatedRepo = mkdtempSync(
      join(tmpdir(), "kandelo-relocated-test-workspace-"),
    );
    cleanupDirs.add(relocatedRepo);
    writeFileSync(
      join(relocatedRepo, "Cargo.toml"),
      "[workspace]\nmembers = []\n",
    );
    writeFileSync(
      join(relocatedRepo, "package.json"),
      '{"name":"kandelo","private":true}\n',
    );
    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = relocatedRepo;
    process.env.WASM_POSIX_BINARY_CACHE_ROOT = ".ci-test-binary-cache";

    const fixture = createMultiOutputFixture();
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    const mirrors = fixture.members.map((member) => {
      const target = writeCanonicalMember(
        canonicalRoot,
        member.sourceArtifact,
        member.relPath,
      );
      const mirror = join(binariesDir(), member.relPath);
      mkdirSync(dirname(mirror), { recursive: true });
      symlinkSync(relative(dirname(mirror), target), mirror);
      return mirror;
    });
    const targets = mirrors.map((mirror) => realpathSync(mirror));

    expect(binaryProgramCacheRoot()).toBe(
      join(relocatedRepo, ".ci-test-binary-cache", "programs"),
    );
    expect(
      mirrors.map((mirror) => readlinkSync(mirror).startsWith("/")),
    ).toEqual(mirrors.map(() => false));
    expect(resolveBinary(fixture.members[0]!.relPath)).toBe(targets[0]);
    expect(tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    )).toEqual(targets);
  });

  it("uses bundled package policy for a sealed runtime without source recipes", () => {
    const relocatedRepo = mkdtempSync(
      join(tmpdir(), "kandelo-sealed-formula-runtime-"),
    );
    cleanupDirs.add(relocatedRepo);
    writeFileSync(
      join(relocatedRepo, "Cargo.toml"),
      "[workspace]\nmembers = []\n",
    );
    writeFileSync(
      join(relocatedRepo, "package.json"),
      '{"name":"kandelo","private":true}\n',
    );
    const fixture = createScalarOutputFixture();
    setBundledProgramPackageIndexPathForTests(
      join(fixtureRegistryRoot, "program-packages.json"),
    );

    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = relocatedRepo;
    process.env.WASM_POSIX_BINARY_CACHE_ROOT = ".ci-test-binary-cache";
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    const mirror = linkClosureMember(
      binariesDir(),
      fixture,
      canonicalRoot,
      executableWasmWithAbi(ABI_VERSION),
    );

    process.env.WASM_POSIX_DEPS_REGISTRY = join(
      relocatedRepo,
      "explicit-missing-registry",
    );
    expect(() => resolveBinary(fixture.relPath)).toThrow(
      /not selected|no matching selected package projection/,
    );

    delete process.env.WASM_POSIX_DEPS_REGISTRY;
    writeFileSync(join(relocatedRepo, "packages"), "not a directory\n");
    expect(() => resolveBinary(fixture.relPath)).toThrow();
    rmSync(join(relocatedRepo, "packages"));

    // Leftover source at a historical package path must not manufacture a
    // source registry. The sealed runtime still resolves programs against
    // the bounded index shipped beside the host runtime.
    mkdirSync(
      join(relocatedRepo, "packages/registry/openssl/src/tls"),
      { recursive: true },
    );

    // WHY: only an omitted default source registry may fall back to bundled
    // installed policy. An explicit registry remains authoritative even when
    // it is empty or missing, so caller selection cannot be silently widened.
    expect(resolveBinary(fixture.relPath)).toBe(realpathSync(mirror));

    const unrelated = createScalarOutputFixture();
    const unrelatedStaleKey = "e".repeat(64);
    (
      fixtureRegistryIdentities[unrelated.name] as {
        cacheKeys: Record<string, string>;
      }
    ).cacheKeys.wasm32 = unrelatedStaleKey;
    (
      fixtureRegistryPackages[unrelated.name] as {
        cacheKeys: Record<string, string>;
      }
    ).cacheKeys.wasm32 = unrelatedStaleKey;
    writeFixtureRegistryIndex();
    expect(resolveBinary(fixture.relPath)).toBe(realpathSync(mirror));

    // WHY: bundled policy is inert identity, but it is still authoritative
    // for every physical generation the sealed runtime carries. A valid yet
    // stale selected row must not relabel current cache bytes; the generation
    // basename binds the expected package name, architecture, and cache key.
    const selectedStaleKey = "f".repeat(64);
    (
      fixtureRegistryIdentities[fixture.name] as {
        cacheKeys: Record<string, string>;
      }
    ).cacheKeys.wasm32 = selectedStaleKey;
    (
      fixtureRegistryPackages[fixture.name] as {
        cacheKeys: Record<string, string>;
      }
    ).cacheKeys.wasm32 = selectedStaleKey;
    writeFixtureRegistryIndex();
    expect(() => resolveBinary(fixture.relPath)).toThrow(
      /fetched mirror targets are not one canonical program-cache generation/,
    );
  });

  it("resolves one complete package after its prepared workspace archive is relocated", () => {
    const sourceRepo = mkdtempSync(
      join(tmpdir(), "kandelo-test-workspace-source-"),
    );
    const relocatedRepo = mkdtempSync(
      join(tmpdir(), "kandelo-test-workspace-relocated-"),
    );
    const sourceCache = mkdtempSync(
      join(tmpdir(), "kandelo-test-workspace-cache-"),
    );
    cleanupDirs.add(sourceRepo);
    cleanupDirs.add(relocatedRepo);
    cleanupDirs.add(sourceCache);

    const actualRepo = findRepoRoot();
    const memory64FixtureManifest =
      "scripts/browser-memory64-example-fixtures.txt";
    const memory64FixtureReader =
      "scripts/browser-memory64-example-fixtures.sh";
    const memory64ExampleSources = readFileSync(
      join(actualRepo, memory64FixtureManifest),
      "utf8",
    )
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => line !== "" && !line.startsWith("#"));
    const memory64ExampleOutputs = memory64ExampleSources.map(
      (source) => `${source.slice(0, -2)}.wasm64.wasm`,
    );
    const packer = join(sourceRepo, "scripts", "pack-ci-test-workspace.sh");
    mkdirSync(dirname(packer), { recursive: true });
    copyFileSync(
      join(actualRepo, "scripts", "pack-ci-test-workspace.sh"),
      packer,
    );
    chmodSync(packer, 0o755);
    const portableStager = join(
      sourceRepo,
      "scripts",
      "stage-portable-resolver-binaries.sh",
    );
    copyFileSync(
      join(actualRepo, "scripts", "stage-portable-resolver-binaries.sh"),
      portableStager,
    );
    chmodSync(portableStager, 0o755);
    for (const contractFile of [
      memory64FixtureManifest,
      memory64FixtureReader,
    ]) {
      const target = join(sourceRepo, contractFile);
      copyFileSync(join(actualRepo, contractFile), target);
    }
    for (const relPath of memory64ExampleSources) {
      const path = join(sourceRepo, relPath);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, relPath);
    }

    const fakeBin = join(sourceRepo, "fixture-bin");
    mkdirSync(fakeBin, { recursive: true });
    const rustc = join(fakeBin, "rustc");
    writeFileSync(
      rustc,
      "#!/bin/sh\n[ \"${1:-}\" = -vV ] && printf 'host: fixture-host\\n'\n",
    );
    chmodSync(rustc, 0o755);
    const xtask = join(
      sourceRepo,
      "target",
      "fixture-host",
      "release",
      "xtask",
    );
    const kernelCacheKey = "a".repeat(64);
    mkdirSync(dirname(xtask), { recursive: true });
    writeFileSync(
      xtask,
      `#!/bin/sh
if [ "\${1:-}" = build-deps ] && [ "\${2:-}" = cache-root ] && [ "$#" -eq 2 ]; then
  printf '%s\\n' "$WASM_POSIX_BINARY_CACHE_ROOT"
  exit 0
fi
if [ "\${1:-}" = build-deps ]; then
  shift
  arch=""
  if [ "\${1:-}" = --arch ]; then
    arch="\${2:-}"
    shift 2
  fi
  if [ "\${1:-}" = sha ] && [ "$arch" = wasm32 ] &&
     [ "\${2:-}" = kernel ]; then
    printf '%s\\n' "${kernelCacheKey}"
    exit 0
  fi
  if [ "\${1:-}" = output-metadata ] &&
     [ "\${2:-}" = kernel ] && [ "\${3:-}" = kernel.wasm ]; then
    printf '%s\\n' '{"source_artifact":"kernel.wasm","mirror_path":"kernel.wasm"}'
    exit 0
  fi
fi
exit 2
`,
    );
    chmodSync(xtask, 0o755);

    for (const relPath of [
      "local-binaries/test-fixtures/wasm32/kms-cursor.wasm",
      "local-binaries/test-fixtures/wasm32/host-tcp-service-client.wasm",
      "local-binaries/test-fixtures/wasm32/fork-memory-clone.wasm",
      "host/wasm/rootfs.kandelo-disk",
      "examples/gencat.wasm",
      "examples/pthread_channel_reuse_test.wasm",
      "examples/wait_lifecycle_test.wasm",
      "examples/orphan_reparent_test.wasm",
      ...memory64ExampleOutputs,
      "benchmarks/wasm/pipe-throughput.wasm",
      "benchmarks/wasm/file-throughput.wasm",
      "benchmarks/wasm/syscall-latency.wasm",
      "benchmarks/wasm/fork-bench.wasm",
      "benchmarks/wasm/clone-bench.wasm",
      "benchmarks/wasm/spawn-bench.wasm",
      "benchmarks/wasm/hello.wasm",
    ]) {
      const path = join(sourceRepo, relPath);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, relPath);
    }

    // WHY: kernel.wasm is a package-owned compatibility mirror. Model the
    // same claimed immutable generation as the real build instead of letting
    // this workspace fixture bypass the ownership contract with anonymous
    // bytes.
    const kernelIdentity = join(
      sourceRepo,
      "local-binaries",
      ".kandelo-local-generations",
      "wasm32",
      "kernel",
      kernelCacheKey,
    );
    const kernelGeneration = join(kernelIdentity, "fixture-session");
    const kernelTarget = join(kernelGeneration, "kernel.wasm");
    mkdirSync(kernelGeneration, { recursive: true });
    writeFileSync(kernelTarget, "local kernel");
    chmodSync(kernelTarget, 0o444);
    writeFileSync(
      join(kernelIdentity, ".fixture-session.publication-claimed"),
      "",
    );
    symlinkSync(
      kernelTarget,
      join(sourceRepo, "local-binaries", "kernel.wasm"),
    );

    const fixture = createMultiOutputFixture();
    const cacheKey = fixtureCacheKey(fixture.name);
    const generation = join(
      sourceCache,
      "programs",
      `${fixture.name}-1.0.0-rev1-wasm32-abi1-${cacheKey}`,
    );
    const originalTargets: string[] = [];
    for (const member of fixture.members) {
      const target = writeCanonicalMember(
        generation,
        member.sourceArtifact,
        member.relPath,
      );
      const mirror = join(sourceRepo, "binaries", member.relPath);
      mkdirSync(dirname(mirror), { recursive: true });
      symlinkSync(target, mirror);
      originalTargets.push(target);
    }

    const archive = join(sourceRepo, "prepared-workspace.tar.zst");
    execFileSync("bash", [packer, archive], {
      cwd: sourceRepo,
      env: {
        ...process.env,
        PATH: `${fakeBin}:${process.env.PATH ?? ""}`,
        WASM_POSIX_BINARY_CACHE_ROOT: sourceCache,
      },
      stdio: "pipe",
    });
    writeFileSync(
      join(relocatedRepo, "Cargo.toml"),
      "[workspace]\nmembers = []\n",
    );
    writeFileSync(
      join(relocatedRepo, "package.json"),
      '{"name":"kandelo","private":true}\n',
    );
    execFileSync(
      "tar",
      ["--zstd", "-xf", archive, "-C", relocatedRepo],
      { stdio: "pipe" },
    );
    for (const relPath of memory64ExampleOutputs) {
      expect(readFileSync(join(relocatedRepo, relPath), "utf8")).toBe(relPath);
    }

    process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT = relocatedRepo;
    process.env.WASM_POSIX_BINARY_CACHE_ROOT = ".ci-test-binary-cache";
    const relocatedMirrors = fixture.members.map((member) =>
      join(relocatedRepo, "binaries", member.relPath)
    );
    expect(
      relocatedMirrors.map((mirror) => readlinkSync(mirror).startsWith("/")),
    ).toEqual(relocatedMirrors.map(() => false));

    const relocatedTargets = relocatedMirrors.map((mirror) =>
      realpathSync(mirror)
    );
    const portablePrograms = realpathSync(join(
      relocatedRepo,
      ".ci-test-binary-cache",
      "programs",
    ));
    expect(relocatedTargets.every((target) =>
      target.startsWith(`${portablePrograms}/`)
    )).toBe(true);
    expect(resolveBinary(fixture.members[0]!.relPath)).toBe(
      relocatedTargets[0],
    );
    expect(tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    )).toEqual(relocatedTargets);
    expect(originalTargets).not.toEqual(relocatedTargets);
  });

  it("anchors a relative explicit package cache at the Kandelo repository", () => {
    const relativeRoot = `.test-package-cache-${randomUUID()}`;
    process.env.WASM_POSIX_BINARY_CACHE_ROOT = relativeRoot;
    expect(binaryProgramCacheRoot()).toBe(
      join(findRepoRoot(), relativeRoot, "programs"),
    );
  });

  it("anchors a relative registry root at Kandelo even from an app cwd", () => {
    const repo = findRepoRoot();
    const relativeRoot = `.test-program-registry-${randomUUID()}`;
    const registryRoot = join(repo, relativeRoot);
    cleanupDirs.add(registryRoot);
    const savedFixtureRoot = fixtureRegistryRoot;
    const savedFixturePackages = fixtureRegistryPackages;
    const savedCwd = process.cwd();
    try {
      fixtureRegistryRoot = registryRoot;
      fixtureRegistryPackages = {};
      mkdirSync(registryRoot, { recursive: true });
      writeFixtureRegistryIndex();
      const fixture = createScalarOutputFixture();
      process.env.WASM_POSIX_DEPS_REGISTRY = relativeRoot;
      process.chdir(join(repo, "apps", "browser-demos"));
      const canonicalRoot = fixtureCanonicalRoot(fixture.name);
      const mirror = linkClosureMember(
        binariesDir(),
        fixture,
        canonicalRoot,
        executableWasmWithAbi(ABI_VERSION),
      );

      expect(relative(repo, mirror)).toContain("binaries/programs/wasm32/");
      expect(resolveBinary(fixture.relPath)).toBe(realpathSync(mirror));
    } finally {
      process.chdir(savedCwd);
      fixtureRegistryRoot = savedFixtureRoot;
      fixtureRegistryPackages = savedFixturePackages;
    }
  });

  it("binds a fetched scalar output to its projected package and cache identity", () => {
    const fixture = createScalarOutputFixture();
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    const mirror = linkClosureMember(
      binariesDir(),
      fixture,
      canonicalRoot,
      executableWasmWithAbi(ABI_VERSION),
    );

    expect(programOutputClosureRelPaths(fixture.relPath)).toEqual([
      fixture.relPath,
    ]);
    expect(resolveBinary(fixture.relPath)).toBe(realpathSync(mirror));
  });

  it("binds a local scalar output to its projected package and cache identity", () => {
    const fixture = createScalarOutputFixture();
    const canonicalRoot = fixtureLocalCanonicalRoot(fixture.name);
    const mirror = linkClosureMember(
      localBinariesDir(),
      fixture,
      canonicalRoot,
      executableWasmWithAbi(ABI_VERSION),
    );

    expect(resolveBinary(fixture.relPath)).toBe(realpathSync(mirror));
  });

  it("rejects stale fetched and local scalar generations after a recipe switch", () => {
    const fixture = createScalarOutputFixture();
    const oldCacheKey = fixtureCacheKey(fixture.name);
    const fetchedRoot = fixtureCanonicalRoot(
      fixture.name,
      "wasm32",
      oldCacheKey,
    );
    const localRoot = fixtureLocalCanonicalRoot(
      fixture.name,
      "wasm32",
      oldCacheKey,
    );
    linkClosureMember(
      binariesDir(),
      fixture,
      fetchedRoot,
      executableWasmWithAbi(ABI_VERSION),
    );
    linkClosureMember(
      localBinariesDir(),
      fixture,
      localRoot,
      executableWasmWithAbi(ABI_VERSION),
    );

    const outputName = fixture.relPath.split("/").at(-1)!.replace(/\.wasm$/, "");
    writeFixturePackageManifest(fixture.name, `kind = "program"
name = "${fixture.name}"
version = "2.0.0"
kernel_abi = ${ABI_VERSION}
depends_on = []
[source]
url = "https://example.invalid/${fixture.name}-v2.tar.gz"
sha256 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
[license]
spdx = "MIT"
[[outputs]]
name = "${outputName}"
wasm = "${fixture.sourceArtifact}"
`);
    const newCacheKey = "b".repeat(64);
    writeFixturePackageProjection(
      fixture.name,
      [{
        kind: "output",
        sourceArtifact: fixture.sourceArtifact,
        mirrorPath: `${outputName}.wasm`,
        outputName,
        forkInstrumentation: "auto",
      }],
      ["wasm32"],
      { wasm32: newCacheKey },
    );

    expect(() => resolveBinary(fixture.relPath)).toThrow(
      /shared package identity rejected/,
    );
    expect(() => tryResolveBinarySet([fixture.relPath])).toThrow(
      /shared package identity rejected/,
    );
  });

  it("rejects resolver-owned scalar links after their output is renamed", () => {
    const fixture = createScalarOutputFixture();
    const fetchedRoot = fixtureCanonicalRoot(fixture.name);
    const localRoot = fixtureLocalCanonicalRoot(fixture.name);
    const localMirror = linkClosureMember(
      localBinariesDir(),
      fixture,
      localRoot,
      executableWasmWithAbi(ABI_VERSION),
    );
    linkClosureMember(
      binariesDir(),
      fixture,
      fetchedRoot,
      executableWasmWithAbi(ABI_VERSION),
    );

    const renamedOutput = `renamed-${randomUUID()}`;
    writeFixturePackageManifest(fixture.name, `kind = "program"
name = "${fixture.name}"
version = "2.0.0"
depends_on = []
[source]
url = "https://example.invalid/${fixture.name}-v2.tar.gz"
sha256 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
[license]
spdx = "MIT"
[[outputs]]
name = "${renamedOutput}"
wasm = "bin/${renamedOutput}.zip"
`);
    writeFixturePackageProjection(fixture.name, [{
      kind: "output",
      sourceArtifact: `bin/${renamedOutput}.zip`,
      mirrorPath: `${renamedOutput}.zip`,
      outputName: renamedOutput,
      forkInstrumentation: "auto",
    }]);

    expect(() => resolveBinary(fixture.relPath)).toThrow(
      /resolver-owned program generation has no matching selected package projection/,
    );
    rmSync(localMirror);
    expect(() => resolveBinary(fixture.relPath)).toThrow(
      /resolver-owned program generation has no matching selected package projection/,
    );
  });

  it("accepts local mirrors only from one direct immutable local generation", () => {
    const fixture = createMultiOutputFixture();
    const canonicalRoot = fixtureLocalCanonicalRoot(fixture.name);
    const mirrors = fixture.members.map((member) =>
      linkClosureMember(localBinariesDir(), member, canonicalRoot)
    );
    const targets = mirrors.map((mirror) => realpathSync(mirror));

    expect(resolveBinary(fixture.members[0]!.relPath)).toBe(targets[0]);
    expect(tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    )).toEqual(targets);
  });

  it("rejects stale fetched and local multi-member cache identities", () => {
    const fixture = createMultiOutputFixture();
    const wrongCacheKey = "c".repeat(64);
    const fetchedRoot = fixtureCanonicalRoot(
      fixture.name,
      "wasm32",
      wrongCacheKey,
    );
    const localRoot = fixtureLocalCanonicalRoot(
      fixture.name,
      "wasm32",
      wrongCacheKey,
    );
    for (const member of fixture.members) {
      linkClosureMember(binariesDir(), member, fetchedRoot);
      linkClosureMember(localBinariesDir(), member, localRoot);
    }

    expect(() => resolveBinary(fixture.members[0]!.relPath)).toThrow(
      /shared package identity rejected/,
    );
  });

  it("rejects fetched mirrors whose target is outside the canonical program cache", () => {
    const fixture = createMultiOutputFixture();
    const arbitraryRoot = fixtureArbitraryRoot();
    for (const member of fixture.members) {
      linkClosureMember(binariesDir(), member, arbitraryRoot);
    }

    expect(() => resolveBinary(fixture.members[0]!.relPath)).toThrow(
      /fetched mirror targets are not one canonical program-cache generation/,
    );
  });

  // A host that uses fetched binaries serves a library's side modules
  // (each module and its grouped variant) from the program mirror, linked
  // into the library's generation in the cache's library namespace, so an
  // image's lazy libudev.so.1 resolves there as it does from the
  // source-only projection (slice 7 round 7).
  it("resolves a library's side modules from its fetched library-cache generation", () => {
    const name = fixturePackageName();
    writeFixturePackageManifest(name, `kind = "library"
name = "${name}"
version = "1.0.0"
depends_on = []

[source]
url = "https://example.invalid/${name}.tar.gz"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

[license]
spdx = "MIT"

[outputs]
libs = ["lib/libudev.a", "lib/libudev.so"]
files = ["lib/libudev-imports.txt"]

[[side_modules]]
artifact = "lib/libudev.so"
guest_path = "/usr/lib/libudev.so.1"
`);
    const members = ["lib/libudev.so", "lib/libudev-shared.wasm"].map((artifact) => ({
      relPath: `programs/wasm32/${name}/${artifact}`,
      sourceArtifact: artifact,
    }));
    writeFixturePackageProjection(name, members.map((member) => ({
      kind: "runtime-file" as const,
      sourceArtifact: member.sourceArtifact,
      mirrorPath: `${name}/${member.sourceArtifact}`,
      guestPath: "/usr/lib/libudev.so.1",
      mode: 0o755,
      sideModule: true as const,
    })));
    for (const root of [localBinariesDir(), binariesDir()]) {
      cleanupDirs.add(join(root, "programs", "wasm32", name));
    }
    const libraryRoot = join(
      binaryLibraryCacheRoot(),
      `${name}-1.0.0-rev1-wasm32-abi1-${fixtureCacheKey(name)}`,
    );
    mkdirSync(libraryRoot, { recursive: true });
    cleanupDirs.add(libraryRoot);
    // The variant is named `.wasm` but is a declared side module
    // (`sideModule`), not an executable: the executable-program policy does
    // not judge it (round 8; review 9h M7).
    const targets = members.map((member) => realpathSync(
      linkClosureMember(binariesDir(), member, libraryRoot,
        member.relPath.endsWith(".wasm") ? groupedSideModuleWasm() : member.relPath),
    ));

    expect(resolveBinary(members[0]!.relPath)).toBe(targets[0]);
    expect(resolveLazyAssetPath(`kandelo-lazy:${members[1]!.relPath}`)).toBe(targets[1]);
  });

  it("pins canonical member paths across a concurrent live-directory swap", () => {
    const fixture = createMultiOutputFixture();
    const oldCanonicalRoot = fixtureLocalCanonicalRoot(fixture.name);
    const oldMirrors = fixture.members.map((member) =>
      linkClosureMember(
        localBinariesDir(),
        member,
        oldCanonicalRoot,
        "generation",
      )
    );
    const pinned = tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    );
    expect(pinned).toEqual(oldMirrors.map((mirror) => realpathSync(mirror)));

    const newCanonicalRoot = fixtureLocalCanonicalRoot(fixture.name);
    const liveDirectory = join(
      localBinariesDir(),
      "programs",
      "wasm32",
      fixture.name,
    );
    const stagedDirectory = `${liveDirectory}.test-stage-${randomUUID()}`;
    cleanupDirs.add(stagedDirectory);
    const newTargets: string[] = [];
    for (const member of fixture.members) {
      const target = writeCanonicalMember(
        newCanonicalRoot,
        member.sourceArtifact,
        "generation",
      );
      newTargets.push(target);
      const packageRelative = member.relPath.split("/").slice(3).join("/");
      const mirror = join(stagedDirectory, packageRelative);
      mkdirSync(dirname(mirror), { recursive: true });
      symlinkSync(target, mirror);
    }
    const backupDirectory = `${liveDirectory}.test-backup-${randomUUID()}`;
    cleanupDirs.add(backupDirectory);
    renameSync(liveDirectory, backupDirectory);
    renameSync(stagedDirectory, liveDirectory);

    expect(pinned).toEqual(
      fixture.members.map((member) =>
        join(oldCanonicalRoot, ...member.sourceArtifact.split("/"))
      ),
    );
    expect(tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    )).toEqual(newTargets);
  });

  it("uses the whole fetched closure when a local runtime member is absent", () => {
    const fixture = createMultiOutputFixture();
    writeCandidate(
      localBinariesDir(),
      fixture.members[0]!.relPath,
      new TextEncoder().encode("partial-local-output"),
    );
    writeCandidate(
      localBinariesDir(),
      fixture.members[1]!.relPath,
      new TextEncoder().encode("partial-local-output"),
    );
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    const fetched = fixture.members.map((member) =>
      linkClosureMember(binariesDir(), member, canonicalRoot)
    );

    expect(resolveBinary(fixture.members[0]!.relPath)).toBe(
      realpathSync(fetched[0]!),
    );
  });

  it("rejects preexisting same-tier symlinks into different canonical generations", () => {
    const fixture = createMultiOutputFixture();
    const firstCanonicalRoot = fixtureLocalCanonicalRoot(fixture.name);
    const secondCanonicalRoot = fixtureLocalCanonicalRoot(fixture.name);
    linkClosureMember(
      localBinariesDir(),
      fixture.members[0]!,
      firstCanonicalRoot,
    );
    for (const member of fixture.members.slice(1)) {
      linkClosureMember(localBinariesDir(), member, secondCanonicalRoot);
    }

    expect(() => resolveBinary(fixture.members[0]!.relPath)).toThrow(
      /shared package identity rejected: member symlinks target different canonical package generations/,
    );
  });

  it("requires each cache symlink to end in its declared source artifact path", () => {
    const fixture = createMultiOutputFixture();
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    const firstMirror = linkClosureMember(
      binariesDir(),
      fixture.members[0]!,
      canonicalRoot,
    );
    rmSync(firstMirror);
    symlinkSync(
      writeCanonicalMember(
        canonicalRoot,
        "wrong/image.zip",
        "wrong-source-path",
      ),
      firstMirror,
    );
    for (const member of fixture.members.slice(1)) {
      linkClosureMember(binariesDir(), member, canonicalRoot);
    }

    expect(() => resolveBinary(fixture.members[0]!.relPath)).toThrow(
      /does not target its declared source artifact artifacts\/image\.zip/,
    );
  });

  it("skips mutable real-file closures because they have no shared cache identity", () => {
    const fixture = createMultiOutputFixture();
    for (const member of fixture.members) {
      writeCandidate(
        localBinariesDir(),
        member.relPath,
        new TextEncoder().encode("unidentified-local-copy"),
      );
    }
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    const fetched = fixture.members.map((member) =>
      linkClosureMember(binariesDir(), member, canonicalRoot)
    );

    expect(resolveBinary(fixture.members[0]!.relPath)).toBe(
      realpathSync(fetched[0]!),
    );
  });

  it("refuses a source-only generation copy the projection does not own", () => {
    // `local-binaries/source-only-v1` holds real files, so its identity is
    // the `.kandelo` projection authority rather than the directory shape.
    // A closure dropped in by hand is not in that authority and must not be
    // mistaken for the generation's own bytes.
    const fixture = createMultiOutputFixture();
    const sourceOnlyRoot = join(localBinariesDir(), "source-only-v1");
    for (const member of fixture.members) {
      cleanupDirs.add(join(sourceOnlyRoot, dirname(member.relPath)));
      writeCandidate(
        sourceOnlyRoot,
        member.relPath,
        new TextEncoder().encode("unowned-source-only-copy"),
      );
    }
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    const fetched = fixture.members.map((member) =>
      linkClosureMember(binariesDir(), member, canonicalRoot)
    );

    expect(resolveBinary(fixture.members[0]!.relPath)).toBe(
      realpathSync(fetched[0]!),
    );
  });

  it("does not treat mutable source-checkout wasm files as an installed package identity", () => {
    const fixture = createMultiOutputFixture();
    const installedRoot = join(findRepoRoot(), "host", "wasm");
    fixture.members.map((member) =>
      writeCandidate(
        installedRoot,
        member.relPath,
        new TextEncoder().encode("installed-package-member"),
      )
    );

    expect(() => resolveBinary(fixture.members[1]!.relPath)).toThrow(
      /mutable source-checkout wasm tree/,
    );
  });

  it("rejects mixed files and symlinks in the installed package identity", () => {
    const fixture = createMultiOutputFixture();
    const installedRoot = join(findRepoRoot(), "host", "wasm");
    writeCandidate(
      installedRoot,
      fixture.members[0]!.relPath,
      new TextEncoder().encode("installed-package-member"),
    );
    const canonicalRoot = fixtureCanonicalRoot(fixture.name);
    for (const member of fixture.members.slice(1)) {
      linkClosureMember(installedRoot, member, canonicalRoot);
    }

    expect(() => resolveBinary(fixture.members[0]!.relPath)).toThrow(
      /regular files and symlinks cannot share one package identity/,
    );
  });

  it("requires explicit set callers to request the complete package closure", () => {
    const fixture = createMultiOutputFixture();
    expect(() => tryResolveBinarySet([
      fixture.members[0]!.relPath,
      fixture.members[1]!.relPath,
    ])).toThrow(/must resolve its complete declared closure/);
  });

  it("does not let an independent batch weaken package closure identity", () => {
    const fixture = createMultiOutputFixture();
    writeCandidate(
      localBinariesDir(),
      fixture.members[0]!.relPath,
      new TextEncoder().encode("partial-local-output"),
    );

    expect(() => tryResolveBinaries([fixture.members[0]!.relPath])).toThrow(
      /Package artifact closure is incomplete/,
    );
  });

  it.each([tryResolveBinaries, resolveIndependentBinaries])("pins one generation for every independently requested package member (%#)", (resolveBatch) => {
    const fixture = createMultiOutputFixture();
    const oldCanonicalRoot = fixtureLocalCanonicalRoot(fixture.name);
    for (const member of fixture.members) {
      linkClosureMember(
        localBinariesDir(),
        member,
        oldCanonicalRoot,
        "old-generation",
      );
    }
    const requested = [
      fixture.members[2]!.relPath,
      fixture.members[0]!.relPath,
      fixture.members[2]!.relPath,
      fixture.members[1]!.relPath,
    ];
    const pinned = resolveBatch(requested);

    const newCanonicalRoot = fixtureLocalCanonicalRoot(fixture.name);
    const liveDirectory = join(
      localBinariesDir(),
      "programs",
      "wasm32",
      fixture.name,
    );
    const stagedDirectory = `${liveDirectory}.test-stage-${randomUUID()}`;
    cleanupDirs.add(stagedDirectory);
    const newTargets = new Map<string, string>();
    for (const member of fixture.members) {
      const target = writeCanonicalMember(
        newCanonicalRoot,
        member.sourceArtifact,
        "new-generation",
      );
      newTargets.set(member.relPath, target);
      const packageRelative = member.relPath.split("/").slice(3).join("/");
      const mirror = join(stagedDirectory, packageRelative);
      mkdirSync(dirname(mirror), { recursive: true });
      symlinkSync(target, mirror);
    }
    const backupDirectory = `${liveDirectory}.test-backup-${randomUUID()}`;
    cleanupDirs.add(backupDirectory);
    renameSync(liveDirectory, backupDirectory);
    renameSync(stagedDirectory, liveDirectory);

    expect(pinned).toEqual(
      requested.map((relPath) => {
        const member = fixture.members.find(
          (candidate) => candidate.relPath === relPath,
        )!;
        return join(
          oldCanonicalRoot,
          ...member.sourceArtifact.split("/"),
        );
      }),
    );
    expect(resolveBatch(requested)).toEqual(
      requested.map((relPath) => newTargets.get(relPath)!),
    );
  });

  it("keeps an absent package-owned member on the package lookup path", () => {
    const fixture = createMultiOutputFixture();
    expect(tryResolveBinary(fixture.members[0]!.relPath)).toBeNull();
    expect(() => resolveBinary(fixture.members[0]!.relPath)).toThrow(
      new RegExp(`Package artifacts not found for ${fixture.name}`),
    );
    expect(tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    )).toBeNull();
  });

  it("does not report an empty or dangling package mirror as absent", () => {
    const fixture = createMultiOutputFixture();
    const liveDirectory = join(
      localBinariesDir(),
      "programs",
      "wasm32",
      fixture.name,
    );
    mkdirSync(liveDirectory, { recursive: true });

    expect(() => tryResolveBinary(fixture.members[0]!.relPath)).toThrow(
      /Package artifact closure is incomplete/,
    );
    expect(() => tryResolveBinarySet(
      fixture.members.map((member) => member.relPath),
    )).toThrow(/Package artifact closure is incomplete/);

    rmSync(liveDirectory, { recursive: true });
    for (const member of fixture.members) {
      const mirror = candidatePath(localBinariesDir(), member.relPath);
      mkdirSync(dirname(mirror), { recursive: true });
      symlinkSync(`${mirror}.missing-target`, mirror);
    }
    expect(() => tryResolveBinary(fixture.members[0]!.relPath)).toThrow(
      /Package artifact closure is incomplete/,
    );
  });

  it("returns a complete local closure from one provenance root", () => {
    const [wasmRel, dataRel] = fixtureClosureRelPaths([
      "program.wasm",
      "runtime.dat",
    ]);
    const wasmPath = writeCandidate(
      localBinariesDir(),
      wasmRel,
      executableWasmWithAbi(ABI_VERSION),
    );
    const dataPath = writeCandidate(
      localBinariesDir(),
      dataRel,
      new TextEncoder().encode("local-runtime"),
    );
    writeCandidate(
      binariesDir(),
      wasmRel,
      executableWasmWithAbi(ABI_VERSION),
    );
    writeCandidate(
      binariesDir(),
      dataRel,
      new TextEncoder().encode("fetched-runtime"),
    );

    expect(tryResolveBinarySet([wasmRel, dataRel])).toEqual([wasmPath, dataPath]);
  });

  it("falls back wholesale from a partial local closure to complete fetched bytes", () => {
    const [wasmRel, dataRel] = fixtureClosureRelPaths([
      "program.wasm",
      "runtime.dat",
    ]);
    writeCandidate(
      localBinariesDir(),
      wasmRel,
      executableWasmWithAbi(ABI_VERSION),
    );
    const fetchedWasm = writeCandidate(
      binariesDir(),
      wasmRel,
      executableWasmWithAbi(ABI_VERSION),
    );
    const fetchedData = writeCandidate(
      binariesDir(),
      dataRel,
      new TextEncoder().encode("fetched-runtime"),
    );

    expect(tryResolveBinarySet([wasmRel, dataRel])).toEqual([
      fetchedWasm,
      fetchedData,
    ]);
  });

  it("rejects complementary partial tiers instead of mixing a closure", () => {
    const [wasmRel, dataRel] = fixtureClosureRelPaths([
      "program.wasm",
      "runtime.dat",
    ]);
    writeCandidate(
      localBinariesDir(),
      wasmRel,
      executableWasmWithAbi(ABI_VERSION),
    );
    writeCandidate(
      binariesDir(),
      dataRel,
      new TextEncoder().encode("fetched-runtime"),
    );

    expect(() => tryResolveBinarySet([wasmRel, dataRel])).toThrow(
      /no single provenance tier.*tiers will not be mixed/s,
    );
  });

  it("falls back wholesale when a local closure member fails artifact policy", () => {
    const [wasmRel, dataRel] = fixtureClosureRelPaths([
      "program.wasm",
      "runtime.dat",
    ]);
    writeCandidate(
      localBinariesDir(),
      wasmRel,
      executableWasmWithAbi(ABI_VERSION - 1),
    );
    writeCandidate(
      localBinariesDir(),
      dataRel,
      new TextEncoder().encode("local-runtime"),
    );
    const fetchedWasm = writeCandidate(
      binariesDir(),
      wasmRel,
      executableWasmWithAbi(ABI_VERSION),
    );
    const fetchedData = writeCandidate(
      binariesDir(),
      dataRel,
      new TextEncoder().encode("fetched-runtime"),
    );

    expect(tryResolveBinarySet([wasmRel, dataRel])).toEqual([
      fetchedWasm,
      fetchedData,
    ]);
  });

  it("returns null only when no closure member exists in any tier", () => {
    const relPaths = fixtureClosureRelPaths(["program.wasm", "runtime.dat"]);
    expect(tryResolveBinarySet(relPaths)).toBeNull();
  });
});
