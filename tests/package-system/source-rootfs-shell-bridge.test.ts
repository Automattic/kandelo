import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { execFileSync } from "node:child_process";
import { createServer } from "node:net";
import { zstdCompressSync } from "node:zlib";
import { zipSync } from "fflate";
import { beforeAll, afterEach, describe, expect, it } from "vitest";
import { ABI_VERSION } from "../../host/src/generated/abi";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { measureEagerContent } from "../../images/vfs/scripts/image-eager-budget";
import { loadManifestFile } from "../../tools/mkrootfs/src/manifest-files";
import {
  ensureDirRecursive,
  writeVfsBinary,
} from "../../host/src/vfs/image-helpers";
import type { ZipEntry } from "../../host/src/vfs/zip";
import {
  buildSourceRootfsShellImage,
  formatDownloadSize,
  loadScummvmFreewareCatalog,
  scummvmFreewareMenuEntries,
  SOURCE_ROOTFS_SHELL_EXTENDED_DEPENDENCIES,
} from "./fixtures/legacy-source-rootfs-shell";
import { composeSourceRootfsDemoConfig, SOURCE_ROOTFS_KMS_PROFILES } from "../../images/vfs/scripts/shell-demo-contract";
import { machineMemoryGroup } from "../../web-libs/kandelo-session/src/machine-display";
import { SHELL_LAZY_BINARY_SPECS, shellLazySpecDependency } from "../../images/vfs/lib/init/shell-program-manifests";
import { SHELL_SESSION_PACKAGES } from "../../images/vfs/scripts/package-session-files";
import { readShellContents } from "../../images/vfs/lib/init/shell-manifest-files";
import {
  NCURSES_TERMINFO_RUNTIME_FILE,
  SHELL_CA_BUNDLE,
  registerShellProfileScripts,
  SHELL_LAZY_ARCHIVE_SPECS,
  SHELL_LAZY_DATA_ARCHIVE_SPECS,
  SHELL_PROFILE_SCRIPT_PATHS,
  type ShellLazyArchiveResolver,
  type ShellLazyArchiveSpec,
} from "../../images/vfs/scripts/shell-lazy-archives";
import {
  KANDELO_DEMO_CONFIG_PATH,
  parseKandeloDemoConfig,
  resolveDemoAssets,
  resolveDemoDockActions,
  resolveDemoInit,
  resolveDemoPresentation,
  resolveDemoRuntime,
  validateKandeloDemoConfig,
} from "../../web-libs/kandelo-session/src/demo-config";
import {
  DOOM_WAD_SHA256,
  DOOM_WAD_URL,
  QUAKE_ZIP_SHA256,
  QUAKE_ZIP_URL,
} from "../../web-libs/kandelo-session/src/demo-guides";
import {
  EXPERIMENTAL_TERMINAL_SESSION_PATH,
  parseExperimentalTerminalSession,
} from "../../web-libs/kandelo-session/src/experimental-terminal-session";
import { playwrightPort } from "../playwright-run";
import { partialShellSelection } from "../../images/vfs/scripts/shell-selection";
import {
  readShellDependencies,
} from "../../packages/registry/shell/source-rootfs-shell-dependency-contract.mjs";
import {
  assertSourceRootfsShellImage,
  assertSourceRootfsShellMetadata,
} from "../../scripts/assert-source-rootfs-shell-composition";

import { prepareSharedMemorySdkFixture, fixtureDigest, type SdkImageFixture } from "./support/shared-memory-sdk-fixture";
import { installSharedMemoryOutputs, loadSharedMemoryOutputs, type SharedMemoryOutput } from "../../images/vfs/scripts/shared-memory-outputs";
import { installRuntimeSideModules, loadRuntimeSideModules, type RuntimeSideModule } from "../../images/vfs/scripts/runtime-side-modules";
import { sharedMemoryProgramPath } from "../../host/src/shared-memory-program";
let sdkFixture: SdkImageFixture;
beforeAll(() => {
  // Build one genuine SDK fixture and initialize the native image reader before
  // per-case deadlines; a cold checkout can spend minutes preparing these tools.
  sdkFixture = prepareSharedMemorySdkFixture();
  KandeloImageFs.create().reset();
}, 600_000);

const repoRoot = resolve(import.meta.dirname, "..", "..");
const canonicalPackageRoot = join(repoRoot, "packages/registry/shell");
const canonicalPackageManifest = join(canonicalPackageRoot, "package.toml");

const canonicalEagerBudget = join(canonicalPackageRoot, "eager-budget.json");
const roots: string[] = [];
const MiB = 1024 * 1024;
const CA_FIXTURE = new TextEncoder().encode("rootfs CA fixture\n");
const ROOTFS_LAZY_IDS = new Set([
  "coreutils",
  "grep",
  "sed",
  "bc",
  "file",
  "m4",
  "make",
]);

interface SourceRootfsDemoOverlayFixture {
  profiles: {
    doom: {
      presentation: {
        runningPrimary: string[];
      };
      assets: Array<{
        sha256: string;
      }>;
    };
  };
}

afterEach(() => {
  for (const root of roots.splice(0)) {
    rmSync(root, { recursive: true, force: true });
  }
});

/** The file each fixture archive carries: a standalone file's own name. */
function fixtureMember(spec: ShellLazyArchiveSpec): string {
  return spec.manifest?.member ?? `share/${spec.id}/primary`;
}

/** Members other shell manifest nodes name with archive_member=, by archive. */
const NAMED_ARCHIVE_MEMBERS = readShellContents().flatMap(entry =>
  entry.kind === "node" && entry.archiveMember ? [{ archive: entry.archiveMember, path: entry.path }] : []);

/** The fixture files an archive must hold for the shell manifest to apply. */
function namedMembers(spec: ShellLazyArchiveSpec): Record<string, Uint8Array> {
  return Object.fromEntries(NAMED_ARCHIVE_MEMBERS
    .filter(({ archive }) => archive === spec.archiveUrl)
    .map(({ path }) => [path.slice(spec.mountPrefix.length), new TextEncoder().encode(`${spec.id} member`)]));
}

function tempRoot(): string {
  const root = mkdtempSync(join(tmpdir(), "kandelo-source-shell-"));
  roots.push(root);
  return root;
}

async function writeRootfs(
  path: string,
  kernelAbi = ABI_VERSION,
  terminalProgramPath = "/bin/login",
) {
  const maxByteLength = 16 * MiB;
  // The producer that writes the source images this bridge composes from.
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(maxByteLength);
  fs.registerLazyFile(
    "/bin/bash",
    "binaries/programs/wasm32/bash/bash.wasm",
    sdkFixture.ordinary.length,
    0o755,
    fixtureDigest(sdkFixture.ordinary),
  );
  ensureDirRecursive(fs, "/bin");
  ensureDirRecursive(fs, "/etc/kandelo");
  // The base rootfs's exchange rule directory, where the shell composer
  // adds the game machines' rules.
  ensureDirRecursive(fs, "/etc/kandelo/exchange-handlers.d");
  ensureDirRecursive(fs, "/etc/ssl/certs");
  for (const path of SHELL_CA_BUNDLE.guestPaths) {
    writeVfsBinary(fs, path, CA_FIXTURE, 0o644);
  }
  // The real rootfs group database: the shell composer resolves NetHack's
  // `games` group from it.
  writeVfsBinary(
    fs,
    "/etc/group",
    new Uint8Array(readFileSync(join(repoRoot, "images/rootfs/etc/group"))),
    0o644,
  );
  // Every Kandelo rootfs also binds bash as /bin/sh (images/rootfs/packages.kandelo-manifest
  // `aliases`), and the shell image builder asserts all four names.
  fs.symlink("/bin/bash", "/bin/sh");
  writeVfsBinary(
    fs,
    "/bin/login",
    sdkFixture.ordinary,
    0o4755,
  );
  // ps is supplied by the real base rootfs, rather than the shell's lazy
  // overlay table. Use its SDK fixture source for closure verification.
  writeVfsBinary(fs, "/bin/ps", sdkFixture.ordinary, 0o755);
  writeVfsBinary(
    fs,
    EXPERIMENTAL_TERMINAL_SESSION_PATH,
    new TextEncoder().encode(JSON.stringify({
      kind: "kandelo-experimental-terminal-session",
      version: 1,
      initial: {
        path: terminalProgramPath,
        argv: ["login", "-p", "-f", "maker"],
        uid: 0,
        gid: 0,
      },
      afterExit: {
        path: "/bin/login",
        argv: ["login", "-p"],
        uid: 0,
        gid: 0,
      },
    })),
    0o644,
  );
  for (const spec of SHELL_LAZY_BINARY_SPECS) {
    if (!ROOTFS_LAZY_IDS.has(spec.id)) continue;
    fs.registerLazyFile(
      spec.vfsPath,
      `binaries/${spec.resolverPath.replace("programs/", "programs/wasm32/")}`,
      sdkFixture.ordinary.length,
      0o755,
      fixtureDigest(sdkFixture.ordinary),
    );
  }
  for (const entry of loadManifestFile(join(repoRoot, "images/rootfs/packages.kandelo-manifest"))) {
    if (entry.kind !== "node" || entry.type !== "l" || !ROOTFS_LAZY_IDS.has(entry.package ?? "")) continue;
    ensureDirRecursive(fs, dirname(entry.path));
    fs.symlink(entry.target!, entry.path);
  }
  const lazyTreeEntry: ZipEntry = {
    fileName: "opt/base/preserved.txt",
    fileNameBytes: new TextEncoder().encode("opt/base/preserved.txt"),
    compressedSize: 100,
    uncompressedSize: 4096,
    compressionMethod: 8,
    localHeaderOffset: 0,
    mode: 0o644,
    isDirectory: false,
    isSymlink: false,
    externalAttrs: 0,
    creatorOS: 3,
  };
  // The module's own archive call. The legacy entries form took a mount prefix
  // and a separate integrity pair; this one takes them together, and it
  // requires the declared length an archive must carry for a reader to check
  // what came back.
  fs.registerLazyArchive({
    url: "https://example.invalid/base-runtime.zip",
    entries: [lazyTreeEntry],
    mountPrefix: "/",
    integrity: { sha256: "e".repeat(64), bytes: 4_096 },
  });
  const image = await fs.saveImage({
    metadata: {
      version: 1,
      kernelAbi,
      createdBy: "source-rootfs-shell-bridge.test",
    },
    normalizeTimestampsMs: 0,
  });
  writeFileSync(path, image);
  return { image, maxByteLength };
}

function readVfsFile(fs: KandeloImageFs, path: string): Uint8Array {
  const size = fs.stat(path).size;
  const bytes = new Uint8Array(size);
  const fd = fs.open(path, 0, 0);
  try {
    let offset = 0;
    while (offset < bytes.byteLength) {
      const count = fs.read(
        fd,
        bytes.subarray(offset),
        null,
        bytes.byteLength - offset,
      );
      if (count <= 0) throw new Error(`short VFS read for ${path}`);
      offset += count;
    }
  } finally {
    fs.close(fd);
  }
  return bytes;
}

function text(bytes: Uint8Array): string {
  return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
}

