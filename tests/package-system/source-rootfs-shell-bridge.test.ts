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
import { execFileSync, spawnSync } from "node:child_process";
import { createServer } from "node:net";
import { zstdCompressSync } from "node:zlib";
import { zipSync } from "fflate";
import { beforeAll, afterEach, describe, expect, it } from "vitest";
import { ABI_VERSION } from "../../host/src/generated/abi";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { manifestEntries } from "../../images/vfs/lib/manifest-entries";
import { installManifestNodes } from "../../images/vfs/scripts/install-manifest-nodes";
import {
  ensureDirRecursive,
  writeVfsBinary,
} from "../../images/vfs/lib/image-helpers";
import type { ZipEntry } from "../../images/vfs/lib/zip";
import { checkShellDemoConfig, requireOwnedDemoCommands, SOURCE_ROOTFS_KMS_PROFILES } from "../../images/vfs/scripts/shell-demo-contract";
import { CANONICAL_SHELL_SELECTION } from "../../images/vfs/scripts/shell-selection";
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
import {
  readShellDependencies,
  readShellResolverDependencies,
} from "../../packages/registry/shell/source-rootfs-shell-dependency-contract.mjs";
import {
  assertSourceRootfsShellImage,
  assertSourceRootfsShellMetadata,
} from "../../scripts/assert-source-rootfs-shell-composition";

import { prepareSharedMemorySdkFixture, fixtureDigest, type SdkImageFixture } from "./support/shared-memory-sdk-fixture";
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

/** The packages the shell reads through the artifact resolver (all but rootfs and bash). */
const SHELL_RESOLVER_DEPENDENCIES: readonly string[] =
  readShellResolverDependencies().map(({ name }: { name: string }) => name);

interface ScummvmFreewareCatalog {
  games: Array<{ id: string; title: string; url: string; sha256: string; bytes: number }>;
  unavailable: Array<{ id: string; title: string; reason: string }>;
}

/** The tracked catalog the ScummVM machine fetches from; the builder validates it. */
function loadScummvmFreewareCatalog(): ScummvmFreewareCatalog {
  return JSON.parse(readFileSync(join(canonicalPackageRoot, "scummvm-freeware-games.json"), "utf8"));
}

/** "69 MB", or "59 KB" below a megabyte: the menu's and the script's size. */
function formatDownloadSize(bytes: number): string {
  return bytes >= 1_000_000
    ? `${Math.round(bytes / 1_000_000)} MB`
    : `${Math.max(1, Math.round(bytes / 1_000))} KB`;
}

/** The dock menu entries the catalog requires, in catalog order. */
function scummvmFreewareMenuEntries(catalog: ScummvmFreewareCatalog) {
  return [
    ...catalog.games.map((game) => ({
      id: game.id,
      label: game.title,
      detail: formatDownloadSize(game.bytes),
      restart: `/usr/bin/scummvm-play ${game.id}`,
    })),
    ...catalog.unavailable.map((game) => ({ id: game.id, label: game.title, unavailable: game.reason })),
  ];
}

