import { execFileSync, spawnSync, type SpawnSyncReturns } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
// Read through the module that writes the image: it is the reader that sees
// the deferred files an image describes in its in-body `SDEF` section.
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import {
  EXPERIMENTAL_TERMINAL_SESSION_PATH,
  parseExperimentalTerminalSession,
} from "../../web-libs/kandelo-session/src/experimental-terminal-session";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const resolveSources = join(repoRoot, "scripts", "resolve-rootfs-package-sources.mjs");
const scratchRoots: string[] = [];

let preparedXtask: string | undefined;
/** The xtask build-rootfs.sh would run: the prepared one, or this checkout's. */
function xtask(): string {
  if (process.env.WASM_POSIX_XTASK_BIN) return process.env.WASM_POSIX_XTASK_BIN;
  if (preparedXtask === undefined) {
    const host = execFileSync("rustc", ["-vV"], { encoding: "utf8" })
      .split("\n").find((line) => line.startsWith("host: "))!.slice(6).trim();
    execFileSync("cargo", ["build", "--quiet", "-p", "xtask", "--target", host], {
      cwd: repoRoot, stdio: "inherit", timeout: 600_000,
    });
    preparedXtask = join(repoRoot, "target", host, "debug", "xtask");
  }
  return preparedXtask;
}

beforeAll(() => { xtask(); }, 600_000);

function makeScratch(): string {
  const target = join(repoRoot, "target");
  mkdirSync(target, { recursive: true });
  const scratch = mkdtempSync(join(target, "manifest-provenance-"));
  scratchRoots.push(scratch);
  return scratch;
}

function writeArtifact(root: string, rel: string, bytes: string | Uint8Array): string {
  const path = join(root, rel);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, bytes);
  return path;
}

/** One package output line, lazy unless `eager`. */
function outputLine(path: string, binaryRel: string, options: { package?: string; mode?: string; eager?: boolean } = {}): string {
  const lazy = options.eager ? "" : ` lazy_url=binaries/${binaryRel}`;
  return `${path} f ${options.mode ?? "0755"} artifact=${binaryRel} package=${options.package ?? "fixture"}${lazy}`;
}

interface FragmentRequest {
  packages: string;
  out: string;
  binariesDir?: string;
  stage?: string;
  originalInputs?: string;
  defaultInstall?: string;
  env?: NodeJS.ProcessEnv;
}

/**
 * Write a package fragment the way scripts/build-rootfs.sh does: staged
 * dependency outputs go straight to `prepare-rootfs --stage`; everything else
 * asks the resolver script for each output's file, then `prepare-rootfs
 * --sources`.
 */
function prepareFragment(request: FragmentRequest): SpawnSyncReturns<string> {
  const env = { ...process.env, ...request.env };
  const run = (command: string, args: string[]) =>
    spawnSync(command, args, { cwd: repoRoot, encoding: "utf8", env });
  const install = request.defaultInstall ? ["--default-install", request.defaultInstall] : [];
  if (request.stage) {
    const originals = request.originalInputs ? ["--original-inputs", request.originalInputs] : [];
    return run(xtask(), ["vfs-image", "prepare-rootfs", request.packages, request.out,
      "--stage", request.stage, ...originals, ...install]);
  }
  const sources = `${request.out}.sources.json`;
  const found = `${request.out}.original-inputs.json`;
  const resolveArgs = ["--xtask", xtask(), "--packages", request.packages, "--out", sources];
  if (request.binariesDir) resolveArgs.push("--binaries-dir", request.binariesDir);
  if (!request.originalInputs) resolveArgs.push("--original-inputs-out", found);
  const resolved = run(process.execPath, [resolveSources, ...resolveArgs]);
  if (resolved.status !== 0) return resolved;
  return run(xtask(), ["vfs-image", "prepare-rootfs", request.packages, request.out,
    "--sources", sources, "--original-inputs", request.originalInputs ?? found, ...install]);
}

function makeRootfsBuildFixture() {
  const scratch = makeScratch();
  const selectedRoot = join(scratch, "selected-binaries");
  const binaryRel = "programs/wasm32/fixture.wasm";
  const binary = writeArtifact(selectedRoot, binaryRel, "fixture-bytes");
  const packages = join(scratch, "packages.kandelo-manifest");
  writeFileSync(packages, `${outputLine("/usr/bin/fixture", binaryRel)}\n`);
  return {
    scratch,
    binary,
    binaryRel,
    commonEnv: {
      ...process.env,
      ROOTFS_PACKAGES_CONFIG: packages,
      ROOTFS_BINARIES_DIR: selectedRoot,
      ROOTFS_SKIP_PACKAGE_RESOLVE: "1",
      ROOTFS_SEALED_BUILD: "1",
    },
  };
}

function makeOriginalRootfsFixture() {
  const scratch = makeScratch();
  const selectedRoot = join(scratch, "selected-binaries");
  const original = Buffer.from("\0asm\x01\0\0\0");
  const digest = sha256(original);
  const name = Buffer.from("kandelo.original-program");
  const reference = Buffer.alloc(44);
  reference.writeUInt32LE(1);
  reference.writeBigUInt64LE(BigInt(original.length), 4);
  Buffer.from(digest, "hex").copy(reference, 12);
  const program = Buffer.concat([original, Buffer.from([0, 1 + name.length + reference.length, name.length]), name, reference]);
  const binaryRel = "programs/wasm32/fixture.wasm";
  const executable = join(realpathSync(scratch), "selected-binaries", binaryRel);
  mkdirSync(dirname(executable), { recursive: true });
  writeFileSync(executable, program);
  const originalFile = join(realpathSync(scratch), "original.wasm");
  writeFileSync(originalFile, original, { mode: 0o444 });
  const originalRel = `programs/wasm32/.originals/fixture/${"a".repeat(64)}/originals/fixture.wasm`;
  const metadata = { schema: 1, kind: "kandelo-dependency-original-inputs", consumerPackage: "rootfs", inputs: [{
    packageName: "fixture", resolverPath: binaryRel, executablePath: executable,
    executableSize: program.length, executableSha256: sha256(program), original: {
      packageName: "fixture", path: originalFile, relPath: originalRel, sourceArtifact: "originals/fixture.wasm",
      cacheKey: "a".repeat(64), mode: 0o444, size: original.length, sha256: digest,
    },
  }] };
  const inputs = join(scratch, "inputs.json");
  const saveInputs = () => writeFileSync(inputs, JSON.stringify(metadata));
  saveInputs();
  const packages = join(scratch, "packages.kandelo-manifest");
  writeFileSync(packages, `${outputLine("/usr/bin/fixture", binaryRel)}\n`);
  const out = join(scratch, "original.kandelo-manifest");
  const env = { WASM_POSIX_DEP_NAME: "rootfs", WASM_POSIX_DEPS_REGISTRY: join(scratch, "absent-registry") };
  const request: FragmentRequest = { packages, out, binariesDir: selectedRoot, originalInputs: inputs, env };
  return { scratch, selectedRoot, original, program, executable, originalFile, originalRel, digest, metadata,
    inputs, saveInputs, packages, out, request, env };
}

