import { parseManifest } from "../../tools/mkrootfs/src/manifest.ts";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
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
const generator = join(
  repoRoot,
  "scripts",
  "generate-rootfs-package-manifest.mjs",
);
const scratchRoots: string[] = [];

function makeScratch(): string {
  const target = join(repoRoot, "target");
  mkdirSync(target, { recursive: true });
  const scratch = mkdtempSync(join(target, "manifest-provenance-"));
  scratchRoots.push(scratch);
  return scratch;
}

function writeArtifact(root: string, rel: string, bytes: string): string {
  const path = join(root, rel);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, bytes);
  return path;
}

function runGenerator(args: string[], env: NodeJS.ProcessEnv = {}) {
  return spawnSync(process.execPath, [generator, ...args], {
    cwd: repoRoot,
    encoding: "utf8",
    env: { ...process.env, ...env },
  });
}

function makeRootfsBuildFixture() {
  const scratch = makeScratch();
  const selectedRoot = join(scratch, "selected-binaries");
  const binaryRel = "programs/wasm32/fixture.wasm";
  const binary = writeArtifact(selectedRoot, binaryRel, "fixture-bytes");
  const packages = join(scratch, "PACKAGES.toml");
  writeFileSync(
    packages,
    [
      'default_install = "lazy"',
      'lazy_url_prefix = "binaries/"',
      "[[packages]]",
      'name = "fixture"',
      "[[packages.outputs]]",
      `binary = "${binaryRel}"`,
      'path = "/usr/bin/fixture"',
      "",
    ].join("\n"),
  );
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

function makeOriginalRootfsFixture(install = "lazy") {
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
  const executable = join(selectedRoot, binaryRel);
  mkdirSync(dirname(executable), { recursive: true });
  writeFileSync(executable, program);
  const originalFile = join(scratch, "original.wasm");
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
  const packages = join(scratch, "PACKAGES.toml");
  writeFileSync(packages, `default_install = "${install}"\nlazy_url_prefix = "binaries/"\n[[packages]]\nname = "fixture"\n[[packages.outputs]]\nbinary = "${binaryRel}"\npath = "/usr/bin/fixture"\n`);
  const out = join(scratch, "original.kandelo-manifest");
  const args = ["--packages", packages, "--binaries-dir", selectedRoot, "--original-inputs", inputs, "--out", out];
  const env = { WASM_POSIX_DEP_NAME: "rootfs", WASM_POSIX_DEPS_REGISTRY: join(scratch, "absent-registry") };
  return { scratch, selectedRoot, original, program, executable, originalFile, originalRel, digest, metadata,
    inputs, saveInputs, packages, out, args, env };
}

afterEach(() => {
  for (const root of scratchRoots.splice(0))
    rmSync(root, { recursive: true, force: true });
});

describe("rootfs retained original programs", () => {
  it.each(["lazy", "eager"])("delivers a readonly lazy original for an %s program", (install) => {
    const value = makeOriginalRootfsFixture(install);
    const result = runGenerator(value.args, value.env);
    expect(result.status, result.stderr).toBe(0);
    const manifest = readFileSync(value.out, "utf8");
    expect(manifest).toContain(`/usr/lib/kandelo/originals/${value.digest}.wasm f 0444 0 0 lazy_url=kandelo-lazy:${value.originalRel} lazy_size=8 lazy_sha256=${value.digest}`);
    expect(manifest).not.toContain(`src=${value.originalFile}`);
    if (install === "lazy") expect(manifest).toContain(`lazy_sha256=${sha256(value.program)}`);
    else expect(manifest).toContain(`src=${relative(repoRoot, value.executable)}`);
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
    const result = runGenerator(value.args, value.env);
    expect(result.status, result.stderr).toBe(1);
    expect(() => readFileSync(value.out)).toThrow();
    expect(readFileSync(value.originalFile)).toEqual(mutation === "original" ? Buffer.alloc(value.original.length) : value.original);
  }, 30_000);

  it("deduplicates originals across executable aliases", () => {
    const value = makeOriginalRootfsFixture();
    writeFileSync(value.packages, `${readFileSync(value.packages, "utf8")}[[packages.outputs]]\nbinary = "programs/wasm32/fixture.wasm"\npath = "/bin/fixture"\n`);
    const result = runGenerator(value.args, value.env);
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(value.out, "utf8").split("\n").filter(line => line.startsWith("/usr/lib/kandelo/originals/"))).toHaveLength(1);
  }, 30_000);

  it("keeps unrelated non-Wasm data when dependency original bindings are present", () => {
    const value = makeOriginalRootfsFixture();
    const data = writeArtifact(value.selectedRoot, "programs/wasm32/runtime.dat", "runtime data");
    writeFileSync(value.packages, `${readFileSync(value.packages, "utf8")}[[packages.outputs]]\nbinary = "programs/wasm32/runtime.dat"\npath = "/usr/share/runtime.dat"\ninstall = "eager"\nmode = "0644"\n`);
    const result = runGenerator(value.args, value.env);
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(value.out, "utf8")).toContain(`/usr/share/runtime.dat f 0644 0 0 src=${relative(repoRoot, data)}`);
  }, 30_000);

  it("does not treat a stripped declared program as data based on its filename", () => {
    const value = makeOriginalRootfsFixture();
    const binaryRel = "programs/wasm32/program.dat";
    const executable = join(value.selectedRoot, binaryRel);
    writeFileSync(executable, value.original);
    writeFileSync(value.packages, readFileSync(value.packages, "utf8").replace("programs/wasm32/fixture.wasm", binaryRel));
    Object.assign(value.metadata.inputs[0]!, { resolverPath: binaryRel, executablePath: executable,
      executableSize: value.original.length, executableSha256: value.digest });
    value.saveInputs();
    const result = runGenerator(value.args, value.env);
    expect(result.status, result.stderr).toBe(1);
    expect(result.stderr).toContain("ENOEXEC");
    expect(() => readFileSync(value.out)).toThrow();
  }, 30_000);

  it("carries exact dependency bindings through private resolver staging", () => {
    const value = makeOriginalRootfsFixture();
    const stage = join(value.scratch, "staged");
    const result = runGenerator(["--packages", value.packages, "--stage-resolver-binaries", stage,
      "--original-inputs", value.inputs, "--out", value.out], {
      ...value.env, WASM_POSIX_DEP_FIXTURE_DIR: dirname(value.executable),
    });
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
    const result = runGenerator(["--packages", value.packages, "--binaries-dir", value.selectedRoot, "--out", value.out], value.env);
    expect(result.status, result.stderr).toBe(stripped ? 1 : 0);
    if (stripped) {
      expect(result.stderr).toContain("ENOEXEC");
      expect(() => readFileSync(value.out)).toThrow();
    } else expect(readFileSync(value.out, "utf8")).toContain(`lazy_url=kandelo-lazy:${value.originalRel}`);
  }, 30_000);
});