function fixturePaths(root: string) {
  const rootfsPath = join(root, "rootfs.kandelo-disk");
  const caBundlePath = join(root, "ca-certificates.zip");
  writeFileSync(caBundlePath, zipSync(Object.fromEntries(
    SHELL_CA_BUNDLE.guestPaths.map(path => [path.slice(1), CA_FIXTURE]),
  )));
  const bashPath = join(root, "bash.wasm");
  const espeakNgDataPath = join(root, "espeak-ng-data.zip");
  // Explicit composer inputs include eager launcher scripts and optional
  // data archives. Their programs are lazy files, registered below with every
  // other SHELL_LAZY_BINARY_SPECS entry.
  const desktopDataPath = join(root, "kandelo-desktop-data.zip");
  const libinputQuirksPath = join(root, "libinput-quirks.zip");
  const xkeyboardConfigPath = join(root, "xkeyboard-config.zip");
  const demoConfigPath = join(
    repoRoot,
    "packages/registry/shell/source-rootfs-shell-demo.json",
  );
  const demoProfileOverlayPath = join(
    repoRoot,
    "packages/registry/shell/source-rootfs-shell-demo-profiles.json",
  );
  writeFileSync(
    bashPath,
    sdkFixture.ordinary,
  );
  writeFileSync(
    desktopDataPath,
    zipSync({
      "sway/config": new TextEncoder().encode("# Sway configuration\n"),
      "fonts/fonts.conf": new TextEncoder().encode("# Font configuration\n"),
    }),
  );
  writeFileSync(
    libinputQuirksPath,
    zipSync({
      "10-generic-keyboard.quirks": new TextEncoder().encode(
        "[Generic Keyboard]\n",
      ),
    }),
  );
  writeFileSync(
    xkeyboardConfigPath,
    zipSync({
      "rules/evdev": new TextEncoder().encode("! model = keycodes\n"),
    }),
  );
  writeFileSync(
    espeakNgDataPath,
    zipSync({
      "phondata": new TextEncoder().encode("espeak phoneme fixture"),
      "en_dict": new TextEncoder().encode("espeak voice data fixture"),
    }),
  );
  const dependencyRoots = new Map<string, string>();
  for (const dependency of SOURCE_ROOTFS_SHELL_EXTENDED_DEPENDENCIES) {
    const dir = join(root, "dependencies", dependency);
    mkdirSync(dir, { recursive: true });
    dependencyRoots.set(dependency, dir);
  }
  writeFileSync(join(dependencyRoots.get("bibata-cursor-theme")!, "bibata-cursor-theme.zip"),
    zipSync({
      "icons/default/index.theme": new TextEncoder().encode("[Icon Theme]\nInherits=Bibata-Modern-Ice\n"),
      "icons/Bibata-Modern-Ice/cursors/left_ptr": new TextEncoder().encode("cursor data fixture"),
    }));
  for (const spec of SHELL_LAZY_BINARY_SPECS) {
    if (ROOTFS_LAZY_IDS.has(spec.id)) continue;
    const dependency = spec.id === "git-remote-http"
      ? "git"
      : shellLazySpecDependency(spec);
    // A runtime file keeps its path under its package's output tree
    // (programs/<pkg>/share/...); a program is the output root's basename.
    const packagePrefix = `programs/${dependency}/`;
    const artifact = join(
      dependencyRoots.get(dependency)!,
      spec.resolverPath.startsWith(packagePrefix)
        ? spec.resolverPath.slice(packagePrefix.length)
        : spec.resolverPath.split("/").at(-1)!,
    );
    mkdirSync(dirname(artifact), { recursive: true });
    writeFileSync(artifact, spec.resolverPath.endsWith(".wasm") ? sdkFixture.ordinary : `${spec.id} fixture`);
  }
  for (const name of SHELL_SESSION_PACKAGES) {
    writeFileSync(join(dependencyRoots.get(name)!, "sessions.json"), readFileSync(join(repoRoot, "packages/registry", name, "sessions.json")));
  }
  for (const spec of SHELL_LAZY_ARCHIVE_SPECS) {
    const prefix = `programs/${spec.dependency}/`;
    const artifact = join(dependencyRoots.get(spec.dependency)!,
      spec.resolverPath.startsWith(prefix)
        ? spec.resolverPath.slice(prefix.length)
        : basename(spec.resolverPath));
    mkdirSync(dirname(artifact), { recursive: true });
    writeFileSync(
      artifact,
      spec.resolverPath.endsWith(".zst")
        ? zstdCompressSync(spec.resolverPath.endsWith(".wasm.zst")
          ? sdkFixture.ordinary
          : Buffer.from(`${spec.id} executable`))
        : zipSync({
            ...(spec.id === "harper" ? {
              "bin/harper-cli": [new TextEncoder().encode("harper-cli executable"), { os: 3, attrs: 0o100755 << 16 }] as [Uint8Array, { os: number; attrs: number }],
              "bin/harper-ls": [new TextEncoder().encode("harper-ls executable"), { os: 3, attrs: 0o100755 << 16 }] as [Uint8Array, { os: number; attrs: number }],
            } : {
              [fixtureMember(spec)]: new TextEncoder().encode(`${spec.id} executable`),
            }),
            ...namedMembers(spec),
            ...(spec.id === "node-native" ? {
              "bin/node": [new TextEncoder().encode("spidermonkey-node"), { os: 3, attrs: 0o120777 << 16 }],
            } : {}),
            ...(spec.id === "man" ? {
              "bin/man": [new TextEncoder().encode("mandoc"), { os: 3, attrs: 0o120777 << 16 }],
            } : {}),
            ...(spec.id === "npm" ? {
              "bin/npm": [new TextEncoder().encode("../lib/npm/bin/npm-cli.js"), { os: 3, attrs: 0o120777 << 16 }],
            } : {}),
          }),
    );
  }
  const freeciv = SHELL_LAZY_ARCHIVE_SPECS.find(spec => spec.id === "freeciv")!;
  writeFileSync(join(dependencyRoots.get(freeciv.dependency)!, basename(freeciv.resolverPath)), zipSync({
    "bin/freeciv-play": [new TextEncoder().encode("freeciv executable"), { os: 3, attrs: 0o100755 << 16 }],
    "libexec/freeciv/client.wasm": [sdkFixture.ordinary, { os: 3, attrs: 0o100755 << 16 }],
    "libexec/freeciv/server.wasm": [sdkFixture.ordinary, { os: 3, attrs: 0o100755 << 16 }],
  }));
  // WHY: populateTerminfoDatabase unpacks this eagerly (unlike the lazy
  // archives above) and refuses an archive with no files.
  writeFileSync(
    join(
      dependencyRoots.get(NCURSES_TERMINFO_RUNTIME_FILE.dependency)!,
      NCURSES_TERMINFO_RUNTIME_FILE.resolverPath.split("/").at(-1)!,
    ),
    zipSync({
      "share/terminfo/x/xterm-256color": new TextEncoder().encode(
        "ncurses terminfo fixture",
      ),
    }),
  );
  const resolveArtifact: ShellLazyArchiveResolver = (
    resolverPath,
    requestedDependency,
  ) => {
    const dependency =
      requestedDependency === "git-remote-http" ? "git" : requestedDependency;
    const dir = dependencyRoots.get(dependency);
    if (!dir) throw new Error(`fixture omitted dependency ${dependency}`);
    // Same mapping as the fixture writer above: a package-relative path
    // (programs/<pkg>/share/...) keeps its subdirectories.
    const packagePrefix = `programs/${dependency}/`;
    const artifact = join(
      dir,
      resolverPath.startsWith(packagePrefix)
        ? resolverPath.slice(packagePrefix.length)
        : resolverPath.split("/").at(-1)!,
    );
    if (!existsSync(artifact)) {
      throw new Error(`fixture omitted ${dependency} output ${artifact}`);
    }
    return artifact;
  };
  return {
    rootfsPath,
    caBundlePath,
    bashPath,
    espeakNgDataPath,
    desktopDataPath,
    libinputQuirksPath,
    xkeyboardConfigPath,
    archiveOverrides: {
      "espeak-ng-data": espeakNgDataPath,
      "desktop-data": desktopDataPath,
      "libinput-quirks": libinputQuirksPath,
      "xkeyboard-config": xkeyboardConfigPath,
    },
    demoConfigPath,
    demoProfileOverlayPath,
    // The real budget: fixture content is far below it, so only the tests
    // that substitute a tighter budget exercise a rejection.
    eagerBudgetPath: canonicalEagerBudget,
    dependencyRoots,
    resolveArtifact,
    resolveOriginal: () => null,
  };
}

/** Run the image's kandelo-page-terminal with a stand-in publisher and
 * return the request it would publish. */
function pageTerminalRequest(root: string, script: string, args: string[]): unknown {
  const dir = mkdtempSync(join(root, "page-terminal-"));
  writeFileSync(join(dir, "kandelo-page-terminal"), script, { mode: 0o755 });
  writeFileSync(join(dir, "kandelo-publish"), '#!/bin/sh\nfor last; do :; done\ncp "$last" "$KANDELO_TEST_REQUEST"\n', { mode: 0o755 });
  const out = join(dir, "request.json");
  execFileSync("sh", [join(dir, "kandelo-page-terminal"), ...args], {
    env: { ...process.env, PATH: `${dir}:${process.env.PATH}`, KANDELO_WORK: dir, KANDELO_TEST_REQUEST: out },
  });
  return JSON.parse(readFileSync(out, "utf8"));
}