afterEach(() => {
  for (const root of scratchRoots.splice(0))
    rmSync(root, { recursive: true, force: true });
});

describe("rootfs retained original programs", () => {
  it.each(["lazy", "eager"])("delivers a readonly lazy original for an %s program", (install) => {
    const value = makeOriginalRootfsFixture();
    const result = prepareFragment({ ...value.request, defaultInstall: install });
    expect(result.status, result.stderr).toBe(0);
    const manifest = readFileSync(value.out, "utf8");
    expect(manifest).toContain(`/usr/lib/kandelo/originals/${value.digest}.wasm f 0444 0 0 lazy_url=kandelo-lazy:${value.originalRel} lazy_size=8 lazy_sha256=${value.digest}`);
    expect(manifest).not.toContain(`src=${value.originalFile}`);
    if (install === "lazy") expect(manifest).toContain(`lazy_sha256=${sha256(value.program)}`);
    else expect(manifest).toContain(`src=${value.executable}`);
  }, 30_000);

  it.each(["prepared", "original", "stripped-reference", "owner"])("refuses changed %s before publishing the manifest", (mutation) => {
    const value = makeOriginalRootfsFixture();
    if (mutation === "prepared") writeFileSync(value.executable, Buffer.concat([value.program, Buffer.from([0])]));
    if (mutation === "original") {
      chmodSync(value.originalFile, 0o644);
      writeFileSync(value.originalFile, Buffer.alloc(value.original.length));
      chmodSync(value.originalFile, 0o444);
    }
    if (mutation === "stripped-reference") {
      writeFileSync(value.executable, value.original);
      value.metadata.inputs[0]!.executableSize = value.original.length;
      value.metadata.inputs[0]!.executableSha256 = value.digest;
      value.saveInputs();
    }
    if (mutation === "owner") { value.metadata.consumerPackage = "another-image"; value.saveInputs(); }
    const result = prepareFragment(value.request);
    expect(result.status, result.stderr).toBe(1);
    expect(existsSync(value.out)).toBe(false);
    expect(readFileSync(value.originalFile)).toEqual(mutation === "original" ? Buffer.alloc(value.original.length) : value.original);
  }, 30_000);

  it("deduplicates originals across executable aliases", () => {
    const value = makeOriginalRootfsFixture();
    writeFileSync(value.packages, `${readFileSync(value.packages, "utf8")}${outputLine("/bin/fixture", "programs/wasm32/fixture.wasm")}\n`);
    const result = prepareFragment(value.request);
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(value.out, "utf8").split("\n").filter(line => line.startsWith("/usr/lib/kandelo/originals/"))).toHaveLength(1);
  }, 30_000);

  it("keeps unrelated non-Wasm data when dependency original bindings are present", () => {
    const value = makeOriginalRootfsFixture();
    const data = writeArtifact(value.selectedRoot, "programs/wasm32/runtime.dat", "runtime data");
    writeFileSync(value.packages, `${readFileSync(value.packages, "utf8")}${outputLine("/usr/share/runtime.dat", "programs/wasm32/runtime.dat", { mode: "0644", eager: true })}\n`);
    const result = prepareFragment(value.request);
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(value.out, "utf8")).toContain(`/usr/share/runtime.dat f 0644 0 0 src=${realpathSync(data)}`);
  }, 30_000);

  it("does not treat a stripped declared program as data based on its filename", () => {
    const value = makeOriginalRootfsFixture();
    const binaryRel = "programs/wasm32/program.dat";
    const executable = join(dirname(value.executable), "program.dat");
    writeFileSync(executable, value.original);
    writeFileSync(value.packages, readFileSync(value.packages, "utf8").replaceAll("programs/wasm32/fixture.wasm", binaryRel));
    Object.assign(value.metadata.inputs[0]!, { resolverPath: binaryRel, executablePath: executable,
      executableSize: value.original.length, executableSha256: value.digest });
    value.saveInputs();
    const result = prepareFragment(value.request);
    expect(result.status, result.stderr).toBe(1);
    expect(result.stderr).toContain("ENOEXEC");
    expect(existsSync(value.out)).toBe(false);
  }, 30_000);

  it("carries exact dependency bindings through private resolver staging", () => {
    const value = makeOriginalRootfsFixture();
    const stage = join(realpathSync(value.scratch), "staged");
    const result = prepareFragment({ ...value.request, binariesDir: undefined, stage,
      env: { ...value.env, WASM_POSIX_DEP_FIXTURE_DIR: dirname(value.executable) } });
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(join(stage, "programs/wasm32/fixture.wasm"))).toEqual(value.program);
    expect(readFileSync(value.out, "utf8")).toContain(`lazy_url=kandelo-lazy:${value.originalRel}`);
  }, 30_000);

  it.each([false, true])("consults explicit selected-tree declarations without a metadata map (stripped=%s)", (stripped) => {
    const value = makeOriginalRootfsFixture();
    const key = "a".repeat(64);
    const manifestSha256 = "b".repeat(64);
    const program = stripped ? value.original : value.program;
    writeFileSync(value.executable, program, { mode: 0o755 });
    chmodSync(value.executable, 0o755);
    const rawPath = join(value.selectedRoot, value.originalRel);
    mkdirSync(dirname(rawPath), { recursive: true });
    writeFileSync(rawPath, value.original, { mode: 0o444 });
    const authority = {
      format: "kandelo-source-only-program-projection-v1", graphAuthoritySha256: "c".repeat(64),
      projection: { format: "kandelo-program-packages-v2", identities: {
        fixture: { manifestSha256, cacheKeys: { wasm32: key, wasm64: "e".repeat(64) } },
      }, packages: { fixture: { manifestSha256, arches: ["wasm32"], cacheKeys: { wasm32: key },
        dependencyClosures: { wasm32: [] }, members: [{ kind: "output", sourceArtifact: "fixture.wasm",
          mirrorPath: "fixture.wasm", outputName: "fixture", forkInstrumentation: "disabled", originalWasm: "originals/fixture.wasm" }],
      } } },
      nodes: [{ node: { kind: "package", name: "fixture", targetArch: "wasm32" }, manifestSha256,
        cacheKeySha256: key, cacheReceiptSha256: "d".repeat(64), members: [
          { sourceArtifact: "originals/fixture.wasm", mirrorPath: value.originalRel, mode: 0o444,
            size: value.original.length, sha256: value.digest },
          { sourceArtifact: "fixture.wasm", mirrorPath: "programs/wasm32/fixture.wasm", mode: 0o755,
            size: program.length, sha256: sha256(program) },
        ] }],
    };
    const metadataRoot = join(value.selectedRoot, ".kandelo");
    mkdirSync(metadataRoot);
    writeFileSync(join(metadataRoot, "source-only-program-projection-v1.json"), JSON.stringify(authority));
    const result = prepareFragment({ ...value.request, originalInputs: undefined });
    expect(result.status, result.stderr).toBe(stripped ? 1 : 0);
    if (stripped) {
      expect(result.stderr).toContain("ENOEXEC");
      expect(existsSync(value.out)).toBe(false);
    } else expect(readFileSync(value.out, "utf8")).toContain(`lazy_url=kandelo-lazy:${value.originalRel}`);
  }, 30_000);
});

