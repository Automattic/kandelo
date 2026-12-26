/**
 * The TypeScript client of `xtask resolve-artifacts`. The rules it asks about
 * are tested in crates/artifact-resolver.
 */
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, mkdtempSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  BinaryNotFoundError,
  binariesDir,
  createSourceOnlyBinarySnapshotSession,
  findRepoRoot,
  localBinariesDir,
  resolveBinaries,
  resolveBinary,
  resolveIndependentBinaries,
  resolveLazyAssetPaths,
  resolveProgramOriginalWasmArtifact,
  snapshotSourceOnlyBinary,
  tryResolveBinaries,
  tryResolveBinary,
  tryResolveBinarySet,
} from "../src/binary-resolver";

let repo: string;

beforeEach(() => {
  repo = realpathSync(mkdtempSync(join(tmpdir(), "kandelo-resolver-client-")));
  writeFileSync(join(repo, "Cargo.toml"), "[workspace]\n");
  writeFileSync(join(repo, "package.json"), '{"name":"kandelo"}');
  vi.stubEnv("WASM_POSIX_BINARY_RESOLVER_REPO_ROOT", repo);
  vi.stubEnv("WASM_POSIX_RESOLUTION_POLICY", undefined);
  vi.stubEnv("WASM_POSIX_DEPS_REGISTRY", undefined);
});

afterEach(() => {
  vi.unstubAllEnvs();
  rmSync(repo, { recursive: true, force: true });
});

function write(path: string, bytes: string): string {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, bytes);
  chmodSync(path, 0o644);
  return path;
}

describe("answers", () => {
  it("tells a missing file from a refused one", () => {
    const data = write(join(localBinariesDir(), "data.bin"), "data");
    write(join(binariesDir(), "broken.wasm"), "not a module");

    expect(resolveBinary("data.bin")).toBe(data);
    expect(tryResolveBinary("none.bin")).toBeNull();
    expect(() => resolveBinary("none.bin")).toThrow(BinaryNotFoundError);
    expect(() => tryResolveBinary("broken.wasm")).toThrow(/rejected by artifact policy/);
    expect(() => tryResolveBinary("../data.bin")).toThrow(/portable relative path/);

    const [found, missing, refused] = resolveIndependentBinaries(["data.bin", "none.bin", "broken.wasm"]);
    expect([found, missing]).toEqual([data, null]);
    expect(refused).toBeInstanceOf(Error);
    expect(tryResolveBinaries(["none.bin", "data.bin"])).toEqual([null, data]);
    expect(() => tryResolveBinaries(["data.bin", "broken.wasm"])).toThrow(/rejected/);
    expect(() => resolveBinaries(["data.bin", "none.bin"])).toThrow(BinaryNotFoundError);
    expect(resolveBinaries([])).toEqual([]);
  });

  it("returns a set whole or not at all", () => {
    expect(tryResolveBinarySet(["a.bin", "b.bin"])).toBeNull();
    const a = write(join(localBinariesDir(), "a.bin"), "a");
    expect(() => tryResolveBinarySet(["a.bin", "b.bin"])).toThrow(/missing b\.bin/);
    const b = write(join(localBinariesDir(), "b.bin"), "b");
    expect(tryResolveBinarySet(["b.bin", "a.bin"])).toEqual([b, a]);
  });

  it("answers each lazy address separately", () => {
    const data = write(join(localBinariesDir(), "data.bin"), "data");
    write(join(localBinariesDir(), "broken.wasm"), "not a module");
    const answers = resolveLazyAssetPaths(["binaries/data.bin", "binaries/broken.wasm", "assets/x"]);
    expect(answers.get("binaries/data.bin")).toEqual({ path: data });
    expect(answers.get("binaries/broken.wasm")).toMatchObject({ error: expect.any(Error) });
    expect(answers.get("assets/x")).toEqual({ path: join(repo, "assets/x") });
  });

  it("finds no original for a file outside every package", () => {
    const data = write(join(localBinariesDir(), "data.bin"), "data");
    expect(resolveProgramOriginalWasmArtifact("data.bin", "package", data)).toBeNull();
    expect(() => resolveProgramOriginalWasmArtifact("data.bin", "package", `${data}.none`)).toThrow(/No such file/);
  });

  it("reports an xtask that fails", () => {
    vi.stubEnv("WASM_POSIX_XTASK_BIN", join(repo, "no-xtask"));
    expect(() => resolveBinary("data.bin")).toThrow(/ENOENT/);
    const failing = write(join(repo, "xtask"), "#!/bin/sh\necho cannot >&2\nexit 3\n");
    chmodSync(failing, 0o755);
    vi.stubEnv("WASM_POSIX_XTASK_BIN", failing);
    expect(() => resolveBinary("data.bin")).toThrow(/exited with 3: cannot/);
  });
});