describe("canonical source-rootfs shell", () => {
  // WHY a warm-up with its own deadline: the first image a run builds
  // resolves real package artifacts through the binary resolver, and after
  // the xtask binary is rebuilt that first resolution spent 50-60 s
  // (measured after a touch of an xtask source; the next took 0.6 s). A
  // touch changes no content digest, so nothing is re-keyed or rebuilt: the
  // time is resolver freshness work whose cause is not yet attributed (Task
  // 9's per-package side-module input digests, which walk cargo source
  // closures, are the first suspect). Paying it here, once, lets every case
  // keep the 5 s default whatever the file order or a -t filter selects, so
  // a 60-fold slowdown in any case still fails (9c review M8).
  beforeAll(async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    await buildSourceRootfsShellImage({ ...paths, outFile: join(root, "warm-up.vfs.zst"), sourceDateEpoch: "0" });
  }, 300_000);

  it("produces identical full shell disks from the same staged dependency outputs", async () => {
    const root = realpathSync(tempRoot());
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    const legacy = await buildSourceRootfsShellImage({
      ...paths,
      outFile: join(root, "legacy.kandelo-disk"),
      sourceDateEpoch: "0",
    });
    for (const [owner, archive] of [
      ["desktop-data", paths.desktopDataPath],
      ["desktop-data", paths.libinputQuirksPath],
      ["desktop-data", paths.xkeyboardConfigPath],
      ["espeak-ng", paths.espeakNgDataPath],
    ]) {
      writeFileSync(join(paths.dependencyRoots.get(owner)!, basename(archive)), readFileSync(archive));
    }
    const dependencies = new Map(paths.dependencyRoots);
    for (const owner of ["rootfs", "bash", "ca-certificates"]) dependencies.set(owner, root);
    const env = Object.fromEntries(Array.from(dependencies, ([owner, dir]) => [
      `WASM_POSIX_DEP_${owner.replaceAll("-", "_").toUpperCase()}_DIR`, dir,
    ]));
    const xtask = process.env.WASM_POSIX_XTASK_BIN;
    const nativePath = join(root, "native.kandelo-disk");
    const build = ["vfs-image", "build-shell", "-o", nativePath];
    const options = { cwd: repoRoot, encoding: "utf8" as const, env: { ...process.env, ...env, SOURCE_DATE_EPOCH: "0" } };
    let report: string;
    if (xtask) {
      report = execFileSync(xtask, build, options);
    } else {
      const host = /^host: (.+)$/m.exec(execFileSync("rustc", ["-vV"], { encoding: "utf8" }))![1];
      report = execFileSync("cargo", ["run", "--locked", "--quiet", "-p", "xtask", "--target", host, "--", ...build], options);
    }
    expect(fixtureDigest(readFileSync(nativePath))).toEqual(fixtureDigest(legacy));
    const filesystem = KandeloImageFs.create();
    filesystem.loadImage(legacy);
    const { eagerBytes, eagerFiles } = measureEagerContent(filesystem);
    expect(report).toMatch(new RegExp(`budget: ${eagerBytes} / \\d+ eager bytes, ${eagerFiles} / \\d+ eager files`));
  }, 120_000);

  it("classifies only the exact package-rootfs composition marker", () => {
    const sourceMetadata = {
      version: 1 as const,
      kernelAbi: ABI_VERSION,
      shellComposition: { schema: 1, kind: "package-rootfs-shell" },
    };

    expect(() => assertSourceRootfsShellMetadata(sourceMetadata)).not.toThrow();
    for (const invalid of [
      null,
      {
        ...sourceMetadata,
        shellComposition: { schema: 2, kind: "package-rootfs-shell" },
      },
      {
        ...sourceMetadata,
        shellComposition: { schema: 1, kind: "package-rootfs-shell", extra: true },
      },
    ]) {
      expect(() => assertSourceRootfsShellMetadata(invalid)).toThrow();
    }
  });

  it("allocates a browser server port independently of an occupied preview", async () => {
    const preview = createServer();
    await new Promise<void>((resolve, reject) => {
      preview.once("error", reject);
      preview.listen(0, "127.0.0.1", resolve);
    });
    try {
      const address = preview.address();
      if (address === null || typeof address === "string") throw new Error("Preview did not bind");
      const selected = await playwrightPort(undefined);
      expect(selected).not.toBe(address.port);
      const owned = createServer();
      await new Promise<void>((resolve, reject) => {
        owned.once("error", reject);
        owned.listen(selected, "127.0.0.1", resolve);
      });
      await new Promise<void>((resolve, reject) => owned.close(error => error ? reject(error) : resolve()));
    } finally {
      await new Promise<void>((resolve, reject) => preview.close(error => error ? reject(error) : resolve()));
    }
  });

  it("owns its browser server for every exact-artifact proof", () => {
    // Main now forbids reuse in every mode. Load its actual configuration
    // rather than restoring the removed helper and its permissive default.
    for (const mode of [{}, { CI: "1" }, { KANDELO_SOURCE_ROOTFS_SHELL_STRICT: "1" }]) {
      const env = { ...process.env };
      for (const key of ["CI", "KANDELO_SOURCE_ROOTFS_SHELL_STRICT", "KANDELO_PLAYWRIGHT_PORT",
        "KANDELO_ABI_STAGING_BROWSER_BASE_URL", "KANDELO_ABI_STAGING_ASSEMBLED_SITE_ROOT",
        "KANDELO_SCOPED_DEPLOYMENT_SOURCE_ONLY_ROOT"]) delete env[key];
      Object.assign(env, mode);
      const output = execFileSync(process.execPath, [
        "--import", "tsx/esm", "--input-type=module", "-e",
        'const {default: config} = await import("./playwright.config.ts");' +
        'if (!config.webServer || config.webServer.reuseExistingServer !== false)' +
        ' throw new Error("proof must own its server");' +
        'console.log("OWNED_SERVER_PASS");',
      ], { cwd: join(repoRoot, "apps/browser-demos"), env, encoding: "utf8" });
      expect(output, JSON.stringify(mode)).toContain("OWNED_SERVER_PASS");
    }
  });

  it("declares a closed source-package build graph with no bottle or network input", () => {
    const manifest = readFileSync(canonicalPackageManifest, "utf8");
    const buildToml = readFileSync(
      join(canonicalPackageRoot, "build.toml"),
      "utf8",
    );
    const wrapper = readFileSync(
      join(canonicalPackageRoot, "build-shell.sh"),
      "utf8",
    );
    const composer = readFileSync(
      join(repoRoot, "tools/xtask/src/vfs_image_build/shell.rs"),
      "utf8",
    );

    expect(readShellDependencies(canonicalPackageManifest).some(dep => dep.name === "tmux")).toBe(true);
    expect(manifest.match(/^name = "[^"]+"$/gm)).toEqual([
      'name = "shell"',
      'name = "shell"',
      'name = "cargo"',
      'name = "node"',
    ]);
    expect(buildToml).toMatch(/^commit\s*=\s*"UNPUBLISHED"$/m);
    // The integrated desktop and lazy-package metadata require revision 39
    // or later; subsequent metadata updates may advance it again.
    expect(Number(buildToml.match(/^revision\s*=\s*(\d+)$/m)?.[1]))
      .toBeGreaterThanOrEqual(39);
    expect(buildToml).not.toContain("[[git_inputs]]");
    for (const input of [
      "packages/registry/shell/source-rootfs-shell-demo.json",
      "packages/registry/shell/source-rootfs-shell-demo-profiles.json",
      "packages/registry/shell/scummvm-freeware-games.json",
      "packages/registry/shell/eager-budget.json",
      "images/vfs/lib/init/shell-manifest-files.ts",
      "images/vfs/manifests/shell",
      "scripts/check-shell-image.ts",
      "cargo:xtask",

      "web-libs/kandelo-session/src/experimental-terminal-session.ts",
      "web-libs/kandelo-session/src/demo-config.ts",
    ]) {
      expect(buildToml).toContain(`"${input}"`);
    }

    for (const name of ["ROOTFS", "BASH"]) {
      expect(wrapper).toContain(`WASM_POSIX_DEP_${name}_DIR`);
    }
    expect(wrapper).toContain("EXTENDED_DEPENDENCIES=(");
    expect(wrapper).toContain("vfs-image build-shell -o");
    expect(composer).toContain("resolver_artifacts: true");
    for (const forbidden of [
      "WASM_POSIX_BUILD_GIT_",
      "prepare-build-tools.sh",
      "npm ci",
      "curl http",
      "wget http",
    ]) {
      expect(wrapper).not.toContain(forbidden);
    }
    expect(composer).not.toContain("binary-resolver");
    expect(composer).not.toMatch(/\bfetch\s*\(/);
    expect(composer).not.toMatch(/https?:\/\//);
  });

  it("fails closed when the locked build graph drifts from MANIFEST ownership", () => {
    const root = tempRoot();
    const source = readFileSync(canonicalPackageManifest, "utf8");
    const cases = [
      {
        label: "missing",
        source: source.replace('  "nano@8.0",\n', ""),
        error: "missing: nano",
      },
      {
        label: "missing-demo-dependency",
        source: source.replace('  "ffmpeg@9.0",\n', ""),
        error: "missing: ffmpeg",
      },
      {
        label: "duplicate",
        source: source.replace(
          '  "nano@8.0",\n',
          '  "nano@8.0",\n  "nano@8.0",\n',
        ),
        error: "dependency names must be unique",
      },
      {
        label: "extra",
        source: source.replace(
          '  "nano@8.0",\n',
          '  "nano@8.0",\n  "unexpected@1.0.0",\n',
        ),
        error: "extra: unexpected",
      },
    ];

    for (const fixture of cases) {
      const manifest = join(root, `${fixture.label}.toml`);
      writeFileSync(manifest, fixture.source);
      expect(
        () => readShellDependencies(manifest),
        fixture.label,
      ).toThrow(fixture.error);
    }
  });

  // WHY THIS ASSERTS AGAINST A BUILT IMAGE: the maker account's interactive
  // identity (`/etc/profile.d/00-kandelo-shell.sh`) once shipped absent from
  // this product for weeks while a unit test calling its registrar directly
  // stayed green — the registrar was simply never reached by THIS builder, so
  // every shell-family machine showed `-bash-5.2$` instead of `kandelo$`. A
  // test that exercises a builder helper cannot catch that class of bug; only
  // reading the bytes the product actually ships can.
  //
  // The expectation is derived from `registerShellProfileScripts`, not from a
  // hand-written list, so a script added there is required here automatically.
  it("ships every /etc/profile.d script in the built image", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    const image = await buildSourceRootfsShellImage({
      ...paths,
      outFile: join(root, "profile-d.kandelo-disk"),
      sourceDateEpoch: "0",
    });
    const fs = KandeloImageFs.create();
    fs.loadImage(image);

    const expectedFs = KandeloImageFs.create();
    registerShellProfileScripts(expectedFs);
    expect(SHELL_PROFILE_SCRIPT_PATHS).toContain(
      "/etc/profile.d/00-kandelo-shell.sh",
    );
    for (const path of SHELL_PROFILE_SCRIPT_PATHS) {
      expect(text(readVfsFile(fs, path)), path).toBe(
        text(readVfsFile(expectedFs, path)),
      );
    }

    // Name the one value a user sees, so a rewrite that kept the file but
    // dropped the prompt still fails here.
    expect(
      text(readVfsFile(fs, "/etc/profile.d/00-kandelo-shell.sh")),
    ).toContain("export PS1='\\u@\\h:\\W\\$ '");
  });

  it("selects shared desktop activities from their ordinary producer packages", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    const image = await buildSourceRootfsShellImage({
      ...paths,
      selection: partialShellSelection([
        "rootfs", "bash", "ncurses", "ca-certificates", ...ROOTFS_LAZY_IDS,
        "sdl2-demo", "desktop-data", "sway", "swaybg", "foot",
        "bibata-cursor-theme", "freeciv-browser-bundle", "modeset",
        // The ScummVM computer runs the plugin engine (slice 7 Task 9).
        "scummvm", "curl", "unzip", "python-browser-bundle",
      ]),
      outFile: join(root, "graphical-partial.kandelo-disk"),
      sourceDateEpoch: "0",
    });
    const fs = KandeloImageFs.create();
    fs.loadImage(image);
    expect(() => fs.lstat("/usr/bin/sfwbar")).toThrow(/ENOENT/);
    expect(() => fs.lstat("/usr/bin/kandelo-terminal")).toThrow(/ENOENT/);
    const pageTerminal = "/usr/bin/kandelo-page-terminal";
    expect(fs.stat(pageTerminal).mode & 0o777).toBe(0o755);
    expect(fs.isPathDeferred(pageTerminal)).toBe(false);
    expect(text(readVfsFile(fs, pageTerminal)))
      .toContain("application/x-kandelo-terminal-command");
    // A request names the display its command draws on (slice 6 review
    // I3): kms for a kgpu program, which a display machine starts grouped.
    const script = text(readVfsFile(fs, pageTerminal));
    expect(pageTerminalRequest(root, script, ["--display=kms", "--title", "Imported games", "scummvm x"]))
      .toEqual({ version: 1, command: "scummvm x", title: "Imported games", display: "kms" });
    expect(pageTerminalRequest(root, script, ["--display", "fbdoom"]))
      .toEqual({ version: 1, command: "fbdoom", title: "fbdoom", display: "framebuffer" });
    expect(pageTerminalRequest(root, script, ["ls"])).toEqual({ version: 1, command: "ls", title: "ls" });
    const config = parseKandeloDemoConfig(text(readVfsFile(fs, KANDELO_DEMO_CONFIG_PATH)))!;
    expect(Object.keys(config.profiles!)).toEqual(expect.arrayContaining([
      "freeciv", "scummvm", "modeset", "sdl2",
    ]));
    // The ScummVM computer runs the plugin engine, which draws on its kgpu
    // display machine (slice 7 Task 9).
    expect(config.profiles!.scummvm?.init?.shellCommand).toBe("/usr/bin/scummvm");
    expect(() => fs.lstat("/usr/bin/scummvm-static")).toThrow(/ENOENT/);
    const deferred = fs.lazyEntries().files;
    for (const name of [
      "drascula.dat", "lure.dat", "queen.tbl", "sky.cpt", "got.gfx",
      "got.aud", "macgui.dat", "classicmacfonts.dat",
    ]) {
      const path = `/usr/share/scummvm/${name}`;
      expect(deferred.find(file => file.path === path)).toMatchObject({
        uri: `kandelo-lazy:programs/scummvm/share/scummvm/${name}`,
      });
      expect(fs.stat(path).mode & 0o777).toBe(0o644);
    }
    expect(config.profiles!.cage).toBeUndefined();
    expect(config.profiles!.sway?.runtime?.memoryGroup).toEqual({ name: "display", memory: "512M", gpu: true });
    expect(config.profiles!.labwc).toBeUndefined();
    expect(config.profiles!["sway-sfwbar"]).toBeUndefined();
  });

  it("adds the selected original even when its executable already exists in the base", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    const source = await writeRootfs(paths.rootfsPath);
    const original = Buffer.from("\0asm\x01\0\0\0");
    const sha256 = createHash("sha256").update(original).digest("hex");
    const reference = Buffer.alloc(44);
    reference.writeUInt32LE(1);
    reference.writeBigUInt64LE(BigInt(original.length), 4);
    Buffer.from(sha256, "hex").copy(reference, 12);
    const sectionName = Buffer.from("kandelo.original-program");
    const program = Buffer.concat([original, Buffer.from([0, 1 + sectionName.length + reference.length, sectionName.length]), sectionName, reference]);
    const executablePath = paths.resolveArtifact("programs/less.wasm", "less");
    writeFileSync(executablePath, program);
    const base = KandeloImageFs.create();
    base.loadImage(source.image);
    const programUri = "kandelo-lazy:preserved-base/less.wasm";
    base.registerLazyFile("/usr/bin/less", programUri, program.length, 0o755,
      createHash("sha256").update(program).digest("hex"));
    const baseImage = await base.saveImage();
    writeFileSync(paths.rootfsPath, baseImage);
    const relPath = `programs/wasm32/.originals/less/${"a".repeat(64)}/originals/less.wasm`;
    const image = await buildSourceRootfsShellImage({
      ...paths,
      resolveOriginal: (_resolverPath, dependency) => dependency === "less" ? {
        path: join(root, "originals/less.wasm"), packageName: "less", sourceArtifact: "originals/less.wasm",
        cacheKey: "a".repeat(64), relPath, size: original.length, sha256, mode: 0o444,
      } : null,
      outFile: join(root, "original.kandelo-disk"),
      sourceDateEpoch: "0",
    });
    const composed = KandeloImageFs.create();
    composed.loadImage(image);
    expect(composed.lazyEntries().files.find(entry => entry.path === "/usr/bin/less")).toMatchObject({
      uri: programUri, size: program.length,
    });
    expect(() => composed.lstat("/bin/less")).toThrow(/ENOENT/);
    const originalPath = `/usr/lib/kandelo/originals/${sha256}.wasm`;
    expect(composed.lstat(originalPath).mode & 0o7777).toBe(0o444);
    expect(composed.lazyEntries().files.find(entry => entry.path === originalPath)).toMatchObject({
      uri: `kandelo-lazy:${relPath}`, size: original.length,
    });
  });

  it("does not resolve a resident base-owned program as an undeclared dependency", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    const source = await writeRootfs(paths.rootfsPath);
    const base = KandeloImageFs.create();
    base.loadImage(source.image);
    const programPath = SHELL_LAZY_BINARY_SPECS.find(spec => spec.id === "coreutils")!.vfsPath;
    base.writeFile(programPath, Buffer.from("resident base program"), 0o755);
    writeFileSync(paths.rootfsPath, await base.saveImage());
    const dependencies: string[] = [];
    await expect(buildSourceRootfsShellImage({
      ...paths,
      resolveArtifact: (resolverPath, dependency) => {
        dependencies.push(dependency);
        return paths.resolveArtifact(resolverPath, dependency);
      },
      outFile: join(root, "resident.kandelo-disk"),
      sourceDateEpoch: "0",
    })).rejects.toThrow(`source-rootfs shell omitted production lazy utility ${programPath}`);
    expect(dependencies).not.toContain("coreutils");
  });

  it("preserves ABI, capacity, and lazy identities while adding exact image-owned files", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    const source = await writeRootfs(paths.rootfsPath);
    // READ THROUGH THE MODULE, which describes a deferred file by its ADDRESS
    // rather than by a host-side inode identity. `exportLazyEntries` reported
    // `paths`, `generation` and `dataSequence` — the multi-instance identity
    // model — and what this case checks is that the composed image still names
    // the same bodies the source did.
    const sourceFs = KandeloImageFs.create();
    sourceFs.loadImage(source.image);
    const sourceEntries = sourceFs.lazyEntries();
    const sourceLazy = sourceEntries.files
      .filter((file) => file.archiveId === 0 && file.path !== "/bin/bash")
      .map((file) => ({ path: file.path, uri: file.uri, size: file.size }));
    const sourceArchives = sourceEntries.archives.map((archive) => archive.uri);
    const firstOut = join(root, "first.kandelo-disk");
    const secondOut = join(root, "second.kandelo-disk");

    const first = await buildSourceRootfsShellImage({
      ...paths,
      outFile: firstOut,
      sourceDateEpoch: "0",
    });
    const second = await buildSourceRootfsShellImage({
      ...paths,
      outFile: secondOut,
      sourceDateEpoch: "0",
    });

    expect(first).toEqual(second);
    expect(new Uint8Array(readFileSync(firstOut))).toEqual(first);
    expect(KandeloImageFs.readImageMetadata(first)).toMatchObject({
      version: 1,
      kernelAbi: ABI_VERSION,
      createdBy: "build-source-rootfs-shell-image",
      shellComposition: {
        schema: 1,
        kind: "package-rootfs-shell",
      },
    });
    expect(() => assertSourceRootfsShellImage(firstOut)).not.toThrow();
    expect(KandeloImageFs.readImageCapacity(first).maxByteLength).toBe(
      source.maxByteLength,
    );

    const fs = KandeloImageFs.create();
    fs.loadImage(first);
    const sdkManifest = JSON.parse(new TextDecoder().decode(
      fs.readFile("/usr/share/kandelo/rust-sdk/manifest.json"),
    ));
    const cargo = SHELL_LAZY_BINARY_SPECS.find(spec => spec.id === "cargo")!;
    expect(cargo.vfsPath).toBe("/usr/libexec/cargo");
    expect(fs.readlink("/usr/bin/cargo")).toBe("/usr/bin/kandelo-rustc");
    expect(sdkManifest.components.cargo).toBe(createHash("sha256").update(
      readFileSync(paths.resolveArtifact(cargo.resolverPath, "cargo")),
    ).digest("hex"));
    expect(sdkManifest.schema).toBe(1);
    expect(sdkManifest.identity).toMatch(/^[0-9a-f]{64}$/);
    const composed = fs.lazyEntries();
    for (const path of SHELL_CA_BUNDLE.guestPaths) {
      expect(fs.stat(path)).toMatchObject({
        uid: 0, gid: 0, size: CA_FIXTURE.length, deferred: true,
      });
      expect(fs.stat(path).mode & 0o7777).toBe(0o644);
      expect(composed.files.find(file => file.path === path)).toMatchObject({
        sourcePath: path.slice(1),
        archiveId: composed.archives.find(archive => archive.uri === SHELL_CA_BUNDLE.uri)!.archiveId,
      });
    }
    expect(fs.stat(SHELL_CA_BUNDLE.guestPaths[0]).ino)
      .not.toBe(fs.stat(SHELL_CA_BUNDLE.guestPaths[1]).ino);
    const composedFiles = composed.files.map((file) =>
      ({ path: file.path, uri: file.uri, size: file.size })
    );
    for (const entry of sourceLazy) {
      expect(composedFiles).toContainEqual(entry);
    }
    for (const uri of sourceArchives) {
      expect(composed.archives.map((archive) => archive.uri)).toContain(uri);
    }
    for (const spec of SHELL_LAZY_BINARY_SPECS) {
      expect(fs.getLazyEntry(spec.vfsPath), spec.id).not.toBeNull();
    }
    expect(composed.files.find((file) => file.path === "/usr/bin/jq")).toMatchObject({
      uri: "kandelo-lazy:programs/jq.wasm",
    });
    expect(fs.stat("/usr/bin/jq").mode & 0o777).toBe(0o755);
    expect(() => fs.lstat("/bin/jq")).toThrow(/ENOENT/);
    expect(composed.files.find((file) => file.path === "/usr/bin/php")).toMatchObject({
      uri: "kandelo-lazy:programs/php/php.wasm",
    });
    expect(fs.stat("/usr/bin/php").mode & 0o777).toBe(0o755);
    expect(() => fs.lstat("/bin/php")).toThrow(/ENOENT/);
    expect(composed.archives.map((archive) => archive.uri))
      .toContain("kandelo-lazy:programs/wasm32/composer.zip");
    expect(() => fs.lstat("/bin/composer")).toThrow(/ENOENT/);
    // Each FFmpeg command keeps its guest path and executable mode. Its
    // deferred entry binds to the corresponding sealed Zstandard download.
    for (const id of ["ffmpeg", "ffprobe", "ffplay"]) {
      const producer = "ffmpeg-browser-bundle";
      const resolverPath = `programs/wasm32/${producer}/${id}.wasm.zst`;
      const member = `bin/${id}`;
      const guestPath = `/usr/${member}`;
      const uri = `kandelo-lazy:${resolverPath}`;
      expect(SHELL_LAZY_ARCHIVE_SPECS.find(spec => spec.id === id), id).toMatchObject({
        dependency: producer,
        resolverPath,
        manifest: { format: "zstd", member },
      });
      const archive = composed.archives.find(entry => entry.uri === uri);
      expect(archive, id).toBeDefined();
      expect(Buffer.from(archive!.digest).toString("hex")).toBe(
        fixtureDigest(readFileSync(paths.resolveArtifact(resolverPath, producer))),
      );
      expect(composed.files.find(file => file.path === guestPath)).toMatchObject({
        archiveId: archive!.archiveId,
        sourcePath: guestPath.slice(1),
        size: sdkFixture.ordinary.length,
      });
      expect(fs.stat(guestPath)).toMatchObject({ deferred: true });
      expect(fs.stat(guestPath).mode & 0o777).toBe(0o755);
    }
    for (const spec of SHELL_LAZY_ARCHIVE_SPECS) {
      expect(
        composed.archives.some((archive) => archive.uri === spec.archiveUrl),
        spec.id,
      ).toBe(true);
    }
    const nodeAssets = new Map(SHELL_LAZY_ARCHIVE_SPECS.filter(spec => spec.dependency === "node-browser-bundle")
      .map(spec => [fixtureMember(spec), composed.archives.find(archive => archive.uri === spec.archiveUrl)!.archiveId]));
    expect(new Set(nodeAssets.values()).size).toBe(3);
    for (const [member, archiveId] of nodeAssets) {
      expect(composed.files.find(file => file.path === `/usr/${member}`)).toMatchObject({ archiveId });
    }
    expect(fs.readlink("/usr/bin/node")).toBe("spidermonkey-node");
    expect(fs.readlink("/usr/bin/npm")).toBe("../lib/npm/bin/npm-cli.js");
    const harper = SHELL_LAZY_ARCHIVE_SPECS.find(spec => spec.id === "harper")!;
    const harperArchive = composed.archives.find(archive => archive.uri === harper.archiveUrl)!;
    for (const name of ["harper-cli", "harper-ls"]) {
      expect(composed.files.find(file => file.path === `/usr/bin/${name}`)).toMatchObject({
        archiveId: harperArchive.archiveId, sourcePath: `bin/${name}`,
      });
      expect(fs.stat(`/usr/bin/${name}`).mode & 0o777).toBe(0o755);
    }
    expect(fs.isPathDeferred("/bin/bash")).toBe(false);
    expect(fs.isPathDeferred("/bin/sh")).toBe(false);
    expect(fs.stat("/bin/bash").ino).toBe(fs.stat("/bin/sh").ino);
    expect(fs.readlink("/bin/sh")).toBe("/bin/bash");
    expect(readVfsFile(fs, "/bin/bash")).toEqual(
      new Uint8Array(readFileSync(paths.bashPath)),
    );
    expect(readVfsFile(fs, "/bin/bash")).toEqual(
      new Uint8Array(readFileSync(paths.bashPath)),
    );
    expect(
      composed.files.find((file) => file.path === "/bin/grep"),
    ).toMatchObject({
      uri: "binaries/programs/wasm32/grep/grep.wasm",
      size: sdkFixture.ordinary.length,
    });
    // WHY: every program the shell adds is a lazy file the image itself
    // declares -- path, size, mode and package-relative URL -- so it is
    // self-describing without costing every visitor the program's bytes.
    // (sdl2 and espeak-ng were once fetched by the page and written into the
    // image at browser boot; the image must not depend on that.)
    for (const [guest, url] of [
      ["/usr/libexec/fbdoom", "kandelo-lazy:programs/fbdoom/fbdoom.wasm"],
      ["/usr/bin/modeset", "kandelo-lazy:programs/modeset/modeset.wasm"],
      ["/usr/bin/sdl2", "kandelo-lazy:programs/sdl2-demo/sdl2.wasm"],
      ["/usr/bin/espeak-ng", "kandelo-lazy:programs/espeak-ng/espeak-ng.wasm"],
    ]) {
      const spec = SHELL_LAZY_BINARY_SPECS.find((entry) => entry.vfsPath === guest);
      expect(spec, guest).toBeDefined();
      // `getLazyEntry` answers only "is this a URL-backed lazy file"; the
      // address the image records comes from the writer's own inventory.
      expect(fs.getLazyEntry(guest), guest).toMatchObject({
        size: sdkFixture.ordinary.length,
      });
      expect(
        fs.lazyEntries().files.find((file) => file.path === guest),
        guest,
      ).toMatchObject({ uri: url, size: sdkFixture.ordinary.length });
      expect(fs.stat(guest).mode & 0o777, guest).toBe(0o755);
    }
    // The shared desktop panel must arrive through its one package closure,
    // including its built-in menu configuration and executable terminal helper.
    for (const [artifact, guest, mode] of [
      ["sfwbar.wasm", "/usr/bin/sfwbar", 0o755],
      ["sfwbar.config", "/etc/xdg/sfwbar/sfwbar.config", 0o644],
      ["sway.config", "/etc/xdg/sfwbar/sway.config", 0o644],
      ["winops.widget", "/etc/xdg/sfwbar/winops.widget", 0o644],
      ["kandelo-sfwbar", "/usr/bin/kandelo-sfwbar", 0o755],
      ["kandelo-terminal", "/usr/bin/kandelo-terminal", 0o755],
      ["kandelo-terminal.desktop", "/usr/share/applications/kandelo-terminal.desktop", 0o644],
      ["scummvm.desktop", "/usr/share/applications/scummvm.desktop", 0o644],
    ] as const) {
      const spec = SHELL_LAZY_BINARY_SPECS.find(entry => entry.vfsPath === guest)!;
      expect(spec, guest).toBeDefined();
      expect(shellLazySpecDependency(spec), guest).toBe("sfwbar");
      expect(fs.lazyEntries().files.find(file => file.path === guest), guest)
        .toMatchObject({ uri: `kandelo-lazy:programs/sfwbar/${artifact}` });
      expect(fs.stat(guest).mode & 0o777, guest).toBe(mode);
    }
    // The page publisher must not overwrite SFWBar's deferred Foot launcher.
    const pageTerminal = "/usr/bin/kandelo-page-terminal";
    expect(fs.stat(pageTerminal).mode & 0o777).toBe(0o755);
    expect(fs.isPathDeferred(pageTerminal)).toBe(false);
    expect(text(readVfsFile(fs, pageTerminal)))
      .toContain("application/x-kandelo-terminal-command");
    // Start-menu entries must name programs actually installed in this image,
    // including a native Wayland client rather than a nonexistent package name.
    for (const desktop of ["kandelo-terminal", "scummvm"]) {
      const source = readFileSync(join(repoRoot,
        `packages/registry/sfwbar/config/${desktop}.desktop`), "utf8");
      const executable = source.match(/^Exec=(\S+)/m)?.[1];
      expect(executable, desktop).toBeDefined();
      expect(fs.stat(executable!).mode & 0o111, `${desktop} executable`).not.toBe(0);
    }
    // Fixed guest paths retain real metadata without downloading optional
    // voice data. The serialized image must retain the exact ZIP identity.
    expect(fs.isPathDeferred("/usr/share/espeak-ng-data/en_dict")).toBe(true);
    expect(fs.stat("/usr/share/espeak-ng-data/en_dict").size).toBe(
      "espeak voice data fixture".length,
    );
    for (const spec of SHELL_LAZY_DATA_ARCHIVE_SPECS) {
      const source = spec.id === "ca-certificates" ? paths.caBundlePath
        : spec.id === "desktop-data" ? paths.desktopDataPath
        : spec.id === "cursor-theme" ? paths.resolveArtifact(spec.resolverPath, spec.dependency)
        : spec.id === "xkeyboard-config" ? paths.xkeyboardConfigPath : paths.espeakNgDataPath;
      const bytes = readFileSync(source);
      const archive = composed.archives.find(({ uri }) => uri === spec.archiveUrl);
      expect(composed.files.some(file => file.archiveId === archive?.archiveId), spec.id).toBe(true);
      expect(archive)
        .toMatchObject({
          bytes: bytes.byteLength,
          digest: new Uint8Array(createHash("sha256").update(bytes).digest()),
        });
    }
    // DOS support uses package-owned lazy files, including executable mode
    // for the shell launcher and read-only mode for its catalog/notices.
    for (const path of ["/usr/bin/dosbox-pure", "/usr/bin/dos-play"])
      expect(fs.stat(path).mode & 0o777).toBe(0o755);
    expect(fs.stat("/usr/share/dos-play/games.tsv").mode & 0o777).toBe(0o644);

    // The ScummVM machine's dock actions run this script, so it must be an
    // eager executable, and every game it can fetch must be pinned in the
    // catalog it reads: an unverified download would let a changed file
    // start as the game.
    const play = text(readVfsFile(fs, "/usr/bin/scummvm-play"));
    expect(fs.stat("/usr/bin/scummvm-play").mode & 0o777).toBe(0o755);
    expect(play).toContain("sha256sum -c -");
    const catalog = loadScummvmFreewareCatalog();
    const catalogRows = text(
      readVfsFile(fs, "/usr/share/scummvm-play/games.tsv"),
    ).trimEnd().split("\n").map((line) => line.split("\t"));
    expect(catalogRows).toEqual(catalog.games.map((game) => [
      game.id,
      String(game.bytes),
      formatDownloadSize(game.bytes),
      game.sha256,
      game.url,
      game.title,
    ]));
    // The dock menu offers exactly the catalog, so no entry names a game the
    // machine cannot fetch.
    const bakedDemo = parseKandeloDemoConfig(
      text(readVfsFile(fs, KANDELO_DEMO_CONFIG_PATH)),
    )!;
    expect(resolveDemoInit(bakedDemo, "dos-games")).toEqual({
      shellCommand: "/usr/bin/dos-play keen1",
    });
    const dosMenu = resolveDemoDockActions(bakedDemo, "dos-games")
      .find(action => action.id === "games");
    const dosIds = readFileSync(join(repoRoot, "packages/registry/dosbox-pure/games.tsv"), "utf8")
      .trim().split("\n").map(line => line.split("\t")[0]);
    expect(dosMenu && "menu" in dosMenu ? dosMenu.menu.map(entry => entry.id).sort() : [])
      .toEqual(dosIds.sort());
    const scummvmMenu = resolveDemoDockActions(bakedDemo, "scummvm")
      .find((action) => action.id === "freeware");
    expect(scummvmMenu && "menu" in scummvmMenu ? scummvmMenu.menu : null)
      .toEqual(scummvmFreewareMenuEntries(catalog));
    // Ctrl+C at the machine's terminal must stop ScummVM itself. The wrapper's
    // supervisor runs the engine in the background, where POSIX has SIGINT
    // ignored, so it must forward it or the old engine keeps the display.
    const scummvmWrapper = text(readVfsFile(fs, "/usr/bin/scummvm"));
    expect(scummvmWrapper).toContain(
      `trap 'kill -TERM "$engine" 2>/dev/null; wait "$engine"; rm -f "$pidfile"; exit 130' INT TERM`,
    );
    expect(scummvmWrapper).toContain("supervise /run/user/1000/scummvm-launch.pid");
    // The game machines' exchange rules and handlers: rule files root-owned
    // and not group- or world-writable (kxchgd refuses others), handlers
    // executable.
    for (const ruleName of ["50-doom-wad", "50-quake-pak", "60-game-content"]) {
      const rule = fs.stat(`/etc/kandelo/exchange-handlers.d/${ruleName}.handler`);
      expect([rule.uid, rule.mode & 0o777], ruleName).toEqual([0, 0o644]);
      const handler = text(readVfsFile(fs, `/etc/kandelo/exchange-handlers.d/${ruleName}.handler`))
        .match(/^run (\S+)$/m)![1]!;
      expect(fs.stat(handler).mode & 0o777, handler).toBe(0o755);
    }
    // The game launchers and exchange handlers are lazy files their packages
    // ship, fetched on first use; only the rules above are eager.
    for (const [path, mode, uri] of [
      ["/usr/bin/fbdoom", 0o755, "programs/fbdoom/fbdoom-wrapper"],
      ["/usr/bin/doom-launch", 0o755, "programs/fbdoom/doom-launch"],
      ["/usr/bin/doom-activity", 0o755, "programs/fbdoom/doom-activity"],
      ["/usr/libexec/kandelo/doom-load-wad", 0o755, "programs/fbdoom/doom-load-wad"],
      ["/usr/bin/quake", 0o755, "programs/tyrquake/quake-launch"],
      ["/usr/bin/quake-data", 0o755, "programs/tyrquake/quake-data"],
      ["/usr/bin/quake-activity", 0o755, "programs/tyrquake/quake-activity"],
      ["/usr/libexec/kandelo/quake-load-pak", 0o755, "programs/tyrquake/quake-load-pak"],
      ["/usr/bin/retro-run", 0o755, "programs/retro-emulators/bin/retro-run"],
      ["/usr/libexec/kandelo/retro-load-rom", 0o755, "programs/retro-emulators/libexec/retro-load-rom"],
      ["/usr/bin/game-play", 0o755, "programs/game-import/game-play"],
      ["/usr/libexec/kandelo/game-import", 0o755, "programs/game-import/game-import"],
      ["/usr/libexec/kandelo/game-import.py", 0o644, "programs/game-import/game-import.py"],
    ] as const) {
      expect(fs.isPathDeferred(path), path).toBe(true);
      expect(fs.stat(path).mode & 0o777, path).toBe(mode);
      expect(composed.files.find((file) => file.path === path)?.uri, path).toContain(uri);
    }
    // Doom's wrapper seeds a missing user config with the full-width view
    // and execs the lazy engine, so the engine stays the display's owner.
    const fbdoomWrapper = readFileSync(join(repoRoot, "packages/registry/fbdoom/fbdoom-wrapper"), "utf8");
    expect(fbdoomWrapper).toContain(`printf 'screenblocks 10\\n' > "$HOME/.fdoom.tar/default.cfg"`);
    expect(fbdoomWrapper).toContain('exec /usr/libexec/fbdoom "$@"');
    // The DOOM and Quake wrappers carry a copy of the shell's supervisor.
    const scummvm = readFileSync(join(repoRoot, "images/vfs/manifests/shell/files/usr/bin/scummvm"), "utf8");
    const supervisor = scummvm.match(/^supervise\(\) \{\n[\s\S]*?^\}\n/m);
    expect(supervisor).not.toBeNull();
    for (const wrapper of ["fbdoom/doom-launch", "tyrquake/quake-launch"]) {
      expect(readFileSync(join(repoRoot, "packages/registry", wrapper), "utf8"), wrapper)
        .toContain(supervisor![0]);
    }
    // Retired desktop programs and launchers are absent, not hidden entries
    // that retain their build dependencies.
    for (const name of ["wldesktop", "omarchydesktop", "wlcompositor", "wlterm", "wlclock", "wlpaint", "klauncher", "notify-send", "kclipd", "labwc", "quickshell", "qtgallery", "dbus-daemon"]) {
      expect(() => fs.lstat("/usr/bin/"+name),name).toThrow(/ENOENT/);
    }
    // Desktop paths exist at boot; their contents wait for the first read.
    for (const [path, content] of [
      ["/usr/share/kandelo/sway/config", "# Sway configuration\n"],
      ["/usr/share/kandelo/fonts/fonts.conf", "# Font configuration\n"],
    ]) {
      expect(fs.isPathDeferred(path), path).toBe(true);
      expect(fs.stat(path).size, path).toBe(content.length);
    }
    expect(
      text(readVfsFile(fs, "/usr/share/libinput/10-generic-keyboard.quirks")),
    ).toBe("[Generic Keyboard]\n");
    // The keymap data is libxkbcommon's compiled-in root, but only Wayland
    // programs read it: the path exists at boot with its real size, and its
    // bytes wait for the first read instead of growing every shell boot.
    expect(fs.isPathDeferred("/usr/share/X11/xkb/rules/evdev")).toBe(true);
    expect(fs.stat("/usr/share/X11/xkb/rules/evdev").size).toBe(
      "! model = keycodes\n".length,
    );
    // Assert byte-for-byte equality against the tracked source for one
    // image shader and one sound shader: a loose "non-empty" check would
    // pass for a truncated or stubbed preset, which is exactly the kind of
    // silent corruption this composer must not introduce when it moves
    // these files off the browser's Vite ?raw import path.
    for (const shaderPath of [
      "image/plasma.frag",
      "sound/chord.frag",
    ]) {
      const expected = readFileSync(
        join(repoRoot, "programs/sdl2/presets", shaderPath),
        "utf8",
      );
      expect(
        text(readVfsFile(fs, `/usr/share/shaders/${shaderPath}`)),
        shaderPath,
      ).toBe(expected);
    }
    for (const shaderPath of [
      "/usr/share/shaders/image/plasma.frag",
      "/usr/share/shaders/image/audio_bars.frag",
      "/usr/share/shaders/image/tunnelwisp.frag",
      "/usr/share/shaders/sound/tunnelwisp.frag",
      "/usr/share/shaders/sound/sine.frag",
      "/usr/share/shaders/sound/fm_bell.frag",
      "/usr/share/shaders/sound/noise_sweep.frag",
      "/usr/share/shaders/sound/chord.frag",
    ]) {
      expect(readVfsFile(fs, shaderPath).length, shaderPath).toBeGreaterThan(0);
    }
    expect(text(readVfsFile(fs, "/etc/gitconfig"))).toContain(
      "defaultBranch = main",
    );
    expect(text(readVfsFile(fs, "/etc/profile"))).toContain("NETHACKOPTIONS");
    // The image turns page JavaScript on for ELinks; upstream's default is
    // off, so losing this file would silently disable the QuickJS engine the
    // elinks package is built with.
    const elinksConf = text(readVfsFile(fs, "/etc/elinks/elinks.conf"));
    expect(elinksConf).toContain("set ecmascript.enable = 1");
    // 24-bit color keeps ELinks's menus readable under themes that recolor
    // the 16 base palette entries (the default Kandelo theme does).
    expect(elinksConf).toContain("set terminal.xterm-256color.colors = 4");
    // NetHack's shared playground, installed as Debian and Fedora do: group
    // `games` owns the state and the set-group-ID binary is the only writer.
    const games = text(readVfsFile(fs, "/etc/group"))
      .split("\n")
      .find((line) => line.startsWith("games:"));
    expect(games).toBe("games:x:60:");
    expect(fs.stat("/usr/bin/nethack")).toMatchObject({ uid: 0, gid: 60 });
    expect(fs.stat("/usr/bin/nethack").mode & 0o7777).toBe(0o2755);
    for (const dir of ["/var/games/nethack", "/var/games/nethack/save"]) {
      expect(fs.stat(dir), dir).toMatchObject({ uid: 0, gid: 60 });
      expect(fs.stat(dir).mode & 0o7777, dir).toBe(0o2775);
    }
    for (const name of ["perm", "record", "logfile", "xlogfile"]) {
      const file = `/var/games/nethack/${name}`;
      expect(fs.stat(file), file).toMatchObject({ uid: 0, gid: 60 });
      expect(fs.stat(file).mode & 0o7777, file).toBe(0o664);
    }
    expect(() => fs.stat("/home/.nethack")).toThrow();

    // Static shareware archive and mutable game data have separate owners.
    // The wrapper and exchange handler write only to the maker-owned game dir.
    expect(fs.stat("/usr/share/quake").mode & 0o777).toBe(0o755);
    expect(fs.stat("/usr/share/quake").uid).toBe(0);
    expect(fs.stat("/var/games/quake/id1").mode & 0o777).toBe(0o755);
    expect(fs.stat("/var/games/quake/id1").uid).toBe(1000);

    const terminalSessionBytes = readVfsFile(
      fs,
      EXPERIMENTAL_TERMINAL_SESSION_PATH,
    );
    expect(parseExperimentalTerminalSession(text(terminalSessionBytes))).toMatchObject({
      initial: { path: "/bin/login", uid: 0, gid: 0 },
      afterExit: { path: "/bin/login", uid: 0, gid: 0 },
    });
    const demoBytes = readVfsFile(fs, KANDELO_DEMO_CONFIG_PATH);
    const demo = parseKandeloDemoConfig(text(demoBytes));
    expect(demo).not.toBeNull();
    validateKandeloDemoConfig(demo!);
    expect(resolveDemoInit(demo!, "shell")).toBeNull();
    // DOOM runs under its supervising launcher, which plays a WAD sent to the
    // machine and otherwise the shareware one.
    expect(resolveDemoInit(demo!, "doom")).toEqual({
      shellCommand: "/usr/bin/doom-launch",
    });
    const doomLaunch = readFileSync(join(repoRoot, "packages/registry/fbdoom/doom-launch"), "utf8");
    expect(doomLaunch).toContain("wad=/usr/share/doom/doom1.wad");
    // The engine reads the keyboard from the terminal the supervisor saved
    // on fd 3, not the /dev/null a background command would get.
    expect(doomLaunch).toContain("exec 3<&0");
    expect(doomLaunch).toContain('/usr/bin/fbdoom -iwad "$wad" "$@" <&3 3<&- &');
    expect(resolveDemoPresentation(demo!, "doom")?.touchControls).toBe(true);
    expect(resolveDemoPresentation(demo!, "doom")?.runningPrimary).toEqual([
      "framebuffer",
      "terminal",
      "syslog",
    ]);
    expect(resolveDemoAssets(demo!, "doom")).toEqual([
      {
        path: "/usr/share/doom/doom1.wad",
        url: DOOM_WAD_URL,
        sha256: DOOM_WAD_SHA256,
        mode: 0o644,
      },
    ]);
    expect(resolveDemoInit(demo!, "love")).toEqual({
      shellCommand: "/usr/bin/love /usr/share/love/examples/pong",
    });
    const loveProfile = demo!.profiles!.love;
    // A KMS computer since slice 7 Task 7: LÖVE links the kgpu driver.
    expect(loveProfile.runtime?.features).toEqual(["kms", "evdev-input"]);
    expect(loveProfile.runtime?.memoryGroup).toEqual({ name: "display", memory: "512M", gpu: true });
    // SDL now uses the shared KMS cursor rather than a browser pointer.
    expect(loveProfile.presentation?.hostPointer).toBeUndefined();
    expect(loveProfile.dockActions).toEqual([{
      id: "games", label: "Games",
      description: "Start the selected game. Enable audio to hear sound.",
      menu: [
        ["pong", "Pong"], ["snake", "Snake"], ["breakout", "Breakout"],
        ["asteroids", "Asteroids"], ["bytepath", "BYTEPATH"], ["snkrx", "SNKRX"],
      ].map(([id, label]) => ({id, label, restart: `/usr/bin/love /usr/share/love/examples/${id}`})),
    }]);
    expect(composed.files.find((file) => file.path === "/usr/bin/love")?.uri)
      .toContain("programs/love/love.wasm");
    const loveArchive = composed.archives.find(
      (archive) => archive.uri === "kandelo-lazy:programs/love/share/love-examples.zip",
    );
    expect(loveArchive).toBeDefined();
    expect(composed.files.some((file) => file.archiveId === loveArchive!.archiveId)).toBe(true);

    expect(resolveDemoInit(demo!, "quake")).toEqual({
      shellCommand: "/usr/bin/quake",
    });
    expect(resolveDemoPresentation(demo!, "quake")?.touchControls).toBe(true);
    expect(resolveDemoPresentation(demo!, "quake")?.runningPrimary).toEqual([
      "framebuffer",
      "terminal",
      "syslog",
    ]);
    expect(resolveDemoAssets(demo!, "quake")).toEqual([
      {
        path: "/usr/share/quake/quake106.zip",
        url: QUAKE_ZIP_URL,
        sha256: QUAKE_ZIP_SHA256,
        mode: 0o644,
      },
    ]);
    expect(resolveDemoInit(demo!, "ffmpeg-fbdev")).toEqual({
      shellCommand:
        "/usr/bin/ffmpeg -nostdin -re -f lavfi -i testsrc=duration=60:size=320x240:rate=10 " +
        "-f lavfi -i sine=duration=60 -map 0:v -pix_fmt bgra -f fbdev /dev/fb0 " +
        "-map 1:a -f oss /dev/dsp",
    });
    expect(resolveDemoPresentation(demo!, "ffmpeg-fbdev")?.runningPrimary).toEqual([
      "framebuffer",
      "terminal",
      "syslog",
    ]);
    // The profile command runs through the machine's shell, so the filter
    // graph's ';' and '[...]' are quoted.
    expect(resolveDemoInit(demo!, "ffplay")).toEqual({
      shellCommand:
        "/usr/bin/ffplay -autoexit -f lavfi " +
        "'testsrc=duration=60:size=320x240:rate=10[out0];sine=duration=60[out1]'",
    });
    expect(resolveDemoPresentation(demo!, "ffplay")?.runningPrimary).toEqual([
      "kms",
      "terminal",
      "syslog",
    ]);
    expect(resolveDemoInit(demo!, "modeset")).toEqual({
      shellCommand: "/usr/bin/modeset",
    });
    expect(resolveDemoPresentation(demo!, "modeset")?.runningPrimary).toEqual([
      "kms",
      "terminal",
      "syslog",
    ]);
  });

  it("keeps native Swaybar separate from the explicit panel sessions", () => {
    const source = JSON.parse(readFileSync(join(repoRoot,
      "packages/registry/shell/source-rootfs-shell-demo-profiles.json"), "utf8"));
    const ordinary = JSON.parse(readFileSync(join(repoRoot,
      "packages/registry/shell/source-rootfs-shell-demo.json"), "utf8"));
    for (const id of ["cage", "sway", "sway-sfwbar", "wayland", "labwc", "omarchy"]) {
      expect(ordinary.profiles[id]).toBeUndefined();
    }
    expect(Object.keys(source.profiles)).toEqual(expect.arrayContaining(["cage", "sway", "sway-sfwbar"]));
    for (const id of ["cage", "sway", "sway-sfwbar"]) expect(source.profiles[id].runtime.memoryGroup).toEqual({ name: "display", memory: "512M", gpu: true });
    const sway = source.profiles.sway.init.shellCommand;
    expect(sway).toContain("/usr/bin/sway -c /usr/share/kandelo/sway/config");
    expect(sway).not.toContain("sfwbar");
    const panel = source.profiles["sway-sfwbar"].init.shellCommand;
    expect(panel).toContain("/usr/bin/sway -c /etc/xdg/sfwbar/sway.config");
    for (const retired of ["wayland", "labwc", "omarchy"]) expect(source.profiles[retired]).toBeUndefined();
    for (const id of ["sway-sfwbar"]) {
      expect(source.profiles[id].identity.summary).toContain("Start");
      expect(source.profiles[id].identity.summary).toMatch(/task list/);
      expect(source.profiles[id].identity.summary).toContain("clock");
    }
    expect(source.profiles.sway.requires).toEqual([
      "sway", "swaybg", "foot", "desktop-data", "bibata-cursor-theme",
    ]);
    expect(new Set(source.profiles["sway-sfwbar"].requires)).toEqual(new Set([
      ...source.profiles.sway.requires, "sfwbar",
    ]));
  });

  it("treats structurally identical package-owned profiles as one shared contract", () => {
    const root = tempRoot();
    const packageDemoPath = join(
      repoRoot,
      "packages/registry/shell/source-rootfs-shell-demo.json",
    );
    const overlay = JSON.parse(
      readFileSync(
        join(
          repoRoot,
          "packages/registry/shell/source-rootfs-shell-demo-profiles.json",
        ),
        "utf8",
      ),
    );
    const base = JSON.parse(readFileSync(packageDemoPath, "utf8"));
    // Every overlay profile (doom, quake, modeset, scummvm, ...) becomes a
    // base-owned twin, so the overlay adds nothing new.
    for (const [name, profile] of Object.entries(overlay.profiles)) {
      base.profiles[name] = profile;
    }
    const basePath = join(root, "base-with-owned-profiles.json");
    writeFileSync(basePath, JSON.stringify(base));
    const reverseObjectKeys = (value: unknown): unknown => {
      if (Array.isArray(value)) return value.map(reverseObjectKeys);
      if (typeof value !== "object" || value === null) return value;
      return Object.fromEntries(
        Object.entries(value)
          .reverse()
          .map(([key, entry]) => [key, reverseObjectKeys(entry)]),
      );
    };
    const reorderedOverlayPath = join(root, "reordered-overlay.json");
    writeFileSync(
      reorderedOverlayPath,
      JSON.stringify(reverseObjectKeys(overlay)),
    );

    const composed = text(
      composeSourceRootfsDemoConfig(basePath, reorderedOverlayPath),
    );

    // The base entries remain authoritative even when equivalent package
    // overlay JSON uses different formatting and object-key order.
    expect(composed).toBe(`${JSON.stringify(base, null, 2)}\n`);
  });

  it("pins the KMS computers to the KMS display (Task 4 review m6; slice 7 review I4)", () => {
    const root = tempRoot();
    const overlayPath = join(repoRoot, "packages/registry/shell/source-rootfs-shell-demo-profiles.json");
    for (const id of SOURCE_ROOTFS_KMS_PROFILES) {
      for (const where of ["base", "overlay"] as const) {
        const base = JSON.parse(readFileSync(join(repoRoot, "packages/registry/shell/source-rootfs-shell-demo.json"), "utf8"));
        const overlay = JSON.parse(readFileSync(overlayPath, "utf8"));
        const owner = where === "base" ? base : overlay;
        if (owner.profiles[id] === undefined) continue;
        // Off the KMS display, which validation accepts on a machine that
        // declares a memory group.
        owner.profiles[id].runtime.features = ["framebuffer", "evdev-input"];
        const basePath = join(root, `base-${id}.json`), mutatedOverlay = join(root, `overlay-${id}.json`);
        writeFileSync(basePath, JSON.stringify(base));
        writeFileSync(mutatedOverlay, JSON.stringify(overlay));
        expect(() => composeSourceRootfsDemoConfig(basePath, mutatedOverlay), `${id} in the ${where}`)
          .toThrow(`source-rootfs profile ${id} must draw on the KMS display in the image's display group`);
      }
    }
  });

  // Every computer is a kgpu display machine (the Rust GPU switch): a KMS
  // computer runs its programs in the image's display group, and no profile
  // names a retired runtime feature.
  it("every_kms_profile_is_grouped (Task 9 review M7)", () => {
    const basePath = join(repoRoot, "packages/registry/shell/source-rootfs-shell-demo.json");
    const overlayPath = join(repoRoot, "packages/registry/shell/source-rootfs-shell-demo-profiles.json");
    for (const source of [basePath, overlayPath]) {
      const raw = readFileSync(source, "utf8");
      for (const retired of ["kgpu-display", "kms-gl-scanout"]) expect(raw, source).not.toContain(`"${retired}"`);
    }
    const composed = parseKandeloDemoConfig(text(composeSourceRootfsDemoConfig(basePath, overlayPath)))!;
    const kmsComputers = Object.keys(composed.profiles ?? {})
      .filter(id => resolveDemoRuntime(composed, id).features.includes("kms"));
    for (const id of kmsComputers) expect(resolveDemoRuntime(composed, id).memoryGroup, id).toEqual({ name: "display", memory: "512M", gpu: true });
    // No other profile declares a group, so a computer booted from any
    // profile starts its KMS Activities in that one group.
    for (const id of Object.keys(composed.profiles ?? {})) {
      expect(resolveDemoRuntime(composed, id).memoryGroup !== undefined, id).toBe(kmsComputers.includes(id));
      expect(machineMemoryGroup(composed, id), id).toEqual({ name: "display", memory: "512M", gpu: true });
    }
    expect([...kmsComputers].sort()).toEqual([...SOURCE_ROOTFS_KMS_PROFILES].sort());
    // An eleventh GL computer that nobody pinned (a package-owned base
    // profile, as sdl2 is) is refused at composition.
    const base = JSON.parse(readFileSync(basePath, "utf8"));
    base.profiles["new-gl-computer"] = JSON.parse(JSON.stringify(base.profiles.sdl2));
    const mutated = join(tempRoot(), "base-unpinned.json");
    writeFileSync(mutated, JSON.stringify(base));
    expect(() => composeSourceRootfsDemoConfig(mutated, overlayPath))
      .toThrow("source-rootfs profile new-gl-computer draws on the KMS display but is not in "
        + "SOURCE_ROOTFS_KMS_PROFILES");
  });

  it("refuses a KMS computer that drops the memory group (Task 5 review m5)", () => {
    // The other branch of the pin: a profile, the base-owned sdl2 one
    // included, that still draws on the KMS display but declares no memory
    // group, or one the GPU does not serve. Validation refuses it, with its
    // own message, before composition's own check (whose message the
    // feature case above pins). A group the GPU serves that is not the
    // image's display group passes validation and is refused by the pin.
    const root = tempRoot();
    const overlayPath = join(repoRoot, "packages/registry/shell/source-rootfs-shell-demo-profiles.json");
    let checked = 0;
    for (const id of SOURCE_ROOTFS_KMS_PROFILES) {
      for (const where of ["base", "overlay"] as const) {
        const base = JSON.parse(readFileSync(join(repoRoot, "packages/registry/shell/source-rootfs-shell-demo.json"), "utf8"));
        const overlay = JSON.parse(readFileSync(overlayPath, "utf8"));
        const owner = where === "base" ? base : overlay;
        if (owner.profiles[id] === undefined) continue;
        expect(owner.profiles[id].runtime.features).toContain("kms");
        const declared = owner.profiles[id].runtime.memoryGroup;
        const basePath = join(root, `base-nogroup-${id}.json`), mutatedOverlay = join(root, `overlay-nogroup-${id}.json`);
        const compose = () => {
          writeFileSync(basePath, JSON.stringify(base));
          writeFileSync(mutatedOverlay, JSON.stringify(overlay));
          return composeSourceRootfsDemoConfig(basePath, mutatedOverlay);
        };
        delete owner.profiles[id].runtime.memoryGroup;
        expect(compose, `${id} in the ${where}`).toThrow(/"kms" requires profiles\.[\w-]+\.runtime\.memoryGroup with "gpu": true/);
        owner.profiles[id].runtime.memoryGroup = { name: declared.name, memory: declared.memory };
        expect(compose, `${id} in the ${where}, without the GPU`).toThrow(/"kms" requires profiles\.[\w-]+\.runtime\.memoryGroup with "gpu": true/);
        owner.profiles[id].runtime.memoryGroup = { ...declared, name: "other" };
        expect(compose, `${id} in the ${where}, in another group`)
          .toThrow(`source-rootfs profile ${id} must draw on the KMS display in the image's display group`);
        checked++;
      }
    }
    // sdl2 from the base, and the overlay profiles.
    expect(checked).toBe(SOURCE_ROOTFS_KMS_PROFILES.length);
  });

  it("adds an image-owned overlay profile that is absent from the base", () => {
    const root = tempRoot();
    const base = JSON.parse(readFileSync(
      join(repoRoot, "packages/registry/shell/source-rootfs-shell-demo.json"),
      "utf8",
    ));
    const overlay = JSON.parse(readFileSync(
      join(
        repoRoot,
        "packages/registry/shell/source-rootfs-shell-demo-profiles.json",
      ),
      "utf8",
    ));
    const expectedDoom = overlay.profiles.doom;
    const basePath = join(root, "base-without-doom.json");
    writeFileSync(basePath, JSON.stringify(base));
    const overlayPath = join(
      repoRoot,
      "packages/registry/shell/source-rootfs-shell-demo-profiles.json",
    );

    const composed = parseKandeloDemoConfig(
      text(composeSourceRootfsDemoConfig(basePath, overlayPath)),
    );

    expect(composed).not.toBeNull();
    expect(composed!.profiles?.doom).toEqual(expectedDoom);
    expect(composed!.profiles?.modeset).toEqual(overlay.profiles.modeset);
    expect(composed!.profiles?.shell).toEqual(base.profiles.shell);
  });

  const profileDriftCases: Array<{
    label: string;
    mutate: (overlay: SourceRootfsDemoOverlayFixture) => void;
  }> = [
    {
      label: "nested presentation",
      mutate: (overlay) => {
        overlay.profiles.doom.presentation.runningPrimary = [
          "terminal",
          "framebuffer",
          "syslog",
        ];
      },
    },
    {
      label: "nested asset",
      mutate: (overlay) => {
        overlay.profiles.doom.assets[0].sha256 = "0".repeat(64);
      },
    },
  ];

  it.each(profileDriftCases)(
    "rejects $label drift in an overlapping profile",
    ({
      mutate,
    }: {
      label: string;
      mutate: (overlay: SourceRootfsDemoOverlayFixture) => void;
    }) => {
      const root = tempRoot();
      const overlay = JSON.parse(
        readFileSync(
          join(
            repoRoot,
            "packages/registry/shell/source-rootfs-shell-demo-profiles.json",
          ),
          "utf8",
        ),
      ) as SourceRootfsDemoOverlayFixture;
      const base = JSON.parse(readFileSync(
        join(repoRoot, "packages/registry/shell/source-rootfs-shell-demo.json"),
        "utf8",
      ));
      base.profiles.doom = structuredClone(overlay.profiles.doom);
      base.profiles.modeset = structuredClone(overlay.profiles.modeset);
      const basePath = join(root, "base-with-owned-profiles.json");
      writeFileSync(basePath, JSON.stringify(base));
      mutate(overlay);
      const overlayPath = join(root, "drifted-overlay.json");
      writeFileSync(overlayPath, JSON.stringify(overlay));

      expect(() =>
        composeSourceRootfsDemoConfig(
          basePath,
          overlayPath,
        ),
      ).toThrow(
        "source-rootfs demo profile overlay drifts from base profile doom",
      );
    },
  );

  it("rejects an implicit or wrong rootfs ABI before writing an output", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath, ABI_VERSION - 1);
    const outFile = join(root, "wrong-abi.kandelo-disk");

    await expect(
      buildSourceRootfsShellImage({
        ...paths,
        outFile,
        sourceDateEpoch: "0",
      }),
    ).rejects.toThrow(
      `rootfs dependency must explicitly declare kernel ABI ${ABI_VERSION}`,
    );
    expect(existsSync(outFile)).toBe(false);
  });

  it("rejects terminal metadata that does not identify a rootfs executable", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath, ABI_VERSION, "/bin/missing");

    await expect(
      buildSourceRootfsShellImage({
        ...paths,
        outFile: join(root, "missing-shell.kandelo-disk"),
        sourceDateEpoch: "0",
      }),
    ).rejects.toThrow("/bin/missing");
  });

  // WHY: lazy is the default for every program the shell adds, and eager
  // programs accumulate one convenient addition at a time. A Wasm program
  // threaded through an eagerly written input must fail the build, while
  // the rootfs's own eager login (written by writeRootfs) stays allowed.
  it("rejects a CA artifact that differs from the base image trust roots", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    writeFileSync(paths.caBundlePath, zipSync(Object.fromEntries(
      SHELL_CA_BUNDLE.guestPaths.map(path => [path.slice(1), new TextEncoder().encode("different trust roots\n")]),
    )));
    const outFile = join(root, "wrong-ca.kandelo-disk");
    await expect(buildSourceRootfsShellImage({ ...paths, outFile }))
      .rejects.toThrow("rootfs CA bundle does not match its declared artifact");
    expect(existsSync(outFile)).toBe(false);
  });

  it("rejects a Wasm program the composer would write eagerly", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    writeFileSync(paths.libinputQuirksPath,zipSync({
      "rogue-helper":new Uint8Array([0x00,0x61,0x73,0x6d,0x01,0x00,0x00,0x00]),
    }));

    await expect(
      buildSourceRootfsShellImage({
        ...paths,
        outFile: join(root, "eager-program.kandelo-disk"),
        sourceDateEpoch: "0",
      }),
    ).rejects.toThrow(
      "source-rootfs shell must add programs as lazy files " +
        "(SHELL_LAZY_BINARY_SPECS), but wrote eager Wasm at: " +
        "/usr/share/libinput/rogue-helper",
    );
    expect(existsSync(join(root, "eager-program.kandelo-disk"))).toBe(false);
  });

  it("rejects an invalid lazy archive layout before writing an output", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    const npmDocs = SHELL_LAZY_ARCHIVE_SPECS.find(spec => spec.id === "npm-docs")!;
    // WHY: deferred symlinks must obey the layout even before their bytes
    // are fetched. A valid primary member cannot hide a forbidden alias.
    writeFileSync(paths.resolveArtifact(npmDocs.resolverPath, npmDocs.dependency), zipSync({
      "share/man/man1/npm.1": new TextEncoder().encode("npm manual fixture"),
      "local/lib/npm/man/man1/npm.1": [
        new TextEncoder().encode("../../../../../share/man/man1/npm.1"),
        { os: 3, attrs: 0o120777 << 16 },
      ],
    }));
    const outFile = join(root, "invalid-layout.kandelo-disk");
    await expect(buildSourceRootfsShellImage({
      ...paths, outFile, sourceDateEpoch: "0",
    })).rejects.toThrow(
      "/usr/local/lib/npm/man/man1/npm.1: /usr/local is reserved for the administrator",
    );
    expect(existsSync(outFile)).toBe(false);
  });

  it("rejects eager content over its checked-in budget before writing an output", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    // Real eager device data must still obey the image-wide content budget.
    writeFileSync(paths.libinputQuirksPath,zipSync({
      "oversized.quirks":new TextEncoder().encode("#".repeat(64*1024)),
    }));
    const eagerBudgetPath = join(root, "eager-budget.json");
    const budget = JSON.parse(readFileSync(canonicalEagerBudget, "utf8"));
    writeFileSync(eagerBudgetPath, JSON.stringify({
      ...budget,
      image: "fixture-shell",
      maxEagerBytes: 32 * 1024,
      measured: { ...budget.measured, eagerBytes: 32 * 1024 },
    }));

    let message = "";
    try {
      await buildSourceRootfsShellImage({
        ...paths,
        eagerBudgetPath,
        outFile: join(root, "over-budget.kandelo-disk"),
        sourceDateEpoch: "0",
      });
    } catch (error) {
      message = (error as Error).message;
    }
    expect(message).toContain(
      `fixture-shell image exceeds its eager-content budget in ${eagerBudgetPath}`,
    );
    expect(message).toMatch(/eager bytes: [\d,]+ exceeds the budget of 32,768/);
    expect(message).toMatch(/65,536 +\/usr\/share\/libinput\/oversized.quirks/);
    expect(existsSync(join(root, "over-budget.kandelo-disk"))).toBe(false);
  });

  it("rejects a compressed image over its checked-in budget before writing it", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    const eagerBudgetPath = join(root, "eager-budget.json");
    const budget = JSON.parse(readFileSync(canonicalEagerBudget, "utf8"));
    writeFileSync(eagerBudgetPath, JSON.stringify({
      ...budget,
      maxCompressedBytes: 100,
      measured: { ...budget.measured, compressedBytes: 100 },
    }));

    await expect(
      buildSourceRootfsShellImage({
        ...paths,
        eagerBudgetPath,
        outFile: join(root, "over-budget.kandelo-disk"),
        sourceDateEpoch: "0",
      }),
    ).rejects.toThrow(/compressed image bytes: [\d,]+ exceeds the budget of 100/);
    expect(existsSync(join(root, "over-budget.kandelo-disk"))).toBe(false);
  });

  it("rejects a demo profile that no longer launches its owned executable", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    const demo = JSON.parse(readFileSync(paths.demoConfigPath, "utf8"));
    delete demo.profiles.doom;
    delete demo.profiles.modeset;
    const demoConfigPath = join(root, "base-without-owned-profiles.json");
    writeFileSync(demoConfigPath, JSON.stringify(demo));
    const demoProfileOverlayPath = join(root, "wrong-demo-command.json");
    writeFileSync(
      demoProfileOverlayPath,
      readFileSync(paths.demoProfileOverlayPath, "utf8").replace(
        '"shellCommand": "/usr/bin/modeset"',
        '"shellCommand": "/usr/bin/not-modeset"',
      ),
    );

    await expect(
      buildSourceRootfsShellImage({
        ...paths,
        demoConfigPath,
        demoProfileOverlayPath,
        outFile: join(root, "wrong-demo-command.kandelo-disk"),
        sourceDateEpoch: "0",
      }),
    ).rejects.toThrow(
      "source-rootfs demo profile modeset must launch /usr/bin/modeset",
    );
  });

  it("rejects demo metadata for a program the source image does not own", async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    const demoProfileOverlayPath = join(root, "unowned-demo-profile.json");
    const overlay = JSON.parse(
      readFileSync(paths.demoProfileOverlayPath, "utf8"),
    );
    const imageOwnedProfiles = Object.keys(overlay.profiles).sort().join(", ");
    overlay.profiles.unowned = {};
    writeFileSync(demoProfileOverlayPath, JSON.stringify(overlay));

    await expect(
      buildSourceRootfsShellImage({
        ...paths,
        demoProfileOverlayPath,
        outFile: join(root, "unowned-demo-profile.kandelo-disk"),
        sourceDateEpoch: "0",
      }),
    ).rejects.toThrow(
      `source-rootfs demo profile overlay must contain exactly the image-owned profiles: ${imageOwnedProfiles}`,
    );
  });

  it("passes only resolver-owned dependency artifacts to an isolated wrapper invocation", async () => {
    const root = tempRoot();
    const outDir = join(root, "out");
    const workDir = join(root, "work");
    const rootfsDir = join(root, "rootfs");
    const bashDir = join(root, "bash");
    const toolDir = join(root, "tools");
    const extendedDependencyDirs = new Map<string, string>();
    for (const dir of [outDir, workDir, rootfsDir, bashDir, toolDir]) {
      ensureDirRecursiveOnHost(dir);
    }
    for (const dependency of SOURCE_ROOTFS_SHELL_EXTENDED_DEPENDENCIES) {
      const dir = join(root, "extended", dependency);
      ensureDirRecursiveOnHost(dir);
      extendedDependencyDirs.set(dependency, dir);
    }
    // Their programs are lazy files the composer resolves itself; the wrapper
    // threads only the files the composer writes eagerly.
    const espeakNgDir = extendedDependencyDirs.get("espeak-ng")!;
    const desktopDataDir = extendedDependencyDirs.get("desktop-data")!;
    writeFileSync(join(rootfsDir, "rootfs.kandelo-disk"), "rootfs");
    writeFileSync(join(extendedDependencyDirs.get("ca-certificates")!, "ca-certificates.zip"), "CA ZIP");
    writeFileSync(join(bashDir, "bash.wasm"), "bash");
    writeFileSync(join(espeakNgDir, "espeak-ng-data.zip"), "espeak-ng-data");
    for (const name of [
      "kandelo-desktop-data.zip",
      "libinput-quirks.zip",
      "xkeyboard-config.zip",
    ]) {
      writeFileSync(join(desktopDataDir, name), name);
    }
    const logPath = join(root, "composer.log");
    const fakeNode = join(toolDir, "node");
    writeFileSync(
      fakeNode,
      `#!/bin/bash
set -euo pipefail
for name in GH_TOKEN GITHUB_TOKEN NODE_OPTIONS NODE_PATH HTTP_PROXY HTTPS_PROXY; do
  [ "\${!name+x}" != x ] || { echo "ambient variable leaked: $name" >&2; exit 81; }
done
if [[ "\${1:-}" == */packages/registry/shell/source-rootfs-shell-dependency-contract.mjs ]]; then
  [ "\${2:-}" = --print-resolver-owned ]
  printf '%s\\n' ${SOURCE_ROOTFS_SHELL_EXTENDED_DEPENDENCIES.map(
    (dependency) => `'${dependency}'`,
  ).join(" ")}
  exit 0
fi
[ "$1" = --import ]
[[ "$3" == */scripts/check-shell-image.ts ]]
[ -f "$4" ]
`,
    );
    const fakeXtask = join(toolDir, "xtask");
    writeFileSync(
      fakeXtask,
      `#!/bin/bash
set -euo pipefail
for name in GH_TOKEN GITHUB_TOKEN NODE_OPTIONS NODE_PATH HTTP_PROXY HTTPS_PROXY; do
  [ "\${!name+x}" != x ] || { echo "ambient variable leaked: $name" >&2; exit 81; }
done
[ "\${SOURCE_DATE_EPOCH:-}" = 0 ]
[ "$#" -eq 4 ] && [ "$1" = vfs-image ] && [ "$2" = build-shell ] && [ "$3" = -o ]
[ -f "$WASM_POSIX_DEP_ROOTFS_DIR/rootfs.kandelo-disk" ]
[ -f "$WASM_POSIX_DEP_BASH_DIR/bash.wasm" ]
[ -f "$WASM_POSIX_DEP_CA_CERTIFICATES_DIR/ca-certificates.zip" ]
printf '%s\\n' "$*" >"\${FAKE_SHELL_LOG:?}"
printf '%s\\n' "source-rootfs-shell" >"$4"
`,
    );
    chmodSync(fakeNode, 0o755);
    chmodSync(fakeXtask, 0o755);

    const dependencyEnv = Object.fromEntries(
      Array.from(extendedDependencyDirs, ([dependency, dir]) => [
        `WASM_POSIX_DEP_${dependency.replaceAll("-", "_").toUpperCase()}_DIR`,
        dir,
      ]),
    );
    execFileSync("/bin/bash", [join(canonicalPackageRoot, "build-shell.sh")], {
      cwd: repoRoot,
      env: {
        ...process.env,
        FAKE_SHELL_LOG: logPath,
        WASM_POSIX_XTASK_BIN: fakeXtask,
        GH_TOKEN: "forbidden",
        GITHUB_TOKEN: "forbidden",
        NODE_OPTIONS: "--trace-warnings",
        NODE_PATH: "/forbidden",
        HTTP_PROXY: "https://proxy.invalid",
        HTTPS_PROXY: "https://proxy.invalid",
        KANDELO_DEV_SHELL_TOOL_PATH: toolDir,
        WASM_POSIX_DEP_TARGET_ARCH: "wasm32",
        WASM_POSIX_DEP_OUT_DIR: outDir,
        WASM_POSIX_DEP_WORK_DIR: workDir,
        WASM_POSIX_DEP_ROOTFS_DIR: rootfsDir,
        WASM_POSIX_DEP_BASH_DIR: bashDir,
        ...dependencyEnv,
      },
      stdio: "pipe",
    });

    expect(readFileSync(join(outDir, "shell.kandelo-disk"), "utf8")).toBe(
      "source-rootfs-shell\n",
    );
    expect(readdirSync(workDir)).toEqual([]);
    const invocation = readFileSync(logPath, "utf8");
    expect(invocation.trim()).toMatch(/^vfs-image build-shell -o .*\/shell\.kandelo-disk$/);
  });
});