describe("rootfs package fragment artifact provenance", () => {
  it("keeps login eager while sudo implementations remain lazy", () => {
    const report = JSON.parse(execFileSync(xtask(), ["vfs-image", "entries",
      join(repoRoot, "images/rootfs/packages.kandelo-manifest"), "--json"], { cwd: repoRoot, encoding: "utf8" }));
    const nodes = report.entries.filter((entry: { kind: string }) => entry.kind === "node");
    const login = nodes.find((entry: { path: string }) => entry.path === "/bin/login");
    expect(login).toMatchObject({ package: "login", mode: 0o4755 });
    expect(login?.lazyUrl).toBeUndefined();
    for (const path of ["/usr/bin/sudo", "/usr/bin/sudo-lite"]) {
      expect(nodes.find((entry: { path: string }) => entry.path === path)).toMatchObject({
        mode: 0o4755, lazyUrl: expect.stringMatching(/^binaries\//),
      });
    }
  });

  it("owns the experimental auto-login policy in the rootfs image", () => {
    const configPath = join(
      repoRoot,
      "images",
      "rootfs",
      EXPERIMENTAL_TERMINAL_SESSION_PATH.slice(1),
    );
    const config = parseExperimentalTerminalSession(
      readFileSync(configPath, "utf8"),
    );

    // The machine boots its own init, which starts the system log daemon and
    // then execs the login shell. Naming the init here rather than /bin/login
    // is what makes logging start with the machine: the browser reads this
    // file out of the image to decide what to boot, so a boot program changed
    // anywhere else has no effect at all.
    expect(config.initial).toEqual({
      path: "/bin/sh",
      argv: ["sh", "/sbin/kandelo-shell-init"],
      uid: 0,
      gid: 0,
    });
    // Leaving the shell re-enters a login session without re-running the
    // init: the daemon is already up, and starting a second one would steal
    // /dev/log from the first.
    expect(config.afterExit).toEqual({
      path: "/bin/login",
      argv: ["login", "-p"],
      uid: 0,
      gid: 0,
    });
    expect(readFileSync(join(repoRoot, "rootfs.kandelo-manifest"), "utf8")).toContain(
      `${EXPERIMENTAL_TERMINAL_SESSION_PATH} f 0644 0 0`,
    );
  });

  it.each([
    ["output", "resolver output root"],
    ["work", "resolver work root"],
  ] as const)(
    "rejects a resolver %s root in the checkout before mutating it",
    (repoRootKind, errorLabel) => {
      const checkoutRoot = makeScratch();
      const externalRoot = mkdtempSync(
        join(tmpdir(), "kandelo-rootfs-wrapper-"),
      );
      scratchRoots.push(externalRoot);
      const repoBound = join(checkoutRoot, repoRootKind);
      const external = join(externalRoot, "resolver-root");
      mkdirSync(repoBound);
      mkdirSync(external);
      writeFileSync(join(repoBound, "sentinel"), "unchanged");
      const before = readdirSync(repoBound);
      const outRoot = repoRootKind === "output" ? repoBound : external;
      const workRoot = repoRootKind === "work" ? repoBound : external;

      const result = spawnSync(
        "bash",
        [join(repoRoot, "packages/registry/rootfs/build-rootfs-package.sh")],
        {
          cwd: repoRoot,
          encoding: "utf8",
          env: {
            ...process.env,
            WASM_POSIX_DEP_OUT_DIR: outRoot,
            WASM_POSIX_DEP_WORK_DIR: workRoot,
          },
        },
      );

      expect(result.status).toBe(2);
      expect(result.stderr).toContain(
        `${errorLabel} must be outside the source checkout`,
      );
      expect(readdirSync(repoBound)).toEqual(before);
      expect(readFileSync(join(repoBound, "sentinel"), "utf8")).toBe(
        "unchanged",
      );
    },
  );

  it("builds rootfs under the checkout's isolated SourceOnly cache", () => {
    const scratch = join(repoRoot, ".scratch");
    mkdirSync(scratch, { recursive: true });
    const cacheBase = mkdtempSync(join(scratch, "rootfs-local-cache-"));
    scratchRoots.push(cacheBase);
    const compiled = join(cacheBase, "source-only-v1", "compiled");
    const output = join(compiled, "output");
    const work = join(compiled, "work");
    for (const directory of [output, work]) mkdirSync(directory, { recursive: true });
    const fixture = makeRootfsBuildFixture();
    const dependency = join(fixture.scratch, "dependency");
    writeArtifact(dependency, "fixture.wasm", "fixture-bytes");
    const wrapper = join(repoRoot, "packages/registry/rootfs/build-rootfs-package.sh");
    const env = { ...fixture.commonEnv,
      WASM_POSIX_XTASK_BIN: xtask(),
      WASM_POSIX_RESOLUTION_POLICY: "source-only-v1",
      WASM_POSIX_SOURCE_ONLY_CACHE_ROOT: cacheBase,
      WASM_POSIX_BINARY_CACHE_ROOT: compiled,
      WASM_POSIX_DEP_FIXTURE_DIR: dependency,
      WASM_POSIX_DEP_OUT_DIR: output,
      WASM_POSIX_DEP_WORK_DIR: work,
    };
    const outsideCache = join(cacheBase, "outside-compiled-cache");
    mkdirSync(outsideCache);
    const rejected = spawnSync("bash", [wrapper], {
      cwd: repoRoot, encoding: "utf8", env: { ...env, WASM_POSIX_DEP_WORK_DIR: outsideCache },
    });
    expect(rejected.status).toBe(2);
    expect(readdirSync(output)).toEqual([]);
    expect(readdirSync(outsideCache)).toEqual([]);
    const aliasedCache = join(cacheBase, "shadow");
    mkdirSync(join(aliasedCache, "source-only-v1"), { recursive: true });
    symlinkSync(compiled, join(aliasedCache, "source-only-v1", "compiled"));
    const linked = spawnSync("bash", [wrapper], {
      cwd: repoRoot, encoding: "utf8", env: { ...env,
        WASM_POSIX_SOURCE_ONLY_CACHE_ROOT: aliasedCache,
        WASM_POSIX_BINARY_CACHE_ROOT: join(aliasedCache, "source-only-v1", "compiled"),
      },
    });
    expect(linked.status).toBe(2);
    expect(readdirSync(output)).toEqual([]);

    const result = spawnSync("bash", [wrapper], { cwd: repoRoot, encoding: "utf8", env });
    expect(result.status, result.stderr).toBe(0);
    expect(result.stdout).toContain("Assembling rootfs with xtask vfs-image build");
    expect(deferredInImage(join(output, "rootfs.kandelo-disk"), "/usr/bin/fixture")).toBe(true);
    expect(readFileSync(join(work, "rootfs-packages.kandelo-manifest"), "utf8")).toContain("/usr/bin/fixture");
  }, 60_000);

  it("uses only the explicitly selected artifact tree", () => {
    const scratch = makeScratch();
    const unique = `manifest-provenance-${process.pid}-${Date.now()}`;
    const lazyRel = `programs/wasm32/${unique}/lazy.wasm`;
    const eagerRel = `programs/wasm32/${unique}/eager.dat`;
    const localRoot = join(repoRoot, "local-binaries");
    scratchRoots.push(join(localRoot, "programs", "wasm32", unique));
    const selectedRoot = join(scratch, "selected-binaries");
    writeArtifact(localRoot, lazyRel, "local-override");
    writeArtifact(localRoot, eagerRel, "local-eager-override");
    writeArtifact(selectedRoot, lazyRel, "good");
    const selectedEager = writeArtifact(selectedRoot, eagerRel, "canonical");
    const packages = join(scratch, "packages.kandelo-manifest");
    writeFileSync(packages, [
      outputLine("/usr/bin/fixture", lazyRel),
      outputLine("/usr/share/fixture.dat", eagerRel, { mode: "0644", eager: true }),
      "",
    ].join("\n"));
    const out = join(scratch, "selected.kandelo-manifest");

    const result = prepareFragment({ packages, out, binariesDir: relative(repoRoot, selectedRoot) });

    expect(result.status, result.stderr).toBe(0);
    const manifest = readFileSync(out, "utf8");
    expect(manifest).toContain(`lazy_url=binaries/${lazyRel} lazy_size=4`);
    expect(manifest).toContain(`src=${realpathSync(selectedEager)}`);
    expect(manifest).not.toContain("local-binaries");
  });

  it("makes lazy outputs eager only when the build asks for it", () => {
    const scratch = makeScratch();
    const selectedRoot = join(scratch, "selected-binaries");
    const lazyRel = "programs/wasm32/lazy.wasm";
    const eagerRel = "programs/wasm32/eager.wasm";
    const lazy = writeArtifact(selectedRoot, lazyRel, "lazy-bytes");
    const eager = writeArtifact(selectedRoot, eagerRel, "eager-bytes");
    const packages = join(scratch, "packages.kandelo-manifest");
    writeFileSync(packages, [
      outputLine("/usr/bin/lazy", lazyRel),
      outputLine("/usr/bin/eager", eagerRel, { eager: true }),
      "",
    ].join("\n"));

    const defaults = prepareFragment({ packages, out: join(scratch, "default.kandelo-manifest"), binariesDir: selectedRoot });
    expect(defaults.status, defaults.stderr).toBe(0);
    const defaultManifest = readFileSync(join(scratch, "default.kandelo-manifest"), "utf8");
    expect(defaultManifest).toContain(`/usr/bin/lazy f 0755 0 0 lazy_url=binaries/${lazyRel} lazy_size=10`);
    expect(defaultManifest).toContain(`/usr/bin/eager f 0755 0 0 src=${realpathSync(eager)}`);

    const all = prepareFragment({ packages, out: join(scratch, "eager.kandelo-manifest"), binariesDir: selectedRoot,
      defaultInstall: "eager" });
    expect(all.status, all.stderr).toBe(0);
    const eagerManifest = readFileSync(join(scratch, "eager.kandelo-manifest"), "utf8");
    expect(eagerManifest).toContain(`/usr/bin/lazy f 0755 0 0 src=${realpathSync(lazy)}`);
    expect(eagerManifest).not.toContain("lazy_url=");
  });

  it("rejects an unsupported default install mode before writing output", () => {
    const scratch = makeScratch();
    const packages = join(scratch, "packages.kandelo-manifest");
    writeFileSync(packages, "");
    const out = join(scratch, "invalid-default.kandelo-manifest");

    const result = prepareFragment({ packages, out, binariesDir: scratch, defaultInstall: "sometimes" });

    expect(result.status).toBe(1);
    expect(result.stderr).toContain("--default-install must be lazy or eager");
    expect(existsSync(out)).toBe(false);
  });

  it("rejects an invalid build argument before package generation", () => {
    const result = spawnSync(
      "bash",
      [
        join(repoRoot, "scripts/build-rootfs.sh"),
        "--default-install",
        "sometimes",
      ],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...process.env,
          ROOTFS_SEALED_BUILD: "1",
          ROOTFS_SKIP_PACKAGE_RESOLVE: "1",
        },
      },
    );

    expect(result.status).toBe(2);
    expect(result.stderr).toContain(
      'build-rootfs: --default-install must be either "lazy" or "eager"',
    );
    expect(result.stdout).not.toContain("Generating rootfs package manifest");
  });

  it("refuses a TOML package config, naming the manifest format", () => {
    const scratch = makeScratch();
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(packages, 'default_install = "eager"\n');
    const result = spawnSync("bash", [join(repoRoot, "scripts/build-rootfs.sh")], {
      cwd: repoRoot, encoding: "utf8", env: { ...process.env,
        ROOTFS_PACKAGES_CONFIG: packages, ROOTFS_SEALED_BUILD: "1", ROOTFS_SKIP_PACKAGE_RESOLVE: "1" },
    });
    expect(result.status).toBe(2);
    expect(result.stderr).toContain("the package list is a .kandelo-manifest fragment");
  });

  it("does not fall back to a local override when the selected tree is missing an output", () => {
    const scratch = makeScratch();
    const unique = `manifest-provenance-${process.pid}-${Date.now()}`;
    const binaryRel = `programs/wasm32/${unique}/fixture.wasm`;
    const localRoot = join(repoRoot, "local-binaries");
    scratchRoots.push(join(localRoot, "programs", "wasm32", unique));
    writeArtifact(localRoot, binaryRel, "override");
    const selectedRoot = join(scratch, "selected-binaries");
    mkdirSync(selectedRoot, { recursive: true });
    const packages = join(scratch, "packages.kandelo-manifest");
    writeFileSync(packages, `${outputLine("/usr/bin/fixture", binaryRel)}\n`);

    const result = prepareFragment({ packages, out: join(scratch, "missing.kandelo-manifest"),
      binariesDir: relative(repoRoot, selectedRoot) });

    expect(result.status).toBe(1);
    expect(result.stderr).toContain("checked selected artifact tree");
    expect(result.stderr).not.toContain("local-binaries");
  });

  it.each([
    ["parent traversal", "../outside.wasm"],
    ["embedded parent traversal", "programs/wasm32/../outside.wasm"],
    ["dot component", "programs/./fixture.wasm"],
    ["empty component", "programs//fixture.wasm"],
    ["absolute path", "/programs/fixture.wasm"],
    ["drive path", "C:/programs/fixture.wasm"],
    ["backslash", "programs\\fixture.wasm"],
    ["control character", "programs/fixture\x01.wasm"],
    ["non-NFC Unicode", "programs/cafe\u0301.wasm"],
  ])("rejects a noncanonical %s package output path", (_case, binaryRel) => {
    const scratch = makeScratch();
    const selectedRoot = join(scratch, "selected-binaries");
    mkdirSync(selectedRoot, { recursive: true });
    const packages = join(scratch, "packages.kandelo-manifest");
    writeFileSync(packages, `/usr/bin/fixture f 0755 artifact=${binaryRel} package=fixture\n`);

    const result = prepareFragment({ packages, out: join(scratch, "noncanonical.kandelo-manifest"),
      binariesDir: relative(repoRoot, selectedRoot) });

    expect(result.status).toBe(1);
    expect(result.stderr).toContain("binary must be a canonical NFC relative POSIX path");
  });

  it("accepts a resolver symlink to a regular file", () => {
    const scratch = makeScratch();
    const selectedRoot = join(scratch, "selected-binaries");
    const binaryRel = "programs/wasm32/fixture.wasm";
    const target = writeArtifact(selectedRoot, "programs/wasm32/target.wasm", "target");
    symlinkSync(target, join(selectedRoot, binaryRel));
    const packages = join(scratch, "packages.kandelo-manifest");
    writeFileSync(packages, `${outputLine("/usr/bin/fixture", binaryRel)}\n`);
    const out = join(scratch, "symlink.kandelo-manifest");

    const result = prepareFragment({ packages, out, binariesDir: relative(repoRoot, selectedRoot) });

    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(out, "utf8")).toContain("lazy_size=6");
  });

  it.each(["directory", "broken symlink", "symlink cycle", "FIFO"])(
    "rejects a selected %s instead of emitting a lazy file",
    (kind) => {
      const scratch = makeScratch();
      const selectedRoot = join(scratch, "selected-binaries");
      const binaryRel = "programs/wasm32/fixture.wasm";
      const artifact = join(selectedRoot, binaryRel);
      mkdirSync(dirname(artifact), { recursive: true });
      if (kind === "broken symlink") {
        symlinkSync("missing.wasm", artifact);
      } else if (kind === "symlink cycle") {
        symlinkSync("loop.wasm", artifact);
        symlinkSync("fixture.wasm", join(dirname(artifact), "loop.wasm"));
      } else if (kind === "FIFO") {
        const mkfifo = spawnSync("mkfifo", [artifact], { encoding: "utf8" });
        expect(mkfifo.status, mkfifo.stderr).toBe(0);
      } else {
        mkdirSync(artifact);
      }
      const packages = join(scratch, "packages.kandelo-manifest");
      writeFileSync(packages, `${outputLine("/usr/bin/fixture", binaryRel)}\n`);

      const result = prepareFragment({ packages, out: join(scratch, "invalid.kandelo-manifest"),
        binariesDir: relative(repoRoot, selectedRoot) });

      expect(result.status).toBe(1);
      expect(result.stderr).toContain("regular file");
    },
  );
});

