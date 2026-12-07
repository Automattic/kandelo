import { installProductManifest } from "./product-manifest";
/**
 * Build the deterministic CPython 3.13 VFS layer from resolver-owned package
 * outputs. The image contains the exact validated interpreter, its standard
 * library, license, executable aliases, and image-owned demo metadata.
 */
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { KandeloImageFs } from "../lib/kandelo-image-fs";
import { KANDELO_REFERENCE_EPOCH_SECONDS } from "../../../host/src/generated/abi";
import {
  exactVfsImageMetadata,
  saveImage,
  type ExactVfsImageAbi,
} from "./vfs-image-helpers";

const SCRIPT_DIR = new URL(".", import.meta.url).pathname;
const REPO_ROOT = join(SCRIPT_DIR, "..", "..", "..");
const LEGACY_RUNTIME_ROOT = join(
  REPO_ROOT,
  "packages",
  "registry",
  "cpython",
  "python-runtime-stage",
);
const LEGACY_PYTHON_WASM = join(
  REPO_ROOT,
  "packages",
  "registry",
  "cpython",
  "bin",
  "python.wasm",
);
const PYTHON_STDLIB = "python3.13";
// Keep enough allocator headroom for downstream images to layer additional
// executables onto the complete interpreter and standard library.
const VFS_BYTES = 256 * 1024 * 1024;
// Kandelo's one fixed instant, so this image's timestamps agree with every
// other reproducible artifact rather than with an arbitrary local literal.
const REPRODUCIBLE_TIMESTAMP_MS = KANDELO_REFERENCE_EPOCH_SECONDS * 1000;

export interface PythonVfsImageBuildInputs {
  python: Uint8Array;
  runtimeRoot: string;
  outputPath: string;
  targetAbi?: ExactVfsImageAbi;
}

export async function buildPythonVfsImage(
  inputs: PythonVfsImageBuildInputs,
): Promise<void> {
  const stdlibRoot = join(inputs.runtimeRoot, "lib", PYTHON_STDLIB);
  const license = join(
    inputs.runtimeRoot,
    "share",
    "licenses",
    "cpython",
    "LICENSE",
  );
  for (const required of [join(stdlibRoot, "os.py"), license]) {
    if (!existsSync(required)) throw new Error(`required CPython VFS input missing: ${required}`);
  }

  const fs = KandeloImageFs.create();
  // The declared capacity the product's publication gate checks the artifact
  // against. The SharedArrayBuffer it used to come from was never anything but
  // the old constructor's first argument.
  fs.setImageCapacity(VFS_BYTES);
  installProductManifest(fs, "python#base", { python: inputs.python });
  installProductManifest(fs, "python#runtime", {
    "python-runtime": { root: inputs.runtimeRoot, sort: true },
  });

  installProductManifest(fs, "python#demo");

  await saveImage(fs, inputs.outputPath, {
    normalizeTimestampsMs: REPRODUCIBLE_TIMESTAMP_MS,
    ...(inputs.targetAbi === undefined
      ? {}
      : {
          kernelAbi: inputs.targetAbi.version,
          metadata: exactVfsImageMetadata(
            inputs.targetAbi,
            "images/vfs/scripts/build-python-vfs-image.ts",
          ),
        }),
  });
  console.log(`CPython VFS contents: interpreter + standard library`);
}

async function main(): Promise<void> {
  const runtimeRoot = process.env.KANDELO_PYTHON_RUNTIME_ROOT ??
    LEGACY_RUNTIME_ROOT;
  const pythonPath = process.env.KANDELO_PYTHON_WASM ?? LEGACY_PYTHON_WASM;
  const outputPath = process.env.KANDELO_PYTHON_VFS_OUT ??
    join(REPO_ROOT, "apps", "browser-demos", "public", "python.kandelo-disk");
  if (!existsSync(pythonPath)) {
    throw new Error(`required CPython VFS input missing: ${pythonPath}`);
  }
  await buildPythonVfsImage({
    python: new Uint8Array(readFileSync(pythonPath)),
    runtimeRoot,
    outputPath,
  });
}

const invokedPath = process.argv[1]
  ? pathToFileURL(resolve(process.argv[1])).href
  : "";
if (import.meta.url === invokedPath) {
  main().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