function ensureDirRecursiveOnHost(path: string): void {
  mkdirSync(path, { recursive: true });
}

describe("producer-owned shared-memory image outputs", () => {
  function handoff() {
    const root = realpathSync(tempRoot());
    const archivePath = join(root, "probe-shared.zip");
    writeFileSync(archivePath, sdkFixture.zip);
    const output: SharedMemoryOutput = { packageName: "probe", sourceSha256: fixtureDigest(sdkFixture.ordinary),
      archive: { path: archivePath, resolverPath: "programs/wasm32/probe/probe-shared.zip",
        bytes: sdkFixture.zip.length, sha256: fixtureDigest(sdkFixture.zip) } };
    const metadata = { schema: 1, kind: "kandelo-dependency-shared-memory-outputs", consumerPackage: "consumer", outputs: [output] };
    const path = join(root, "inputs.json");
    writeFileSync(path, JSON.stringify(metadata));
    return { output, metadata, path };
  }
  it("installs a genuine SDK alternative as a normal lazy archive without desktop dependencies", () => {
    const { output, path } = handoff();
    const fs = KandeloImageFs.create();
    try {
      const outputs = loadSharedMemoryOutputs(path, "consumer");
      expect(installSharedMemoryOutputs(fs, [...outputs, ...outputs])).toBe(1);
      const installed = fs.stat(sharedMemoryProgramPath(output.sourceSha256));
      expect(installed.deferred).toBe(true);
      expect(installed.mode & 0o777).toBe(0o755);
      expect(installed.size).toBe(sdkFixture.grouped.length);
      expect(installed.archiveId).toBeGreaterThan(0);
    } finally { fs.reset(); }
  });
  it("rejects wrong consumer, unsafe resolver paths and unknown handoff fields", () => {
    const { path, metadata } = handoff();
    expect(() => loadSharedMemoryOutputs(path, "another-consumer")).toThrow();
    for (const resolverPath of ["programs/wasm32/../escape.zip", "https://example.test/file.zip", "programs/wasm64/probe.zip"]) {
      writeFileSync(path, JSON.stringify({ ...metadata, outputs: [{ ...metadata.outputs[0], archive: { ...metadata.outputs[0].archive, resolverPath } }] }));
      expect(() => loadSharedMemoryOutputs(path, "consumer")).toThrow();
    }
    writeFileSync(path, JSON.stringify({ ...metadata, extra: true }));
    expect(() => loadSharedMemoryOutputs(path, "consumer")).toThrow();
    writeFileSync(path, " ".repeat(4 * 1024 * 1024 + 1));
    expect(() => loadSharedMemoryOutputs(path, "consumer")).toThrow("4 MiB");
  });
  it("rejects changed archives, malformed members and conflicting alternatives", () => {
    const { output } = handoff();
    const fs = KandeloImageFs.create();
    try {
      expect(() => installSharedMemoryOutputs(fs, [{ ...output, archive: { ...output.archive, sha256: "0".repeat(64) } }])).toThrow("changed");
      const malformed = zipSync({ "wrong.wasm": sdkFixture.grouped });
      const badPath = join(tempRoot(), "malformed.zip");
      writeFileSync(badPath, malformed);
      expect(() => installSharedMemoryOutputs(fs, [{ ...output, archive: { ...output.archive, path: badPath, bytes: malformed.length, sha256: fixtureDigest(malformed) } }])).toThrow("Invalid shared-memory package archive");
      expect(() => installSharedMemoryOutputs(fs, [output, { ...output, archive: { ...output.archive, sha256: "0".repeat(64) } }])).toThrow("Conflicting");
    } finally { fs.reset(); }
  });
});