/**
 * A throwaway repository root for the binary resolver, with one artifact tree
 * per tier. `WASM_POSIX_BINARY_RESOLVER_REPO_ROOT` points the resolver at it,
 * so these cases exercise the real resolver (`scripts/resolve-binary.sh`, the
 * same code the hosts serve lazy files from) without touching this checkout's
 * own artifact trees. Paths outside `programs/` keep the fixtures independent
 * of the program-package registry.
 */
function makeResolverRoot(): {
  root: string;
  env: NodeJS.ProcessEnv;
  write(tier: "local-binaries/source-only-v1" | "local-binaries" | "binaries", rel: string, bytes: string): string;
} {
  const root = join(makeScratch(), "resolver-root");
  mkdirSync(root, { recursive: true });
  // What `findRepoRoot` recognizes as a repository root.
  writeFileSync(join(root, "Cargo.toml"), "[workspace]\nmembers = []\n");
  writeFileSync(join(root, "package.json"), '{"name":"kandelo"}\n');
  return {
    root,
    // These fixtures exercise ordinary tier ordering without a published
    // SourceOnly authority. Do not inherit the caller's stricter policy.
    env: {
      WASM_POSIX_BINARY_RESOLVER_REPO_ROOT: root,
      WASM_POSIX_RESOLUTION_POLICY: undefined,
      WASM_POSIX_SOURCE_ONLY_BINARY_ROOT: undefined,
    },
    write: (tier, rel, bytes) => writeArtifact(join(root, tier), rel, bytes),
  };
}

