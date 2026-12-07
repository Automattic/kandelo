import { installProductManifest } from "./product-manifest";
import { installImageSessions } from "./image-session-files";
/**
 * Build a fully-bootable VFS image for the nginx demo. The image starts from
 * shell.kandelo-disk, then adds dinit as the first user process, nginx, the nginx
 * config + static content, and a single dinit service file. The browser demo
 * just fetches the image and boots — no JS-side orchestration.
 *
 * Produces: apps/browser-demos/public/nginx.vfs
 *
 * Usage: npx tsx images/vfs/scripts/build-nginx-vfs-image.ts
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
import {
  SHELL_DERIVED_VFS_PROFILE_MAX_BYTES,
} from "../../../web-libs/kandelo-session/src/vfs-capacity";

const REPO_ROOT = findRepoRoot();
const OUT_FILE = join(REPO_ROOT, "apps", "browser-demos", "public", "nginx-vfs.kandelo-disk");
const NGINX_IMAGE_MAX_BYTES = SHELL_DERIVED_VFS_PROFILE_MAX_BYTES;

export interface NginxVfsImageBuildInputs {
  shellImage?: Uint8Array;
  nginx: Uint8Array;
  dinit?: DinitBinaryInputs;
  outputPath: string;
}

export async function buildNginxVfsImage(
  inputs: NginxVfsImageBuildInputs,
): Promise<void> {
  console.log("Loading shell base image...");
  const fs = inputs.shellImage === undefined
    ? await loadShellBaseFileSystem(NGINX_IMAGE_MAX_BYTES)
    : await loadShellBaseFileSystemFromImage(
        inputs.shellImage,
        NGINX_IMAGE_MAX_BYTES,
      );
  installProductManifest(fs, "nginx#base", { nginx: inputs.nginx });

  // dinit + service tree
  addDinitManifest(fs, "nginx#services", { binaries: inputs.dinit });
  installProductManifest(fs, "nginx#demo");

  installImageSessions(fs, "nginx-vfs");
  await saveShellDerivedVfsImage(fs, inputs.outputPath);
}

async function main(): Promise<void> {
  const shellRoot = process.env.WASM_POSIX_DEP_SHELL_DIR;
  const nginxRoot = process.env.WASM_POSIX_DEP_NGINX_DIR;
  const dinitRoot = process.env.WASM_POSIX_DEP_DINIT_DIR;
  await buildNginxVfsImage({
    shellImage: shellRoot === undefined
      ? undefined
      : new Uint8Array(readFileSync(join(shellRoot, "shell.kandelo-disk"))),
    nginx: new Uint8Array(readFileSync(nginxRoot === undefined
      ? resolveBinary("programs/nginx.wasm")
      : join(nginxRoot, "nginx.wasm"))),
    dinit: dinitRoot === undefined
      ? undefined
      : {
          dinit: new Uint8Array(readFileSync(join(dinitRoot, "dinit.wasm"))),
          dinitctl: new Uint8Array(
            readFileSync(join(dinitRoot, "dinitctl.wasm")),
          ),
        },
    outputPath: process.argv[2] ?? OUT_FILE,
  });
}

const invokedPath = process.argv[1]
  ? pathToFileURL(resolve(process.argv[1])).href
  : "";
if (import.meta.url === invokedPath) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