// A library side module that a program loads by name (SDL's libudev.so.1):
// the resolver hands its library file and grouped variant to the image
// (tools/xtask/src/runtime_side_modules.rs), each with its program-mirror
// path, and the composer installs both as lazy files: the library at its
// declared path and the variant at the library's content address, where a
// memory-group process's loader finds it. No Wasm is stored eagerly, so the
// shell's rule that it adds programs only as lazy files holds.
describe("run-time library side modules", () => {
  function handoff() {
    const root = realpathSync(tempRoot());
    const library = new TextEncoder().encode("\0asm library bytes");
    const variant = new TextEncoder().encode("\0asm grouped variant bytes");
    writeFileSync(join(root, "libudev.so"), library);
    writeFileSync(join(root, "libudev-shared.wasm"), variant);
    const module: RuntimeSideModule = { packageName: "libudev-zero", guestPath: "/usr/lib/libudev.so.1",
      library: { path: join(root, "libudev.so"), resolverPath: "programs/wasm32/libudev-zero/lib/libudev.so",
        bytes: library.length, sha256: fixtureDigest(library) },
      variant: { path: join(root, "libudev-shared.wasm"), resolverPath: "programs/wasm32/libudev-zero/lib/libudev-shared.wasm",
        bytes: variant.length, sha256: fixtureDigest(variant) } };
    const metadata = { schema: 1, kind: "kandelo-dependency-runtime-side-modules", consumerPackage: "shell", modules: [module] };
    const path = join(root, "runtime-side-modules.json");
    writeFileSync(path, JSON.stringify(metadata));
    return { module, metadata, path, library, variant };
  }
  it("installs the library at its path and its variant at the library's content address, both lazy", () => {
    const { module, path, library, variant } = handoff();
    const fs = KandeloImageFs.create();
    try {
      const modules = loadRuntimeSideModules(path, "shell");
      // Two programs that load one library install it once.
      expect(installRuntimeSideModules(fs, [...modules, ...modules])).toBe(1);
      const variantPath = sharedMemoryProgramPath(module.library.sha256);
      expect(variantPath).toBe(`/usr/libexec/kandelo/memory-group/${module.library.sha256}/program.wasm`);
      expect(fs.stat("/usr/lib/libudev.so.1").mode & 0o777).toBe(0o755);
      expect(fs.stat(variantPath).mode & 0o777).toBe(0o755);
      // Lazy files: the image records address, size and digest, not bytes.
      expect(fs.getLazyEntry("/usr/lib/libudev.so.1")).toEqual({ size: library.length, deferred: true });
      expect(fs.getLazyEntry(variantPath)).toEqual({ size: variant.length, deferred: true });
      const lazy = new Map(fs.lazyEntries().files.map((entry) => [entry.path, entry.uri]));
      expect(lazy.get("/usr/lib/libudev.so.1")).toBe("kandelo-lazy:programs/wasm32/libudev-zero/lib/libudev.so");
      expect(lazy.get(variantPath)).toBe("kandelo-lazy:programs/wasm32/libudev-zero/lib/libudev-shared.wasm");
    } finally { fs.reset(); }
  });
  it("refuses a changed file, another library at the same path, and malformed handoffs", () => {
    const { module, metadata, path } = handoff();
    const fs = KandeloImageFs.create();
    try {
      expect(() => installRuntimeSideModules(fs, [{ ...module, variant: { ...module.variant, sha256: "0".repeat(64) } }])).toThrow("changed");
      expect(() => installRuntimeSideModules(fs, [module, { ...module, library: { ...module.library, sha256: "1".repeat(64) } }])).toThrow("Conflicting");
    } finally { fs.reset(); }
    expect(() => loadRuntimeSideModules(path, "another-consumer")).toThrow();
    for (const guestPath of ["usr/lib/libudev.so.1", "/usr/lib/../libudev.so.1", "/usr/lib/"]) {
      writeFileSync(path, JSON.stringify({ ...metadata, modules: [{ ...metadata.modules[0], guestPath }] }));
      expect(() => loadRuntimeSideModules(path, "shell"), guestPath).toThrow();
    }
    writeFileSync(path, JSON.stringify({ ...metadata, modules: [{ ...metadata.modules[0], extra: true }] }));
    expect(() => loadRuntimeSideModules(path, "shell")).toThrow();
    // A file without a program-mirror address cannot be lazy.
    for (const resolverPath of [undefined, "lib/libudev.so", "programs/wasm32/../libudev.so", "programs/wasm32//x"]) {
      writeFileSync(path, JSON.stringify({ ...metadata, modules: [{ ...metadata.modules[0],
        library: { ...metadata.modules[0].library, resolverPath } }] }));
      expect(() => loadRuntimeSideModules(path, "shell"), String(resolverPath)).toThrow();
    }
  });
});