describe("generate-rootfs-package-manifest artifact provenance", () => {
  it("keeps login eager while sudo implementations remain lazy", () => {
    const packages = parseManifest(readFileSync(join(repoRoot, "images/rootfs/packages.kandelo-manifest"), "utf8"));
    const nodes = packages.filter(entry => entry.kind === "node");
    const login = nodes.find(entry => entry.path === "/bin/login");
    expect(login).toMatchObject({ package: "login", mode: 0o4755 });
    expect(login?.lazyUrl).toBeUndefined();
    for (const path of ["/usr/bin/sudo", "/usr/bin/sudo-lite"]) {
      expect(nodes.find(entry => entry.path === path)).toMatchObject({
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

  it("uses an exact resolved-output map without materializing lazy bytes", () => {
    const scratch = makeScratch();
    const embedded = writeArtifact(scratch, "inputs/eager.dat", "eager-bytes");
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        'default_install = "lazy"',
        "[[packages]]",
        'name = "fixture"',
        "[[packages.outputs]]",
        'binary = "programs/wasm32/lazy.wasm"',
        'path = "/usr/bin/lazy"',
        "[[packages.outputs]]",
        'binary = "programs/wasm32/eager.dat"',
        'path = "/usr/share/eager.dat"',
        'install = "eager"',
        'mode = "0644"',
        "",
      ].join("\n"),
    );
    const lazySha256 = sha256("lazy-bytes-are-not-present");
    const embeddedSha256 = sha256("eager-bytes");
    const resolved = join(scratch, "resolved.json");
    writeFileSync(
      resolved,
      canonicalJson({
        kind: "kandelo-rootfs-resolved-package-outputs",
        outputs: [
          {
            bytes: 11,
            id: "package-fixture-output-eager",
            materialization: "embedded",
            path: embedded,
            sha256: embeddedSha256,
          },
          {
            bytes: 26,
            id: "package-fixture-output-lazy",
            materialization: "lazy-reference",
            reference: `https://artifacts.example.test/lazy.wasm?sha256=${lazySha256}`,
            sha256: lazySha256,
          },
        ],
        schema: 1,
      }),
    );
    const out = join(scratch, "resolved.kandelo-manifest");

    const result = runGenerator([
      "--packages", packages,
      "--resolved-output-map", resolved,
      "--out", out,
    ]);

    expect(result.status, result.stderr).toBe(0);
    const manifest = readFileSync(out, "utf8");
    expect(manifest).toContain(
      `lazy_url=https://artifacts.example.test/lazy.wasm?sha256=${lazySha256} lazy_size=26`,
    );
    expect(manifest).toContain(
      `/usr/share/eager.dat f 0644 0 0 src=${embedded}`,
    );
    expect(manifest).not.toContain("programs/wasm32/lazy.wasm");

    const parsed = JSON.parse(readFileSync(resolved, "utf8"));
    parsed.outputs.push({
      bytes: 1,
      id: "package-undeclared-output-extra",
      materialization: "lazy-reference",
      reference: `https://artifacts.example.test/extra?sha256=${"f".repeat(64)}`,
      sha256: "f".repeat(64),
    });
    writeFileSync(resolved, canonicalJson(parsed));
    const extra = runGenerator([
      "--packages", packages,
      "--resolved-output-map", resolved,
      "--out", join(scratch, "extra.kandelo-manifest"),
    ]);
    expect(extra.status).toBe(1);
    expect(extra.stderr).toContain("unconsumed resolved package output");
  });

  it("stages exact resolver dependency outputs into a fresh private tree", () => {
    const scratch = makeScratch();
    const dependencyRoot = join(scratch, "fixture-dependency");
    writeArtifact(dependencyRoot, "fixture.wasm", "wasm-bytes");
    writeArtifact(dependencyRoot, "runtime.dat", "runtime-bytes");
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        'lazy_url_prefix = "binaries/"',
        "[[packages]]",
        'name = "fixture-package"',
        "[[packages.outputs]]",
        'binary = "programs/wasm32/fixture-package/fixture.wasm"',
        'path = "/usr/bin/fixture"',
        "[[packages.outputs]]",
        'binary = "programs/wasm32/fixture-package/renamed.dat"',
        'source_artifact = "runtime.dat"',
        'path = "/usr/share/fixture/runtime.dat"',
        'install = "eager"',
        'mode = "0644"',
        "",
      ].join("\n"),
    );
    const stageRoot = join(scratch, "resolver-stage");
    const out = join(scratch, "resolver.kandelo-manifest");

    const result = runGenerator(
      [
        "--packages",
        packages,
        "--stage-resolver-binaries",
        stageRoot,
        "--out",
        out,
      ],
      {
        WASM_POSIX_DEP_FIXTURE_PACKAGE_DIR: dependencyRoot,
      },
    );

    expect(result.status, result.stderr).toBe(0);
    expect(
      readFileSync(
        join(
          stageRoot,
          "programs/wasm32/fixture-package/fixture.wasm",
        ),
        "utf8",
      ),
    ).toBe("wasm-bytes");
    expect(
      readFileSync(
        join(stageRoot, "programs/wasm32/fixture-package/renamed.dat"),
        "utf8",
      ),
    ).toBe("runtime-bytes");
    const manifest = readFileSync(out, "utf8");
    expect(manifest).toContain(
      "lazy_url=binaries/programs/wasm32/fixture-package/fixture.wasm lazy_size=10",
    );
    expect(manifest).toContain(`src=${relative(
      repoRoot,
      join(stageRoot, "programs/wasm32/fixture-package/renamed.dat"),
    )}`);
  });

  it("requires a fresh stage and the exact declared dependency environment", () => {
    const scratch = makeScratch();
    const dependencyRoot = join(scratch, "fixture-dependency");
    writeArtifact(dependencyRoot, "fixture.wasm", "bytes");
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        "[[packages]]",
        'name = "fixture"',
        "[[packages.outputs]]",
        'binary = "programs/wasm32/fixture.wasm"',
        'path = "/usr/bin/fixture"',
        "",
      ].join("\n"),
    );

    const missing = runGenerator([
      "--packages",
      packages,
      "--stage-resolver-binaries",
      join(scratch, "missing-env-stage"),
      "--out",
      join(scratch, "missing-env.kandelo-manifest"),
    ]);
    expect(missing.status).toBe(1);
    expect(missing.stderr).toContain("WASM_POSIX_DEP_FIXTURE_DIR is required");

    const occupiedStage = join(scratch, "occupied-stage");
    mkdirSync(occupiedStage);
    const occupied = runGenerator(
      [
        "--packages",
        packages,
        "--stage-resolver-binaries",
        occupiedStage,
        "--out",
        join(scratch, "occupied.kandelo-manifest"),
      ],
      { WASM_POSIX_DEP_FIXTURE_DIR: dependencyRoot },
    );
    expect(occupied.status).toBe(1);
    expect(occupied.stderr).toContain(
      "refusing to reuse staged artifacts",
    );
  });

  it("rejects a linked resolver artifact rather than following it", () => {
    const scratch = makeScratch();
    const dependencyRoot = join(scratch, "fixture-dependency");
    mkdirSync(dependencyRoot);
    const external = writeArtifact(scratch, "external.wasm", "outside");
    symlinkSync(external, join(dependencyRoot, "fixture.wasm"));
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        "[[packages]]",
        'name = "fixture"',
        "[[packages.outputs]]",
        'binary = "programs/wasm32/fixture.wasm"',
        'path = "/usr/bin/fixture"',
        "",
      ].join("\n"),
    );

    const result = runGenerator(
      [
        "--packages",
        packages,
        "--stage-resolver-binaries",
        join(scratch, "resolver-stage"),
        "--out",
        join(scratch, "resolver.kandelo-manifest"),
      ],
      { WASM_POSIX_DEP_FIXTURE_DIR: dependencyRoot },
    );

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      "resolver artifact must be a regular file, not a link",
    );
  });

  it("rejects a linked resolver dependency root rather than trusting its target", () => {
    const scratch = makeScratch();
    const dependencyRoot = join(scratch, "fixture-dependency");
    writeArtifact(dependencyRoot, "fixture.wasm", "bytes");
    const linkedRoot = join(scratch, "linked-dependency");
    symlinkSync(dependencyRoot, linkedRoot);
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        "[[packages]]",
        'name = "fixture"',
        "[[packages.outputs]]",
        'binary = "programs/wasm32/fixture.wasm"',
        'path = "/usr/bin/fixture"',
        "",
      ].join("\n"),
    );

    const result = runGenerator(
      [
        "--packages",
        packages,
        "--stage-resolver-binaries",
        join(scratch, "resolver-stage"),
        "--out",
        join(scratch, "resolver.kandelo-manifest"),
      ],
      { WASM_POSIX_DEP_FIXTURE_DIR: linkedRoot },
    );

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      "WASM_POSIX_DEP_FIXTURE_DIR must name a real directory, not a link",
    );
  });

  it("rejects a source_artifact that escapes its resolver dependency root", () => {
    const scratch = makeScratch();
    const dependencyRoot = join(scratch, "fixture-dependency");
    writeArtifact(dependencyRoot, "fixture.wasm", "bytes");
    writeArtifact(scratch, "outside.wasm", "outside");
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        "[[packages]]",
        'name = "fixture"',
        "[[packages.outputs]]",
        'binary = "programs/wasm32/fixture.wasm"',
        'source_artifact = "../outside.wasm"',
        'path = "/usr/bin/fixture"',
        "",
      ].join("\n"),
    );

    const result = runGenerator(
      [
        "--packages",
        packages,
        "--stage-resolver-binaries",
        join(scratch, "resolver-stage"),
        "--out",
        join(scratch, "resolver.kandelo-manifest"),
      ],
      { WASM_POSIX_DEP_FIXTURE_DIR: dependencyRoot },
    );

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      "source_artifact must be a canonical NFC relative POSIX path",
    );
    expect(result.stderr).not.toContain("outside");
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
  }, 30_000);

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

    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        'lazy_url_prefix = "binaries/"',
        "",
        "[[packages]]",
        'name = "fixture"',
        "",
        "[[packages.outputs]]",
        `binary = "${lazyRel}"`,
        'path = "/usr/bin/fixture"',
        "",
        "[[packages.outputs]]",
        `binary = "${eagerRel}"`,
        'path = "/usr/share/fixture.dat"',
        'install = "eager"',
        'mode = "0644"',
        "",
      ].join("\n"),
    );

    const selectedOut = join(scratch, "selected.kandelo-manifest");
    const selected = runGenerator([
      "--packages",
      packages,
      "--binaries-dir",
      relative(repoRoot, selectedRoot),
      "--out",
      selectedOut,
    ]);
    expect(selected.status, selected.stderr).toBe(0);
    const selectedManifest = readFileSync(selectedOut, "utf8");
    expect(selectedManifest).toContain(
      `lazy_url=binaries/${lazyRel} lazy_size=4`,
    );
    expect(selectedManifest).toContain(
      `src=${relative(repoRoot, selectedEager)}`,
    );
    expect(selectedManifest).not.toContain("local-binaries");
  });

  it("makes only otherwise-unspecified package outputs eager", () => {
    const scratch = makeScratch();
    const selectedRoot = join(scratch, "selected-binaries");
    const implicitRel = "programs/wasm32/implicit.wasm";
    const outputLazyRel = "programs/wasm32/output-lazy.wasm";
    const outputEagerRel = "programs/wasm32/output-eager.wasm";
    const packageLazyRel = "programs/wasm32/package-lazy.wasm";
    const implicit = writeArtifact(selectedRoot, implicitRel, "implicit");
    writeArtifact(selectedRoot, outputLazyRel, "output-lazy");
    const outputEager = writeArtifact(
      selectedRoot,
      outputEagerRel,
      "output-eager",
    );
    writeArtifact(selectedRoot, packageLazyRel, "package-lazy");
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        'default_install = "lazy"',
        'lazy_url_prefix = "binaries/"',
        "[[packages]]",
        'name = "implicit-package"',
        "[[packages.outputs]]",
        `binary = "${implicitRel}"`,
        'path = "/usr/bin/implicit"',
        "[[packages.outputs]]",
        `binary = "${outputLazyRel}"`,
        'path = "/usr/bin/output-lazy"',
        'install = "lazy"',
        "[[packages.outputs]]",
        `binary = "${outputEagerRel}"`,
        'path = "/usr/bin/output-eager"',
        'install = "eager"',
        "[[packages]]",
        'name = "explicit-lazy-package"',
        'install = "lazy"',
        "[[packages.outputs]]",
        `binary = "${packageLazyRel}"`,
        'path = "/usr/bin/package-lazy"',
        "",
      ].join("\n"),
    );
    const out = join(scratch, "eager-default.kandelo-manifest");

    const result = runGenerator([
      "--packages",
      packages,
      "--binaries-dir",
      relative(repoRoot, selectedRoot),
      "--default-install",
      "eager",
      "--out",
      out,
    ]);

    expect(result.status, result.stderr).toBe(0);
    const manifest = readFileSync(out, "utf8");
    expect(manifest).toContain(
      `/usr/bin/implicit f 0755 0 0 src=${relative(repoRoot, implicit)}`,
    );
    expect(manifest).toContain(
      `/usr/bin/output-lazy f 0755 0 0 lazy_url=binaries/${outputLazyRel} lazy_size=11`,
    );
    expect(manifest).toContain(
      `/usr/bin/output-eager f 0755 0 0 src=${relative(repoRoot, outputEager)}`,
    );
    expect(manifest).toContain(
      `/usr/bin/package-lazy f 0755 0 0 lazy_url=binaries/${packageLazyRel} lazy_size=12`,
    );
    expect(manifest).not.toContain(
      `/usr/bin/implicit f 0755 0 0 lazy_url=`,
    );
  });

  it("rejects an unsupported default install mode before writing output", () => {
    const scratch = makeScratch();
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(packages, "");
    const out = join(scratch, "invalid-default.kandelo-manifest");

    const result = runGenerator([
      "--packages",
      packages,
      "--default-install",
      "sometimes",
      "--out",
      out,
    ]);

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      '--default-install must be either "lazy" or "eager"',
    );
    expect(() => readFileSync(out, "utf8")).toThrow();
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

  it("does not fall back to a local override when the selected tree is missing an output", () => {
    const scratch = makeScratch();
    const unique = `manifest-provenance-${process.pid}-${Date.now()}`;
    const binaryRel = `programs/wasm32/${unique}/fixture.wasm`;
    const localRoot = join(repoRoot, "local-binaries");
    scratchRoots.push(join(localRoot, "programs", "wasm32", unique));
    writeArtifact(localRoot, binaryRel, "override");
    const selectedRoot = join(scratch, "selected-binaries");
    mkdirSync(selectedRoot, { recursive: true });
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        "[[packages]]",
        'name = "fixture"',
        "[[packages.outputs]]",
        `binary = "${binaryRel}"`,
        'path = "/usr/bin/fixture"',
        "",
      ].join("\n"),
    );

    const result = runGenerator([
      "--packages",
      packages,
      "--binaries-dir",
      relative(repoRoot, selectedRoot),
      "--out",
      join(scratch, "missing.kandelo-manifest"),
    ]);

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
    ["NUL", "programs/fixture\0.wasm"],
    ["control character", "programs/fixture\x01.wasm"],
    ["non-NFC Unicode", "programs/cafe\u0301.wasm"],
  ])("rejects a noncanonical %s package output path", (_case, binaryRel) => {
    const scratch = makeScratch();
    const selectedRoot = join(scratch, "selected-binaries");
    mkdirSync(selectedRoot, { recursive: true });
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        "[[packages]]",
        'name = "fixture"',
        "[[packages.outputs]]",
        `binary = "${binaryRel}"`,
        'path = "/usr/bin/fixture"',
        "",
      ].join("\n"),
    );

    const result = runGenerator([
      "--packages",
      packages,
      "--binaries-dir",
      relative(repoRoot, selectedRoot),
      "--out",
      join(scratch, "noncanonical.kandelo-manifest"),
    ]);

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      "binary must be a canonical NFC relative POSIX path",
    );
  });

  it.each([
    ["percent-encoded parent", "programs/%2e%2e/fixture.wasm"],
    ["percent-encoded slash", "programs/%2f/fixture.wasm"],
    ["percent-encoded backslash", "programs/%5c/fixture.wasm"],
    ["query and fragment delimiters", "programs/fixture?query#fragment.wasm"],
    ["NFC Unicode", "programs/caf\u00e9.wasm"],
  ])(
    "URL-encodes a %s without changing artifact identity",
    (_case, binaryRel) => {
      const scratch = makeScratch();
      const selectedRoot = join(scratch, "selected-binaries");
      writeArtifact(selectedRoot, binaryRel, "good");
      const packages = join(scratch, "PACKAGES.toml");
      writeFileSync(
        packages,
        [
          'lazy_url_prefix = "binaries/"',
          "[[packages]]",
          'name = "fixture"',
          "[[packages.outputs]]",
          `binary = "${binaryRel}"`,
          'path = "/usr/bin/fixture"',
          "",
        ].join("\n"),
      );
      const out = join(scratch, "encoded.kandelo-manifest");

      const result = runGenerator([
        "--packages",
        packages,
        "--binaries-dir",
        relative(repoRoot, selectedRoot),
        "--out",
        out,
      ]);

      expect(result.status, result.stderr).toBe(0);
      const manifest = readFileSync(out, "utf8");
      const lazyUrl = /\blazy_url=(\S+)/.exec(manifest)?.[1];
      const encodedRel = binaryRel.split("/").map(encodeURIComponent).join("/");
      expect(lazyUrl).toBe(`binaries/${encodedRel}`);
      const resolvedUrl = new URL(lazyUrl!, "https://example.test/root/");
      expect(decodeURIComponent(resolvedUrl.pathname)).toBe(
        `/root/binaries/${binaryRel}`,
      );
    },
  );

  it("accepts a resolver symlink to a regular file", () => {
    const scratch = makeScratch();
    const selectedRoot = join(scratch, "selected-binaries");
    const binaryRel = "programs/wasm32/fixture.wasm";
    const target = writeArtifact(
      selectedRoot,
      "programs/wasm32/target.wasm",
      "target",
    );
    const link = join(selectedRoot, binaryRel);
    symlinkSync(target, link);
    const packages = join(scratch, "PACKAGES.toml");
    writeFileSync(
      packages,
      [
        "[[packages]]",
        'name = "fixture"',
        "[[packages.outputs]]",
        `binary = "${binaryRel}"`,
        'path = "/usr/bin/fixture"',
        "",
      ].join("\n"),
    );
    const out = join(scratch, "symlink.kandelo-manifest");

    const result = runGenerator([
      "--packages",
      packages,
      "--binaries-dir",
      relative(repoRoot, selectedRoot),
      "--out",
      out,
    ]);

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
      const packages = join(scratch, "PACKAGES.toml");
      writeFileSync(
        packages,
        [
          "[[packages]]",
          'name = "fixture"',
          "[[packages.outputs]]",
          `binary = "${binaryRel}"`,
          'path = "/usr/bin/fixture"',
          "",
        ].join("\n"),
      );

      const result = runGenerator([
        "--packages",
        packages,
        "--binaries-dir",
        relative(repoRoot, selectedRoot),
        "--out",
        join(scratch, "invalid.kandelo-manifest"),
      ]);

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
  const packages = join(scratch, "PACKAGES.toml");
  writeFileSync(
    packages,
    [
      'lazy_url_prefix = "binaries/"',
      "[[packages]]",
      'name = "fixture"',
      "[[packages.outputs]]",
      `binary = "${lazyRel}"`,
      'path = "/usr/bin/fixture"',
      "[[packages.outputs]]",
      `binary = "${eagerRel}"`,
      'path = "/usr/share/fixture.dat"',
      'install = "eager"',
      'mode = "0644"',
      "",
    ].join("\n"),
  );
  return packages;
}

describe("generate-rootfs-package-manifest without an explicit input asks the binary resolver", () => {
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

    const result = runGenerator(["--packages", packages, "--out", out], resolverRoot.env);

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
    // With its digest, for the rootfs build's input stamp. (The fixture root
    // sits under the checkout's target/, so the path is recorded relative.)
    expect(manifest).toContain(`# /usr/share/fixture.dat sha256=${sha256(freshEager)}`);
    expect(manifest).toContain(
      `/usr/share/fixture.dat f 0644 0 0 src=${relative(repoRoot, eagerPath)}`,
    );
    expect(manifest).not.toContain("stale");
  });

  it("fails loudly when the resolver has no answer, naming the build to run", () => {
    const scratch = makeScratch();
    const resolverRoot = makeResolverRoot();
    const packages = writeFixturePackages(scratch, "share/fixture/missing.dat", "share/fixture/also-missing.dat");
    const out = join(scratch, "missing.kandelo-manifest");

    const result = runGenerator(["--packages", packages, "--out", out], resolverRoot.env);

    expect(result.status).toBe(1);
    expect(result.stderr).toContain("the binary resolver could not resolve every rootfs package output");
    expect(result.stderr).toContain("Binary not found: share/fixture/missing.dat");
    expect(result.stderr).toContain("./run.sh setup");
    expect(() => readFileSync(out, "utf8")).toThrow();
  });
});