interface SourceRootfsDemoOverlayFixture {
  profiles: {
    doom: {
      presentation: {
        runningPrimary: string[];
      };
      exchange: {
        accept: string[];
      };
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
  installManifestNodes(fs, manifestEntries(join(repoRoot, "rootfs.kandelo-manifest"))
    .filter(entry => entry.kind === "node" && (entry.type === "d" || entry.type === "l")));
  fs.registerLazyFile(
    "/bin/bash",
    "binaries/programs/wasm32/bash/bash.wasm",
    sdkFixture.ordinary.length,
    0o755,
    fixtureDigest(sdkFixture.ordinary),
  );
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
  const programs = manifestEntries(join(repoRoot, "images/rootfs/packages.kandelo-manifest"));
  // Keep the base's essential commands even when a test narrows the shell
  // selection. Shared shell entries use the same fixture bytes and digest.
  for (const entry of programs) {
    if (entry.kind !== "node" || !entry.path.startsWith("/bin/") || !entry.lazyUrl ||
        (entry.package !== "toybox" && entry.package !== "posix-utils-lite")) continue;
    fs.registerLazyFile(entry.path, entry.lazyUrl, sdkFixture.ordinary.length, entry.mode,
      fixtureDigest(sdkFixture.ordinary));
  }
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
  for (const entry of programs) {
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
  for (const dependency of SHELL_RESOLVER_DEPENDENCIES) {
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
  // WHY: the shell build unpacks this eagerly (unlike the lazy archives
  // above), and it refuses an archive with no files.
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
    demoConfigPath,
    demoProfileOverlayPath,
    dependencyRoots,
    resolveArtifact,
  };
}

/**
 * Compose the shell from this case's fixtures with `xtask vfs-image
 * build-shell`, as packages/registry/shell/build-shell.sh does, and return the
 * disk. `packages` composes a partial shell from exactly those packages.
 */
function buildShellImage(
  paths: ReturnType<typeof fixturePaths>,
  outFile: string,
  packages?: readonly string[],
): Uint8Array {
  // The composer accepts only canonical resolver directories (on macOS the
  // temporary directory is a symlink).
  const root = realpathSync(dirname(paths.rootfsPath));
  for (const [owner, archive] of [
    ["desktop-data", paths.desktopDataPath],
    ["desktop-data", paths.libinputQuirksPath],
    ["desktop-data", paths.xkeyboardConfigPath],
    ["espeak-ng", paths.espeakNgDataPath],
  ]) {
    writeFileSync(join(paths.dependencyRoots.get(owner)!, basename(archive)), readFileSync(archive));
  }
  const dependencies = new Map(Array.from(paths.dependencyRoots, ([owner, dir]) => [owner, realpathSync(dir)]));
  for (const owner of ["rootfs", "bash", "ca-certificates"]) dependencies.set(owner, root);
  const env = Object.fromEntries(Array.from(dependencies, ([owner, dir]) => [
    `WASM_POSIX_DEP_${owner.replaceAll("-", "_").toUpperCase()}_DIR`, dir,
  ]));
  const build = ["vfs-image", "build-shell", "-o", outFile];
  if (packages !== undefined) {
    const selection = join(root, "selection.json");
    writeFileSync(selection, JSON.stringify({ schema: 1, packages: [...new Set(packages)].sort() }));
    build.push("--selection", selection);
  }
  runXtask(build, env);
  return new Uint8Array(readFileSync(outFile));
}

function runXtask(args: string[], env: Record<string, string> = {}): void {
  const options = {
    cwd: repoRoot,
    encoding: "utf8" as const,
    stdio: "pipe" as const,
    env: { ...process.env, ...env, SOURCE_DATE_EPOCH: "0" },
  };
  const xtask = process.env.WASM_POSIX_XTASK_BIN;
  if (xtask) {
    execFileSync(xtask, args, options);
  } else {
    const host = /^host: (.+)$/m.exec(execFileSync("rustc", ["-vV"], { encoding: "utf8" }))![1];
    execFileSync("cargo", ["run", "--locked", "--quiet", "-p", "xtask", "--target", host, "--", ...args], options);
  }
}

/** Compose as the shell build does, then run the shell audit's document check. */
function checkComposedShellDemo(basePath: string, overlayPath: string): string[] {
  return checkShellDemoConfig(composeShellDemo(basePath, overlayPath), CANONICAL_SHELL_SELECTION, overlayPath);
}

/** Compose the shell demo document as the shell build does (shell_demo.rs). */
function composeShellDemo(basePath: string, overlayPath: string): Uint8Array {
  const out = join(mkdtempSync(join(tmpdir(), "kandelo-shell-demo-")), "demo.json");
  try {
    runXtask(["vfs-image", "prepare-shell-demo", basePath, overlayPath, out]);
    return new Uint8Array(readFileSync(out));
  } finally {
    rmSync(dirname(out), { recursive: true, force: true });
  }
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

/** Run the image's kandelo-open with a stand-in publisher and return its
 * exit status and the URI list it would publish. */
function openRequest(root: string, script: string, args: string[]): { status: number | null; published: string | null } {
  const dir = mkdtempSync(join(root, "open-"));
  writeFileSync(join(dir, "kandelo-open"), script, { mode: 0o755 });
  writeFileSync(join(dir, "kandelo-publish"), '#!/bin/sh\n[ "$2" = text/uri-list ] || exit 1\nfor last; do :; done\ncp "$last" "$KANDELO_TEST_REQUEST"\n', { mode: 0o755 });
  const out = join(dir, "request.uri");
  const { status } = spawnSync("sh", [join(dir, "kandelo-open"), ...args], {
    env: { ...process.env, PATH: `${dir}:${process.env.PATH}`, KANDELO_WORK: dir, KANDELO_TEST_REQUEST: out },
  });
  return { status, published: existsSync(out) ? readFileSync(out, "utf8") : null };
}

describe("canonical source-rootfs shell", () => {
  // WHY a warm-up with its own deadline: without WASM_POSIX_XTASK_BIN the
  // first build compiles xtask. Paying that here, once, lets every case keep
  // a short deadline whatever the file order or a -t filter selects.
  beforeAll(async () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    await writeRootfs(paths.rootfsPath);
    buildShellImage(paths, join(root, "warm-up.kandelo-disk"));
  }, 600_000);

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
    const image = buildShellImage(paths, join(root, "profile-d.kandelo-disk"));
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
    const image = buildShellImage(paths, join(root, "graphical-partial.kandelo-disk"), [
      // toybox is in the rootfs closure: the fixture rootfs ships its /bin/ps.
      "rootfs", "bash", "ncurses", "ca-certificates", ...ROOTFS_LAZY_IDS,
      "toybox",
      "sdl2-demo", "desktop-data", "sway", "swaybg", "foot",
      "bibata-cursor-theme", "freeciv-browser-bundle", "modeset",
      // The ScummVM computer runs the plugin engine (slice 7 Task 9).
      "scummvm", "curl", "unzip", "python-browser-bundle",
    ]);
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
    const open = "/usr/bin/kandelo-open";
    expect(fs.stat(open).mode & 0o777).toBe(0o755);
    expect(fs.isPathDeferred(open)).toBe(false);
    const openScript = text(readVfsFile(fs, open));
    expect(openRequest(root, openScript, ["https://example.com/foo?bar=baz"]))
      .toEqual({ status: 0, published: "https://example.com/foo?bar=baz\r\n" });
    expect(openRequest(root, openScript, ["HTTP://localhost:8080/"]))
      .toEqual({ status: 0, published: "HTTP://localhost:8080/\r\n" });
    for (const refused of [[], ["https://example.com/", "https://example.com/"], ["file:///etc/passwd"],
      ["mailto:foo@example.com"], ["https://"], ["https://example.com/\nfoo"]]) {
      expect(openRequest(root, openScript, refused)).toEqual({ status: 2, published: null });
    }
    expect(text(readVfsFile(fs, "/usr/share/applications/kandelo-open.desktop")))
      .toContain("Exec=kandelo-open %u\nNoDisplay=true\nMimeType=x-scheme-handler/http;x-scheme-handler/https;\n");
    expect(text(readVfsFile(fs, "/etc/profile.d/browser.sh"))).toContain("export BROWSER=kandelo-open\n");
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

    const first = buildShellImage(paths, firstOut);
    const second = buildShellImage(paths, secondOut);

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
    // The game data is a file of the image that loads when it is opened.
    expect(resolveDemoAssets(demo!, "doom")).toEqual([]);
    expect(composed.files.find((file) => file.path === "/usr/share/doom/doom1.wad")).toMatchObject({
      uri: DOOM_WAD_URL, size: 4196020,
      digest: Uint8Array.from(Buffer.from(DOOM_WAD_SHA256, "hex")),
    });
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
    // The game data is a file of the image that loads when it is opened.
    expect(resolveDemoAssets(demo!, "quake")).toEqual([]);
    expect(composed.files.find((file) => file.path === "/usr/share/quake/quake106.zip")).toMatchObject({
      uri: QUAKE_ZIP_URL, size: 9094045,
      digest: Uint8Array.from(Buffer.from(QUAKE_ZIP_SHA256, "hex")),
    });
    expect(resolveDemoAssets(demo!, "ffmpeg-video")).toEqual([]);
    expect(composed.files.find((file) => file.path === "/usr/share/big-buck-bunny.mp4")).toMatchObject({
      uri: "https://raw.githubusercontent.com/mediaelement/mediaelement-files/4d21a042353022326071acb0251ab75cd6bae114/big_buck_bunny.mp4",
      size: 5510872,
      digest: Uint8Array.from(Buffer.from("543a4ad9fef4c9e0004ec9482cb7225c2574b0f889291e8270b1c4d61dbc1ab8", "hex")),
    });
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
      composeShellDemo(basePath, reorderedOverlayPath),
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
        expect(() => checkComposedShellDemo(basePath, mutatedOverlay), `${id} in the ${where}`)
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
    const composed = parseKandeloDemoConfig(text(composeShellDemo(basePath, overlayPath)))!;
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
    expect(() => checkComposedShellDemo(mutated, overlayPath))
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
          return checkComposedShellDemo(basePath, mutatedOverlay);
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
      text(composeShellDemo(basePath, overlayPath)),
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
      label: "nested exchange",
      mutate: (overlay) => {
        overlay.profiles.doom.exchange.accept[0] = ".pak";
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

      expect(() => composeShellDemo(basePath, overlayPath)).toThrow(
        'demo overlay differs from existing profile "doom"',
      );
    },
  );

  it("rejects a lazy archive whose deferred alias breaks the filesystem layout", async () => {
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
    // The shell builder audits the layout of every image it composes.
    expect(() => buildShellImage(paths, join(root, "invalid-layout.kandelo-disk"))).toThrow(
      "/usr/local/lib/npm/man/man1/npm.1: /usr/local is reserved for the administrator",
    );
  });

  it("rejects a demo profile that no longer launches its owned executable", () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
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

    // The command check runs before the image is consulted.
    const composed = composeShellDemo(demoConfigPath, demoProfileOverlayPath);
    expect(() => requireOwnedDemoCommands(KandeloImageFs.create(), composed, new Set(["modeset"])))
      .toThrow("source-rootfs demo profile modeset must launch /usr/bin/modeset");
  });

  it("rejects demo metadata for a program the source image does not own", () => {
    const root = tempRoot();
    const paths = fixturePaths(root);
    const demoProfileOverlayPath = join(root, "unowned-demo-profile.json");
    const overlay = JSON.parse(
      readFileSync(paths.demoProfileOverlayPath, "utf8"),
    );
    const imageOwnedProfiles = Object.keys(overlay.profiles).sort().join(", ");
    overlay.profiles.unowned = {};
    writeFileSync(demoProfileOverlayPath, JSON.stringify(overlay));

    expect(() => checkComposedShellDemo(paths.demoConfigPath, demoProfileOverlayPath)).toThrow(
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
    for (const dependency of SHELL_RESOLVER_DEPENDENCIES) {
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
  printf '%s\\n' ${SHELL_RESOLVER_DEPENDENCIES.map(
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
