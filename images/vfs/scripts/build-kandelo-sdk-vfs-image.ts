import { installProductManifest } from "./product-manifest";
/**
 * Build the Kandelo SDK VFS from explicit inputs.
 *
 * The sysroot must be one staged by images/vfs/scripts/stage-sdk-sysroot.sh,
 * which copies only the SDK's declared sysroot content out of the build
 * machine's shared sysroot/, and libc++ comes from the declared libcxx
 * dependency. packages/registry/kandelo-sdk/build-kandelo-sdk.sh provides
 * both; this builder does not fall back to the shared sysroot.
 */
import {
  existsSync,
  readFileSync,
  readdirSync,
} from "node:fs";
import { execFileSync } from "node:child_process";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { KandeloImageFs } from "../lib/kandelo-image-fs";
import {
  exactVfsImageMetadata,
  saveImage,
  type ExactVfsImageAbi,
} from "./vfs-image-helpers";

const REPO_ROOT = new URL("../../..", import.meta.url).pathname;

export interface KandeloSdkVfsInputs {
  /** A sysroot staged by images/vfs/scripts/stage-sdk-sysroot.sh. */
  sysrootDirectory: string;
  glueDirectory: string;
  /** The SDK driver built for Kandelo (kandelo-cc.wasm). */
  driverPath: string;
  /** Binaryen's wasm-opt built for Kandelo (wasm-opt.wasm). */
  wasmOptPath: string;
  configSitePath: string;
  clangResourceDirectory: string;
  muslCopyrightPath: string;
  outputPath: string;
  /** The libcxx package output: lib/libc++.a, lib/libc++abi.a, include/c++/v1. */
  libcxxDirectory: string;
  targetAbi?: ExactVfsImageAbi;
  maximumBytes?: number;
}

/** The guest clang's version, from the `clang` package recipe. */
function guestClangVersion(): string {
  const recipe = join(REPO_ROOT, "packages", "registry", "clang", "package.toml");
  const version = /^version = "([^"]+)"$/m.exec(readFileSync(recipe, "utf8"))?.[1];
  if (!version) throw new Error(`no version in ${recipe}`);
  return version;
}

function requireInput(path: string, label: string): void {
  if (!existsSync(path)) throw new Error(`required SDK ${label} missing: ${path}`);
}

// libc++ files the image takes from the libcxx dependency. Its other
// archives (the -pic variants) are not part of the SDK.
const LIBCXX_ARCHIVES = ["libc++.a", "libc++abi.a"];
const LIBCXX_HEADERS = join("include", "c++", "v1");

/**
 * Refuse a sysroot that was not staged for the SDK. The build machine's
 * shared sysroot/ carries the musl output receipt (and other .kandelo-*
 * freshness stamps) next to whatever other tools staged into it, such as the
 * fixture libraries scripts/build-programs.sh copies there; a staged sysroot
 * has none of them. libc++ must come from the libcxx dependency.
 */
function requireStagedSysroot(sysroot: string): void {
  if (existsSync(join(sysroot, ".kandelo-musl.outputs.json"))) {
    throw new Error(
      `SDK sysroot ${sysroot} still holds the musl output receipt, so it is an ` +
        "unstaged build-machine sysroot; stage it with " +
        "images/vfs/scripts/stage-sdk-sysroot.sh",
    );
  }
  const stamps = readdirSync(sysroot).filter((name) => name.startsWith(".kandelo-"));
  if (stamps.length > 0) {
    throw new Error(
      `SDK sysroot ${sysroot} holds build-machine stamps (${stamps.join(", ")}); ` +
        "stage it with images/vfs/scripts/stage-sdk-sysroot.sh",
    );
  }
  for (const path of [
    ...LIBCXX_ARCHIVES.map((name) => join(sysroot, "lib", name)),
    join(sysroot, LIBCXX_HEADERS),
  ]) {
    if (existsSync(path)) {
      throw new Error(
        `staged SDK sysroot already contains undeclared libc++ content: ${path}`,
      );
    }
  }
}