function resolverAnswer(env: NodeJS.ProcessEnv, rel: string): string {
  const result = spawnSync("bash", [join(repoRoot, "scripts/resolve-binary.sh"), rel], {
    cwd: repoRoot,
    encoding: "utf8",
    env: { ...process.env, ...env },
  });
  expect(result.status, result.stderr).toBe(0);
  return result.stdout.trim();
}

function writeFixturePackages(scratch: string, lazyRel: string, eagerRel: string): string {
  const packages = join(scratch, "packages.kandelo-manifest");
  writeFileSync(packages, [
    outputLine("/usr/bin/fixture", lazyRel),
    outputLine("/usr/share/fixture.dat", eagerRel, { mode: "0644", eager: true }),
    "",
  ].join("\n"));
  return packages;
}

describe("rootfs package outputs without an explicit input come from the binary resolver", () => {
  // The image records a digest for every lazy file, and the host later serves
  // that file by asking the resolver. The generator used to keep its own
  // lookup (`local-binaries/<rel>`, then `binaries/<rel>`), which a leftover
  // `local-binaries/programs/wasm32/dash.wasm` from an old build could satisfy
  // while the resolver served the fresh local build: the image vouched for
  // bytes nobody served, and every `/bin/sh` read failed its digest with EIO.
  it("records the bytes the resolver serves, not a leftover mirror", () => {
    const scratch = makeScratch();
    const resolverRoot = makeResolverRoot();
    const lazyRel = "share/fixture/lazy.dat";
    const eagerRel = "share/fixture/eager.dat";
    const fresh = "fresh local build";
    const freshEager = "fresh eager bytes";
    resolverRoot.write("local-binaries/source-only-v1", lazyRel, fresh);
    resolverRoot.write("local-binaries/source-only-v1", eagerRel, freshEager);
    // A leftover from an old build, where the old lookup looked first.
    resolverRoot.write("local-binaries", lazyRel, "stale leftover from an old build");
    resolverRoot.write("local-binaries", eagerRel, "stale eager");
    resolverRoot.write("binaries", lazyRel, "fetched");
    const packages = writeFixturePackages(scratch, lazyRel, eagerRel);
    const out = join(scratch, "resolved.kandelo-manifest");

    const result = prepareFragment({ packages, out, env: resolverRoot.env });

    expect(result.status, result.stderr).toBe(0);
    const manifest = readFileSync(out, "utf8");
    // The same answer the resolver gives the hosts, byte for byte.
    const served = readFileSync(resolverAnswer(resolverRoot.env, lazyRel), "utf8");
    expect(served).toBe(fresh);
    expect(manifest).toContain(
      `/usr/bin/fixture f 0755 0 0 lazy_url=binaries/${lazyRel} ` +
        `lazy_size=${fresh.length} lazy_sha256=${sha256(fresh)}`,
    );
    const eagerPath = resolverAnswer(resolverRoot.env, eagerRel);
    expect(eagerPath).toBe(join(resolverRoot.root, "local-binaries/source-only-v1", eagerRel));
    // With its digest, for the rootfs build's input stamp.
    expect(manifest).toContain(`# /usr/share/fixture.dat sha256=${sha256(freshEager)}`);
    expect(manifest).toContain(`/usr/share/fixture.dat f 0644 0 0 src=${realpathSync(eagerPath)}`);
    expect(manifest).not.toContain("stale");
  });

  it("fails loudly when the resolver has no answer, naming the build to run", () => {
    const scratch = makeScratch();
    const resolverRoot = makeResolverRoot();
    const packages = writeFixturePackages(scratch, "share/fixture/missing.dat", "share/fixture/also-missing.dat");
    const out = join(scratch, "missing.kandelo-manifest");

    const result = prepareFragment({ packages, out, env: resolverRoot.env });

    expect(result.status).toBe(1);
    expect(result.stderr).toContain("the binary resolver could not resolve every rootfs package output");
    expect(result.stderr).toContain("Binary not found: share/fixture/missing.dat");
    expect(result.stderr).toContain("./run.sh setup");
    expect(existsSync(out)).toBe(false);
  });
});