describe("source-only snapshots", () => {
  const receiptPath = ".kandelo/source-only-program-projection-v1.json";

  /** Write the tree with one file, as a build does: the receipt last. */
  function build(bytes: string): void {
    const root = join(localBinariesDir(), "source-only-v1");
    write(join(root, "boot.bin"), bytes);
    const staged = write(join(root, `${receiptPath}.new`), JSON.stringify({
      format: "kandelo-source-only-program-projection-v1",
      projection: { format: "kandelo-program-packages-v2", identities: {}, packages: {} },
      graphAuthoritySha256: "a".repeat(64),
      nodes: [{
        node: { kind: "package", name: "kernel", targetArch: "wasm32" },
        manifestSha256: "b".repeat(64),
        cacheKeySha256: "c".repeat(64),
        cacheReceiptSha256: "d".repeat(64),
        members: [{
          sourceArtifact: "boot.bin",
          mirrorPath: "boot.bin",
          mode: 0o644,
          size: bytes.length,
          sha256: createHash("sha256").update(bytes).digest("hex"),
        }],
      }],
    }));
    renameSync(staged, join(root, receiptPath));
    vi.stubEnv("WASM_POSIX_RESOLUTION_POLICY", "source-only-v1");
    vi.stubEnv("WASM_POSIX_SOURCE_ONLY_BINARY_ROOT", root);
  }

  it("need the source-only policy and its root", () => {
    expect(() => createSourceOnlyBinarySnapshotSession()).toThrow(/source-only-v1/);
    vi.stubEnv("WASM_POSIX_RESOLUTION_POLICY", "source-only-v1");
    vi.stubEnv("WASM_POSIX_SOURCE_ONLY_BINARY_ROOT", undefined);
    expect(() => createSourceOnlyBinarySnapshotSession()).toThrow(/requires/);
  });

  it("carry checked bytes within the caller's limit", () => {
    build("first");
    const session = createSourceOnlyBinarySnapshotSession();
    const [boot, none, again] = session.snapshots(["boot.bin", "none.bin", "boot.bin"], 5);
    expect(boot).toMatchObject({ relPath: "boot.bin", bytes: Buffer.from("first") });
    expect(none).toBeNull();
    expect(again).toBe(boot);
    expect(() => session.snapshots(["boot.bin"], 4)).toThrow(/exceeds the 4-byte limit/);
    expect(snapshotSourceOnlyBinary("boot.bin").sha256).toBe(boot!.sha256);
    expect(() => snapshotSourceOnlyBinary("none.bin")).toThrow(BinaryNotFoundError);

    write(join(localBinariesDir(), "source-only-v1/boot.bin"), "other");
    expect(() => session.snapshots(["boot.bin"], 5)).toThrow(/sha256/);
  });

  // The dev server keeps one session while builds replace the tree.
  it("follow a build that replaces the receipt", () => {
    build("first");
    const session = createSourceOnlyBinarySnapshotSession();
    const before = session.authority!();
    expect(session.authority!()).toBe(before);
    build("second build");
    expect(session.authority!()).not.toBe(before);
    expect(session.snapshots(["boot.bin"], 100)[0]!.bytes.toString()).toBe("second build");
  });
});

it("does not take an unrelated workspace around an installed package for Kandelo", () => {
  const installed = join(repo, "node_modules/host-package/dist");
  mkdirSync(installed, { recursive: true });
  expect(findRepoRoot(installed)).toBe(repo);
  writeFileSync(join(repo, "package.json"), '{"name":"consumer"}');
  expect(() => findRepoRoot(installed)).toThrow(/Could not find repo root/);
});