export async function buildKandeloSdkVfsImage(
  inputs: KandeloSdkVfsInputs,
): Promise<void> {
  const glueSources = [
    "channel_syscall.c",
    "compiler_rt.c",
    "cxxrt.c",
    "cxxrt_entry.cpp",
    "dlopen.c",
    "dynsym.c",
    "loader-internal.h",
    "kandelo-loader-wire.h",
  ];
  requireInput(join(inputs.sysrootDirectory, "lib", "libc.a"), "sysroot libc");
  requireStagedSysroot(inputs.sysrootDirectory);
  for (const path of [
    ...LIBCXX_ARCHIVES.map((name) => join(inputs.libcxxDirectory, "lib", name)),
    join(inputs.libcxxDirectory, LIBCXX_HEADERS),
  ]) requireInput(path, "libc++ runtime");
  requireInput(inputs.driverPath, "SDK driver");
  requireInput(inputs.wasmOptPath, "wasm-opt");
  requireInput(inputs.configSitePath, "config.site");
  requireInput(inputs.clangResourceDirectory, "Clang resource headers");
  // The SDK driver links executables against this generated allowance
  // (shared::abi::HOST_ENV_IMPORTS); without it every link fails.
  requireInput(join(inputs.glueDirectory, "kandelo-link-imports.txt"), "link allowance");
  for (const name of glueSources) {
    requireInput(join(inputs.glueDirectory, name), `${name} glue source`);
  }
  requireInput(inputs.muslCopyrightPath, "musl copyright");
  const maximumBytes = inputs.maximumBytes ?? 256 * 1024 * 1024;
  const fs = KandeloImageFs.create();
  // The declared capacity the product's publication gate checks the artifact
  // against. The SharedArrayBuffer it used to come from was never anything but
  // the old constructor's first argument.
  fs.setImageCapacity(maximumBytes);
  installProductManifest(fs, "kandelo-sdk#base", {
    sysroot: { root: inputs.sysrootDirectory, sort: true, preserveExecutable: true, preserveSymlinks: true },
    libcxx: { root: inputs.libcxxDirectory, sort: true, preserveExecutable: true, dereferenceSymlinks: true },
    glue: { root: inputs.glueDirectory, sort: true, preserveExecutable: true, preserveSymlinks: true },
    driver: inputs.driverPath,
    "wasm-opt": inputs.wasmOptPath,
    "config-site": inputs.configSitePath,
  });
  installProductManifest(fs, "kandelo-sdk#clang-resources", {
    "resource-headers": {
      root: inputs.clangResourceDirectory,
      sort: true,
      preserveExecutable: true,
      dereferenceSymlinks: true,
      mountSubdirectory: guestClangVersion().split(".")[0],
    },
  });
  installProductManifest(fs, "kandelo-sdk#files", { "musl-copyright": inputs.muslCopyrightPath });
  await saveImage(fs, inputs.outputPath, inputs.targetAbi === undefined
    ? {}
    : {
        kernelAbi: inputs.targetAbi.version,
        metadata: exactVfsImageMetadata(
          inputs.targetAbi,
          "images/vfs/scripts/build-kandelo-sdk-vfs-image.ts",
        ),
      });
}

function requiredEnv(name: string, meaning = ""): string {
  const value = process.env[name];
  if (!value) {
    throw new Error(
      `${name} is required${meaning ? ` (${meaning})` : ""}; ` +
        "packages/registry/kandelo-sdk/build-kandelo-sdk.sh sets it",
    );
  }
  return value;
}

function hostClangResourceDir(): string {
  if (process.env.CLANG_RESOURCE_DIR) return process.env.CLANG_RESOURCE_DIR;
  const out = execFileSync("clang", ["--print-resource-dir"], { encoding: "utf8" }).trim();
  if (!out) throw new Error("clang --print-resource-dir returned an empty path");
  // The headers are part of the compiler, so they must come from the guest
  // clang's own release (as in build-kandelo-sdk-zip.sh).
  const host = /clang version (\d[\d.]*)/.exec(
    execFileSync("clang", ["--version"], { encoding: "utf8" }),
  )?.[1];
  const guest = guestClangVersion();
  if (host !== guest) {
    throw new Error(
      `the build machine's clang is ${host ?? "unknown"}, the guest clang ${guest}; their resource headers differ (set CLANG_RESOURCE_DIR to override)`,
    );
  }
  return out;
}

async function main(): Promise<void> {
  const sdkLicenseRoot = join(REPO_ROOT, "sdk", "kandelo", "licenses");
  await buildKandeloSdkVfsImage({
    // No default: the checkout's sysroot/ is the shared build-machine
    // sysroot, not SDK content.
    sysrootDirectory: requiredEnv(
      "WASM_POSIX_SYSROOT",
      "a sysroot staged by images/vfs/scripts/stage-sdk-sysroot.sh",
    ),
    libcxxDirectory: requiredEnv("KANDELO_SDK_LIBCXX_DIR", "the libcxx package output"),
    glueDirectory: process.env.WASM_POSIX_GLUE_DIR ?? join(REPO_ROOT, "libc", "glue"),
    driverPath: requiredEnv("KANDELO_SDK_DRIVER"),
    wasmOptPath: requiredEnv("KANDELO_SDK_WASM_OPT"),
    configSitePath: join(REPO_ROOT, "sdk", "config.site"),
    clangResourceDirectory: hostClangResourceDir(),
    muslCopyrightPath: existsSync(join(REPO_ROOT, "libc", "musl", "COPYRIGHT"))
      ? join(REPO_ROOT, "libc", "musl", "COPYRIGHT")
      : join(sdkLicenseRoot, "MUSL-COPYRIGHT"),
    outputPath: process.env.KANDELO_SDK_VFS_OUT ??
      join(REPO_ROOT, "apps", "browser-demos", "public", "kandelo-sdk.kandelo-disk"),
    maximumBytes: Number.parseInt(process.env.KANDELO_SDK_VFS_MB ?? "256", 10) * 1024 * 1024,
  });
}

const invokedPath = process.argv[1] ? pathToFileURL(resolve(process.argv[1])).href : "";
if (import.meta.url === invokedPath) {
  main().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
