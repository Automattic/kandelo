import { installProductManifest } from "./product-manifest";
import { installImageSessions } from "./image-session-files";
/**
 * Build a fully-bootable VFS image for the nginx + Python (wsgiref) Notes
 * API demo. The image starts from shell.kandelo-disk, then dinit, the first user
 * process, brings up the Python WSGI app on 127.0.0.1:8000 and nginx on
 * :8080 (depends-on chain ensures the app is up first). nginx serves the
 * static app root and reverse-proxies /api/ to the Python app.
 *
 * Produces: apps/browser-demos/public/nginx-python-vfs.kandelo-disk
 *
 * Usage: npx tsx images/vfs/scripts/build-nginx-python-vfs-image.ts
 */
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { resolveBinary, findRepoRoot } from "../../../host/src/binary-resolver";
import {
  addDinitManifest,
  type DinitBinaryInputs,
} from "./dinit-image-helpers";
import {
  loadShellBaseFileSystem,
  loadShellBaseFileSystemFromImage,
  saveShellDerivedVfsImage,
} from "./package-shell-vfs-build";
import { SHELL_DERIVED_VFS_PROFILE_MAX_BYTES } from "../../../web-libs/kandelo-session/src/vfs-capacity";
import { prewarmPythonBytecode } from "./python-bytecode-prewarm";

const PYTHON_STDLIB = "python3.13";
const APP_DIR = join(
  findRepoRoot(),
  "packages",
  "registry",
  "nginx-python-vfs",
  "app",
);
const OUT_FILE = join(
  findRepoRoot(),
  "apps",
  "browser-demos",
  "public",
  "nginx-python-vfs.kandelo-disk",
);

export interface NginxPythonVfsImageBuildInputs {
  shellImage?: Uint8Array;
  nginx: Uint8Array;
  python: Uint8Array;
  // Host directory holding the extracted CPython runtime closure: expects
  // <runtimeRoot>/lib/python3.13 and <runtimeRoot>/share/licenses/cpython/LICENSE.
  runtimeRoot: string;
  dinit?: DinitBinaryInputs;
  // Exact staged build inputs for the build-time CPython bytecode prewarm
  // (see python-bytecode-prewarm.ts). When omitted, the prewarm is skipped
  // and the image ships source-only stdlib — which the browser cannot import
  // without overflowing the kernel worker's stack. Provided by the resolver
  // build path (kernel-wasm toolchain + staged python.wasm).
  buildPrograms?: {
    python: Uint8Array;
    kernel: Uint8Array;
  };
  outputPath: string;
}

export async function buildNginxPythonVfsImage(
  inputs: NginxPythonVfsImageBuildInputs,
): Promise<void> {
  console.log("Loading shell base image...");
  const fs = inputs.shellImage
    ? await loadShellBaseFileSystemFromImage(
        inputs.shellImage,
        SHELL_DERIVED_VFS_PROFILE_MAX_BYTES,
      )
    : await loadShellBaseFileSystem(SHELL_DERIVED_VFS_PROFILE_MAX_BYTES);

  installProductManifest(fs, "nginx-python#base", { python: inputs.python, nginx: inputs.nginx });
  // Exclude local bytecode before prewarming the staged runtime and app.
  const excludeBytecode = (path: string) =>
    path.split("/").includes("__pycache__") || /\.py[co]$/.test(path);
  installProductManifest(fs, "nginx-python#runtime", {
    "python-runtime": { root: inputs.runtimeRoot, sort: true, exclude: excludeBytecode },
    "notes-app": { root: APP_DIR, sort: true, exclude: excludeBytecode },
  });

  // dinit: nginx depends on notes-app so the WSGI port is up first.
  addDinitManifest(fs, "nginx-python#services", { binaries: inputs.dinit });

  installProductManifest(fs, "nginx-python#env");

  installProductManifest(fs, "nginx-python#demo");

  // Prewarm CPython bytecode: precompile the stdlib and the app to .pyc so
  // the browser loads bytecode via marshal instead of compiling from source
  // on first import — the compile pass overflows the browser kernel worker's
  // fixed stack. See python-bytecode-prewarm.ts for the full rationale.
  let prewarmedPyc = 0;
  if (inputs.buildPrograms) {
    prewarmedPyc = await prewarmPythonBytecode(fs, {
      sourceRoots: [`/usr/lib/${PYTHON_STDLIB}`, "/srv/www/notes"],
      label: "nginx-python",
      programs: inputs.buildPrograms,
    });
  } else {
    console.warn(
      "[python-prewarm] skipped: no kernel/python build programs supplied " +
        "(the browser demo will compile stdlib from source and may overflow " +
        "the kernel worker stack)",
    );
  }

  installImageSessions(fs, "nginx-python-vfs");
  await saveShellDerivedVfsImage(fs, inputs.outputPath);
  console.log(
    `nginx-python VFS: interpreter + stdlib and notes app ` +
      `+ ${prewarmedPyc} prewarmed .pyc`,
  );
}

async function main(): Promise<void> {
  const shellRoot = process.env.WASM_POSIX_DEP_SHELL_DIR;
  const nginxRoot = process.env.WASM_POSIX_DEP_NGINX_DIR;
  const dinitRoot = process.env.WASM_POSIX_DEP_DINIT_DIR;
  const runtimeRoot = process.env.KANDELO_PYTHON_RUNTIME_ROOT;
  const pythonWasm = process.env.KANDELO_PYTHON_WASM;
  const kernelRoot = process.env.WASM_POSIX_DEP_KERNEL_DIR;
  if (!runtimeRoot || !pythonWasm) {
    throw new Error(
      "KANDELO_PYTHON_RUNTIME_ROOT and KANDELO_PYTHON_WASM are required",
    );
  }
  const pythonBytes = new Uint8Array(readFileSync(pythonWasm));
  await buildNginxPythonVfsImage({
    shellImage: shellRoot
      ? new Uint8Array(readFileSync(join(shellRoot, "shell.kandelo-disk")))
      : undefined,
    nginx: new Uint8Array(
      readFileSync(
        nginxRoot ? join(nginxRoot, "nginx.wasm") : resolveBinary("programs/nginx.wasm"),
      ),
    ),
    python: pythonBytes,
    runtimeRoot,
    dinit: dinitRoot
      ? {
          dinit: new Uint8Array(readFileSync(join(dinitRoot, "dinit.wasm"))),
          dinitctl: new Uint8Array(readFileSync(join(dinitRoot, "dinitctl.wasm"))),
        }
      : undefined,
    buildPrograms: kernelRoot
      ? {
          python: pythonBytes,
          kernel: new Uint8Array(
            readFileSync(join(kernelRoot, "kandelo-kernel.wasm")),
          ),
        }
      : undefined,
    outputPath: process.argv[2] ?? OUT_FILE,
  });
}

const invokedPath = process.argv[1] ? pathToFileURL(resolve(process.argv[1])).href : "";
if (import.meta.url === invokedPath) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