describe("rootfs image builds", () => {
  beforeAll(() => {
    // On a clean checkout, compiling the Wasm image builder can outlast the
    // rootfs tests. Prepare the real builder once, before timing those tests.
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
      cwd: repoRoot, encoding: "utf8", env: { ...process.env, ...value.env,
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

  it.each(["lazy", "eager"])("builds a sealed flat package fragment and disk with native tools in %s mode", (install) => {
    const value = makeOriginalRootfsFixture();
    const packages = join(value.scratch, "packages.kandelo-manifest");
    const artifact = "programs/wasm32/fixture.wasm";
    writeFileSync(packages, `/usr/bin/fixture f 0755 artifact=${artifact} package=fixture lazy_url=binaries/${artifact}\n/usr/bin/fixture-alias l 0777 package=fixture target=/usr/bin/fixture\n`);
    const build = (native: boolean) => {
      const variant = native ? "native" : "legacy";
      const disk = join(value.scratch, variant + ".vfs");
      const result = spawnSync("bash", [join(repoRoot, "scripts/build-rootfs.sh"), "--default-install", install], {
        cwd: repoRoot, encoding: "utf8", env: {
          ...process.env, ...value.env,
          ROOTFS_PACKAGES_CONFIG: packages,
          ROOTFS_BINARIES_DIR: native ? join(value.scratch, "staged") : value.selectedRoot,
          ROOTFS_ORIGINAL_INPUTS: value.inputs,
          ROOTFS_PACKAGE_MANIFEST: join(value.scratch, variant + ".kandelo-manifest"),
          ROOTFS_STAGE_RESOLVER_BINARIES: native ? "1" : "0",
          WASM_POSIX_DEP_FIXTURE_DIR: dirname(value.executable),
          ROOTFS_OUT: disk, ROOTFS_SKIP_PACKAGE_RESOLVE: "1", ROOTFS_SEALED_BUILD: "1",
        },
      });
      expect(result.status, result.stderr).toBe(0);
      if (native) {
        expect(result.stdout).toContain("Prepared rootfs package fragment with xtask vfs-image prepare-rootfs");
        expect(result.stdout).toContain("Assembling rootfs with xtask vfs-image build");
      }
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

    const canonical = spawnSync(
      "bash",
      [join(repoRoot, "scripts/build-rootfs.sh")],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...commonEnv,
          ROOTFS_DEFAULT_INSTALL: "eager",
          ROOTFS_PACKAGE_MANIFEST: canonicalManifest,
          ROOTFS_OUT: canonicalImage,
        },
      },
    );

    expect(canonical.status, canonical.stderr).toBe(0);
    expect(readFileSync(canonicalManifest, "utf8")).toContain(
      `/usr/bin/fixture f 0755 0 0 lazy_url=binaries/${binaryRel} lazy_size=13`,
    );
    expect(
      deferredInImage(canonicalImage, "/usr/bin/fixture"),
    ).toBe(true);
  });

  it("makes only an explicit direct build eager despite ambient package mode", () => {
    const { scratch, binary, commonEnv } = makeRootfsBuildFixture();
    const eagerManifest = join(scratch, "eager.kandelo-manifest");
    const eagerImage = join(scratch, "eager.vfs");
    const eager = spawnSync(
      "bash",
      [
        join(repoRoot, "scripts/build-rootfs.sh"),
        "--default-install",
        "eager",
      ],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...commonEnv,
          ROOTFS_DEFAULT_INSTALL: "lazy",
          ROOTFS_PACKAGE_MANIFEST: eagerManifest,
          ROOTFS_OUT: eagerImage,
        },
      },
    );

    expect(eager.status, eager.stderr).toBe(0);
    expect(readFileSync(eagerManifest, "utf8")).toContain(
      `/usr/bin/fixture f 0755 0 0 src=${relative(repoRoot, binary)}`,
    );
    expect(
      deferredInImage(eagerImage, "/usr/bin/fixture"),
    ).toBe(false);
  });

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

function canonicalJson(value: unknown): string {
  return `${JSON.stringify(sortJson(value))}\n`;
}

function sortJson(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(sortJson);
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(
    Object.entries(value as Record<string, unknown>)
      .sort(([left], [right]) => left.localeCompare(right))
      .map(([key, child]) => [key, sortJson(child)]),
  );
}

/** Whether the image at `path` describes `vfsPath` as deferred. */
function deferredInImage(path: string, vfsPath: string): boolean {
  const fs = KandeloImageFs.create();
  fs.loadImage(new Uint8Array(readFileSync(path)));
  return fs.lstat(vfsPath).deferred;
}
