import { installProductManifest } from "./product-manifest";
import { installImageSessions } from "./image-session-files";
/**
 * Build a fully-bootable VFS image for the nginx + PHP-FPM demo. The image
 * starts from shell.kandelo-disk, then dinit, the first user process, brings up php-fpm on :9000
 * and nginx on :8080 (depends-on chain ensures php-fpm is up first).
 *
 * Produces: apps/browser-demos/public/nginx-php.vfs
 *
 * Usage: npx tsx images/vfs/scripts/build-nginx-php-vfs-image.ts
 */
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { resolveBinary, findRepoRoot } from "../../../host/src/binary-resolver";
import { ensureFile } from "./source-extract-helper";
import {
  addDinitManifest,
  type DinitBinaryInputs,
} from "./dinit-image-helpers";
import { prewarmOpcache } from "./opcache-prewarm";
import {
  loadShellBaseFileSystem,
  loadShellBaseFileSystemFromImage,
  saveShellDerivedVfsImage,
} from "./package-shell-vfs-build";
import {
  SHELL_DERIVED_VFS_PROFILE_MAX_BYTES,
} from "../../../web-libs/kandelo-session/src/vfs-capacity";

const OUT_FILE = join(findRepoRoot(), "apps", "browser-demos", "public", "nginx-php-vfs.kandelo-disk");
const NGINX_PHP_IMAGE_MAX_BYTES = SHELL_DERIVED_VFS_PROFILE_MAX_BYTES;




// opcache: file-cache backend, populated at build time by
// prewarmOpcache (see end of main()). See build-wp-vfs-image.ts for
// the rationale. Timestamp revalidation stays enabled so files edited from
// the demo terminal are reflected after a browser reload.


// Runtime location of the demo SQLite database. PHP-FPM (running as `nobody`)
// creates and seeds it on the first request, so /var/lib/php-demo must be
// world-writable. The path is shared by the Adminer landing page and any
// terminal/PHP inspection.

// Sample database seeded on first request. A small bookstore schema gives
// Adminer real tables, rows, and a foreign key to browse and edit.

// Landing page: Adminer, auto-connected to the pre-seeded SQLite database.
//
// The database is created by PHP-FPM itself on the first request using the
// runtime pdo_sqlite driver (statically linked into php-fpm.wasm) rather than
// baked in from the Node builder, so the demo shows genuine system state. On
// the bare landing request (empty query string) we inject a one-shot SQLite
// login; Adminer then redirects to its normal ?sqlite=... URLs, so the
// injection never re-fires and cannot loop.

// Secondary page kept at /info.php: the original PHP-FPM status view.

export interface NginxPhpVfsImageBuildInputs {
  shellImage?: Uint8Array;
  nginx: Uint8Array;
  phpFpm: Uint8Array;
  /** Adminer's single-file PHP release, served as the demo landing page. */
  adminer: Uint8Array;
  dinit?: DinitBinaryInputs;
  buildPrograms?: {
    php: Uint8Array;
    kernel: Uint8Array;
  };
  outputPath: string;
}

export async function buildNginxPhpVfsImage(
  inputs: NginxPhpVfsImageBuildInputs,
): Promise<void> {
  console.log("Loading shell base image...");
  const fs = inputs.shellImage === undefined
    ? await loadShellBaseFileSystem(NGINX_PHP_IMAGE_MAX_BYTES)
    : await loadShellBaseFileSystemFromImage(
        inputs.shellImage,
        NGINX_PHP_IMAGE_MAX_BYTES,
      );
  installProductManifest(fs, "nginx-php#base", {
    nginx: inputs.nginx,
    "php-fpm": inputs.phpFpm,
    adminer: inputs.adminer,
  });

  // Prewarm opcache: compile the demo's router and document-root PHP
  // files into the file cache so the first request doesn't pay the parse
  // cost. See build-wp-vfs-image.ts for the full rationale.
  await prewarmOpcache(fs, {
    sourceRoots: ["/srv/www"],
    label: "nginx-php",
    determinismSeed: 0,
    cacheOwner: { uid: 65534, gid: 65534 }, // FPM's nobody account.
    programs: inputs.buildPrograms,
  });

  // dinit + service tree. nginx depends on php-fpm so the FastCGI port
  // is up by the time nginx accepts its first request.
  addDinitManifest(fs, "nginx-php#services", { binaries: inputs.dinit });
  installProductManifest(fs, "nginx-php#demo");

  installImageSessions(fs, "nginx-php-vfs");
  await saveShellDerivedVfsImage(fs, inputs.outputPath);
}

// Adminer ships as one self-contained PHP file with no archive, so it does not
// fit the package resolver's archive/repository source schema. It is fetched
// and sha256-verified directly here instead. These constants also appear as
// provenance in images/vfs/products/browser-nginx-php.toml; bumping them
// invalidates the image cache because this file is a declared build input.
const ADMINER_URL =
  "https://github.com/vrana/adminer/releases/download/v4.8.1/adminer-4.8.1-en.php";
const ADMINER_SHA256 =
  "4ec36be619bb571e2b5a5d4051bfe06f3fcadb3004969b993f2535f6ce28116b";

/**
 * Resolve Adminer's single-file PHP release. A hermetic build can pre-stage
 * the directory containing it via WASM_POSIX_DEP_ADMINER_DIR; otherwise the
 * pinned file is fetched and sha256-verified from its upstream release.
 */
function resolveAdminerSource(): string {
  const alias = process.env.WASM_POSIX_DEP_ADMINER_DIR;
  if (alias !== undefined) {
    return join(alias, "adminer.php");
  }
  return ensureFile({
    url: ADMINER_URL,
    sha256: ADMINER_SHA256,
    cacheKey: "adminer",
  });
}

async function main(): Promise<void> {
  const shellRoot = process.env.WASM_POSIX_DEP_SHELL_DIR;
  const nginxRoot = process.env.WASM_POSIX_DEP_NGINX_DIR;
  const phpRoot = process.env.WASM_POSIX_DEP_PHP_DIR;
  const dinitRoot = process.env.WASM_POSIX_DEP_DINIT_DIR;
  const kernelRoot = process.env.WASM_POSIX_DEP_KERNEL_DIR;
  await buildNginxPhpVfsImage({
    shellImage: shellRoot === undefined
      ? undefined
      : new Uint8Array(readFileSync(join(shellRoot, "shell.kandelo-disk"))),
    adminer: new Uint8Array(readFileSync(resolveAdminerSource())),
    nginx: new Uint8Array(readFileSync(nginxRoot === undefined
      ? resolveBinary("programs/nginx.wasm")
      : join(nginxRoot, "nginx.wasm"))),
    phpFpm: new Uint8Array(readFileSync(phpRoot === undefined
      ? resolveBinary("programs/php/php-fpm.wasm")
      : join(phpRoot, "php-fpm.wasm"))),
    dinit: dinitRoot === undefined
      ? undefined
      : {
          dinit: new Uint8Array(readFileSync(join(dinitRoot, "dinit.wasm"))),
          dinitctl: new Uint8Array(
            readFileSync(join(dinitRoot, "dinitctl.wasm")),
          ),
        },
    buildPrograms: phpRoot === undefined || kernelRoot === undefined
      ? undefined
      : {
          php: new Uint8Array(readFileSync(join(phpRoot, "php.wasm"))),
          kernel: new Uint8Array(
            readFileSync(join(kernelRoot, "kandelo-kernel.wasm")),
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