describe("rootfs image builds", () => {
  beforeAll(() => {
    // On a clean checkout, compiling the Wasm image reader can outlast the
    // rootfs tests. Prepare it once, before timing those tests.
    const script = join(repoRoot, "crates/kandelo-image-module/build-wasm.sh");
    const options = { cwd: repoRoot, encoding: "utf8" as const, timeout: 300_000 };
    const freshness = spawnSync("bash", [script, "--verify-fresh"], options);
    if (freshness.error) throw freshness.error;
    if (freshness.status !== 0) execFileSync("bash", [script], options);
  }, 600_000);

  it("carries original bindings through real image export", () => {
    const value = makeOriginalRootfsFixture();
    const out = join(value.scratch, "rootfs.vfs");
    const result = spawnSync("bash", [join(repoRoot, "scripts/build-rootfs.sh")], {
      cwd: repoRoot, encoding: "utf8", env: { ...process.env, ...value.env, WASM_POSIX_XTASK_BIN: xtask(),
        ROOTFS_PACKAGES_CONFIG: value.packages, ROOTFS_BINARIES_DIR: value.selectedRoot,
        ROOTFS_ORIGINAL_INPUTS: value.inputs, ROOTFS_PACKAGE_MANIFEST: value.out, ROOTFS_OUT: out,
        ROOTFS_SKIP_PACKAGE_RESOLVE: "1", ROOTFS_SEALED_BUILD: "1" },
    });
    expect(result.status, result.stderr).toBe(0);
    const filesystem = KandeloImageFs.create();
    filesystem.loadImage(new Uint8Array(readFileSync(out)));
    const path = `/usr/lib/kandelo/originals/${value.digest}.wasm`;
    expect(filesystem.lstat(path)).toMatchObject({ deferred: true, size: value.original.length, uid: 0, gid: 0 });
    expect(filesystem.lstat(path).mode & 0o7777).toBe(0o444);
    const entry = filesystem.lazyEntries().files.find(entry => entry.path === path)!;
    expect(entry.uri).toBe(`kandelo-lazy:${value.originalRel}`);
    expect(Buffer.from(entry.digest).toString("hex")).toBe(value.digest);
  }, 60_000);

  // The default fragment path is relative to the checkout, and a caller may
  // pass a relative original-inputs file. prepare-rootfs reads only exact
  // canonical paths, so the wrapper must resolve both before handing them on.
  it("accepts relative fragment and original-input paths", () => {
    const value = makeOriginalRootfsFixture();
    const out = join(value.scratch, "relative.vfs");
    const result = spawnSync("bash", [join(repoRoot, "scripts/build-rootfs.sh")], {
      cwd: repoRoot, encoding: "utf8", env: { ...process.env, ...value.env, WASM_POSIX_XTASK_BIN: xtask(),
        ROOTFS_PACKAGES_CONFIG: value.packages, ROOTFS_BINARIES_DIR: value.selectedRoot,
        ROOTFS_ORIGINAL_INPUTS: relative(repoRoot, value.inputs),
        ROOTFS_PACKAGE_MANIFEST: relative(repoRoot, join(value.scratch, "relative.kandelo-manifest")),
        ROOTFS_OUT: out, ROOTFS_SKIP_PACKAGE_RESOLVE: "1", ROOTFS_SEALED_BUILD: "1" },
    });
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(join(value.scratch, "relative.kandelo-manifest"), "utf8"))
      .toContain(`lazy_url=kandelo-lazy:${value.originalRel}`);
    expect(deferredInImage(out, `/usr/lib/kandelo/originals/${value.digest}.wasm`)).toBe(true);

    // Without explicit original inputs, the resolver's findings go to a file
    // beside the relative fragment.
    const plain = makeRootfsBuildFixture();
    const found = spawnSync("bash", [join(repoRoot, "scripts/build-rootfs.sh")], {
      cwd: repoRoot, encoding: "utf8", env: { ...plain.commonEnv, WASM_POSIX_XTASK_BIN: xtask(),
        ROOTFS_PACKAGE_MANIFEST: relative(repoRoot, join(plain.scratch, "found.kandelo-manifest")),
        ROOTFS_OUT: join(plain.scratch, "found.vfs") },
    });
    expect(found.status, found.stderr).toBe(0);
    expect(existsSync(join(plain.scratch, "found.kandelo-manifest.original-inputs.json"))).toBe(true);
  }, 60_000);

  it.each(["lazy", "eager"])("builds the same disk from staged and selected outputs in %s mode", (install) => {
    const value = makeOriginalRootfsFixture();
    const packages = join(value.scratch, "packages.kandelo-manifest");
    const artifact = "programs/wasm32/fixture.wasm";
    writeFileSync(packages, `${outputLine("/usr/bin/fixture", artifact)}\n/usr/bin/fixture-alias l 0777 package=fixture target=/usr/bin/fixture\n`);
    const build = (staged: boolean) => {
      const variant = staged ? "staged" : "selected";
      const disk = join(value.scratch, variant + ".vfs");
      const result = spawnSync("bash", [join(repoRoot, "scripts/build-rootfs.sh"), "--default-install", install], {
        cwd: repoRoot, encoding: "utf8", env: {
          ...process.env, ...value.env, WASM_POSIX_XTASK_BIN: xtask(),
          ROOTFS_PACKAGES_CONFIG: packages,
          ROOTFS_BINARIES_DIR: staged ? join(realpathSync(value.scratch), "staged") : value.selectedRoot,
          ROOTFS_ORIGINAL_INPUTS: value.inputs,
          ROOTFS_PACKAGE_MANIFEST: join(value.scratch, variant + ".kandelo-manifest"),
          ROOTFS_STAGE_RESOLVER_BINARIES: staged ? "1" : "0",
          WASM_POSIX_DEP_FIXTURE_DIR: dirname(value.executable),
          ROOTFS_OUT: disk, ROOTFS_SKIP_PACKAGE_RESOLVE: "1", ROOTFS_SEALED_BUILD: "1",
        },
      });
      expect(result.status, result.stderr).toBe(0);
      expect(result.stdout).toContain("Prepared rootfs package fragment with xtask vfs-image prepare-rootfs");
      expect(result.stdout).toContain("Assembling rootfs with xtask vfs-image build");
      const contents = readFileSync(disk);
      const filesystem = KandeloImageFs.create();
      filesystem.loadImage(contents);
      expect(filesystem.lstat("/usr/bin/fixture").deferred).toBe(install === "lazy");
      expect(filesystem.readlink("/usr/bin/fixture-alias")).toBe("/usr/bin/fixture");
      expect(filesystem.lstat(`/usr/lib/kandelo/originals/${value.digest}.wasm`).deferred).toBe(true);
      return sha256(contents);
    };
    expect(build(true)).toBe(build(false));
  }, 60_000);

  it("keeps no-argument package builds canonical despite ambient release mode", () => {
    const { scratch, binaryRel, commonEnv } = makeRootfsBuildFixture();
    const canonicalManifest = join(scratch, "canonical.kandelo-manifest");
    const canonicalImage = join(scratch, "canonical.vfs");

    const canonical = spawnSync("bash", [join(repoRoot, "scripts/build-rootfs.sh")], {
      cwd: repoRoot,
      encoding: "utf8",
      env: {
        ...commonEnv,
        WASM_POSIX_XTASK_BIN: xtask(),
        ROOTFS_DEFAULT_INSTALL: "eager",
        ROOTFS_PACKAGE_MANIFEST: canonicalManifest,
        ROOTFS_OUT: canonicalImage,
      },
    });

    expect(canonical.status, canonical.stderr).toBe(0);
    expect(readFileSync(canonicalManifest, "utf8")).toContain(
      `/usr/bin/fixture f 0755 0 0 lazy_url=binaries/${binaryRel} lazy_size=13`,
    );
    expect(deferredInImage(canonicalImage, "/usr/bin/fixture")).toBe(true);
  }, 60_000);

  it("makes only an explicit direct build eager despite ambient package mode", () => {
    const { scratch, binary, commonEnv } = makeRootfsBuildFixture();
    const eagerManifest = join(scratch, "eager.kandelo-manifest");
    const eagerImage = join(scratch, "eager.vfs");
    const eager = spawnSync("bash", [join(repoRoot, "scripts/build-rootfs.sh"), "--default-install", "eager"], {
      cwd: repoRoot,
      encoding: "utf8",
      env: {
        ...commonEnv,
        WASM_POSIX_XTASK_BIN: xtask(),
        ROOTFS_DEFAULT_INSTALL: "lazy",
        ROOTFS_PACKAGE_MANIFEST: eagerManifest,
        ROOTFS_OUT: eagerImage,
      },
    });

    expect(eager.status, eager.stderr).toBe(0);
    expect(readFileSync(eagerManifest, "utf8")).toContain(
      `/usr/bin/fixture f 0755 0 0 src=${realpathSync(binary)}`,
    );
    expect(deferredInImage(eagerImage, "/usr/bin/fixture")).toBe(false);
  }, 60_000);

  // The rootfs build's up-to-date check hashes the generated fragment, which
  // carries a digest for every resolved output. The local build rewrites a
  // binary IN PLACE (same path, new bytes), so hashing paths, or one tier's
  // projection file, let a rebuilt binary keep a stale image looking current.
  // It runs the whole rootfs build three times, which outgrows Vitest's 5 s
  // default on an ordinary machine.
  it("rebuilds the image when a resolved binary changes in place", () => {
    const scratch = makeScratch();
    const resolverRoot = makeResolverRoot();
    const lazyRel = "share/fixture/lazy.dat";
    const eagerRel = "share/fixture/eager.dat";
    resolverRoot.write("local-binaries/source-only-v1", lazyRel, "first build");
    const eager = resolverRoot.write("local-binaries/source-only-v1", eagerRel, "first eager");
    const packages = writeFixturePackages(scratch, lazyRel, eagerRel);
    const env = {
      ...process.env,
      ...resolverRoot.env,
      WASM_POSIX_XTASK_BIN: xtask(),
      ROOTFS_PACKAGES_CONFIG: packages,
      ROOTFS_PACKAGE_MANIFEST: join(scratch, "rootfs-packages.kandelo-manifest"),
      ROOTFS_OUT: join(scratch, "rootfs.vfs"),
      ROOTFS_SKIP_PACKAGE_RESOLVE: "1",
      ROOTFS_SEALED_BUILD: "1",
    };
    const build = () =>
      spawnSync("bash", [join(repoRoot, "scripts/build-rootfs.sh")], {
        cwd: repoRoot,
        encoding: "utf8",
        env,
      });

    const first = build();
    expect(first.status, first.stderr).toBe(0);
    expect(first.stdout).toContain("==> Built");
    const again = build();
    expect(again.status, again.stderr).toBe(0);
    expect(again.stdout).toMatch(/rootfs\.vfs up to date/);

    // Same path, new bytes: the eager file, whose fragment line names only a
    // path.
    writeFileSync(eager, "second eager");
    const rebuilt = build();
    expect(rebuilt.status, rebuilt.stderr).toBe(0);
    expect(rebuilt.stdout).toContain("==> Built");
    expect(rebuilt.stdout).not.toContain("up to date");
  }, 60_000);
});

function sha256(value: string | Uint8Array): string {
  return createHash("sha256").update(value).digest("hex");
}

/** Whether the image at `path` describes `vfsPath` as deferred. */
function deferredInImage(path: string, vfsPath: string): boolean {
  const fs = KandeloImageFs.create();
  fs.loadImage(new Uint8Array(readFileSync(path)));
  return fs.lstat(vfsPath).deferred;
}
