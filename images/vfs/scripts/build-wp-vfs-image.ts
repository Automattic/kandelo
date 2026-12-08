import { installProductManifest } from "./product-manifest";
import { installImageSessions } from "./image-session-files";
/**
 * Build a fully-bootable VFS image for the WordPress browser demo. The image
 * starts from shell.kandelo-disk, then dinit, the first user process, brings up:
 *
 *   wp-config-init (internal) + smtp-capture (process)
 *     + wordpress-secrets (scripted; this machine's keys, on first boot)
 *       → php-fpm (process) → nginx (process)
 *
 * The browser host overwrites wp-config.php with the page-supplied
 * @@APP_PATH@@ and @@PROTO@@ values before dinit starts. Keeping that
 * substitution host-side avoids a shell fork during service boot.
 *
 * Produces: apps/browser-demos/public/wordpress.vfs
 */
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { resolveBinary, findRepoRoot } from "../../../host/src/binary-resolver";
import {
  addDinitManifest,
  type DinitBinaryInputs,
} from "./dinit-image-helpers";
import { prewarmOpcache } from "./opcache-prewarm";
import {
  populateSmtpCaptureConfig,
  wordpressSmtpCaptureMuPlugin,
} from "./smtp-capture-helpers";
import {
  populateWordPressFirstBootSecrets,
} from "./wordpress-first-boot";
import {
  loadShellBaseFileSystem,
  loadShellBaseFileSystemFromImage,
  saveShellDerivedVfsImage,
} from "./package-shell-vfs-build";
import {
  SHELL_DERIVED_VFS_PROFILE_MAX_BYTES,
} from "../../../web-libs/kandelo-session/src/vfs-capacity";
import {
  WORDPRESS_CONFIG_INIT_SCRIPT,
  WORDPRESS_DEMO_ADMIN_EMAIL_MU_PLUGIN,
  renderWordPressConfig,
  wordpressConfigTemplate,
} from "../../../apps/browser-demos/lib/init/wordpress-runtime-config";
import { preinstallWordPressSqlite } from "./wordpress-preinstall";
import {
  copyWordPressCoreSource,
  materializeWordPressSqlitePlugin,
  resolveWordPressCoreSource,
  resolveWordPressSqlitePluginSource,
} from "./wordpress-source-layout";

const REPO_ROOT = findRepoRoot();
const BROWSER_DIR = join(REPO_ROOT, "apps", "browser-demos");
const OUT_FILE = join(BROWSER_DIR, "public", "wordpress.kandelo-disk");
const PHP_FPM_UID = 65534;
const PHP_FPM_GID = 65534;
// WordPress layers service binaries and application data on the complete
// canonical shell, so its product profile must admit that 512 MiB base.
const WORDPRESS_IMAGE_MAX_BYTES = SHELL_DERIVED_VFS_PROFILE_MAX_BYTES;

// --- Service configs (reuse logic from init modules) ---

// --- Main ---

export interface WordPressVfsImageBuildInputs {
  shellImage?: Uint8Array;
  wordpressDirectory: string;
  sqliteDirectory: string;
  nginx: Uint8Array;
  phpFpm: Uint8Array;
  msmtpd: Uint8Array;
  dinit?: DinitBinaryInputs;
  buildPrograms?: {
    kernel: Uint8Array;
    php: Uint8Array;
  };
  outputPath: string;
}

export async function buildWordPressVfsImage(
  inputs: WordPressVfsImageBuildInputs,
): Promise<void> {
  console.log("Loading shell base image...");
  const fs = inputs.shellImage === undefined
    ? await loadShellBaseFileSystem(WORDPRESS_IMAGE_MAX_BYTES)
    : await loadShellBaseFileSystemFromImage(
        inputs.shellImage,
        WORDPRESS_IMAGE_MAX_BYTES,
      );

  console.log("Populating WordPress service configs...");
  installProductManifest(fs, "wordpress#config");
  populateSmtpCaptureConfig(fs);
  populateWordPressFirstBootSecrets(fs);

  console.log("Writing nginx + php-fpm + msmtpd binaries...");
  installProductManifest(fs, "wordpress#binaries", {
    nginx: inputs.nginx,
    "php-fpm": inputs.phpFpm,
    msmtpd: inputs.msmtpd,
  });

  // Template + default wp-config. The browser host overwrites wp-config.php
  // with the current page prefix/protocol before dinit starts.
  installProductManifest(fs, "wordpress#app-config", {
    "wp-template": new TextEncoder().encode(wordpressConfigTemplate("sqlite")),
    "wp-init": new TextEncoder().encode(WORDPRESS_CONFIG_INIT_SCRIPT),
    "wp-config": new TextEncoder().encode(renderWordPressConfig("sqlite", "/app", "http")),
    "smtp-plugin": new TextEncoder().encode(wordpressSmtpCaptureMuPlugin()),
    "admin-email-plugin": new TextEncoder().encode(WORDPRESS_DEMO_ADMIN_EMAIL_MU_PLUGIN),
  });

  // WordPress core files
  console.log("Writing WordPress core files...");
  let wpCount = copyWordPressCoreSource(fs, inputs.wordpressDirectory);
  console.log(`  WordPress core: ${wpCount} files`);

  // SQLite plugin files
  console.log("Writing SQLite plugin files...");
  const sqliteCount = materializeWordPressSqlitePlugin(
    fs,
    inputs.sqliteDirectory,
  );
  console.log(`  SQLite plugin: ${sqliteCount} files`);
  wpCount += sqliteCount;
  installProductManifest(fs, "wordpress#drop-in", {
    "sqlite-source": { root: inputs.sqliteDirectory },
  });
  wpCount += 1;

  // dinit + service tree. nginx → php-fpm → wp-config-init/smtp-capture
  // dependencies ensure wp-config.php is finalized and SMTP is listening
  // before any FastCGI request.
  addDinitManifest(fs, "wordpress#services", { binaries: inputs.dinit });

  await preinstallWordPressSqlite(fs, inputs.buildPrograms);

  // Prewarm opcache: compile the FPM router and every .php under the
  // document root into the file cache at /var/cache/opcache so the first
  // FPM request doesn't pay the parse cost. Issue #493: this collapses
  // the cold-page-render spike from ~900ms to ~450ms in benchmarking.
  await prewarmOpcache(fs, {
    sourceRoots: ["/srv/www"],
    label: "wp",
    cacheOwner: { uid: PHP_FPM_UID, gid: PHP_FPM_GID },
    programs: inputs.buildPrograms,
    determinismSeed: 0,
    excludePaths: [
      "/srv/www/html/wp-config.php",
      "/srv/www/html/wp-includes/SimplePie/autoloader.php",
    ],
  });
  installProductManifest(fs, "wordpress#demo");

  // Save image
  installImageSessions(fs, "wordpress");
  await saveShellDerivedVfsImage(fs, inputs.outputPath);
  console.log(`${wpCount} WordPress files total`);
}

async function main(): Promise<void> {
  const shellRoot = process.env.WASM_POSIX_DEP_SHELL_DIR;
  const nginxRoot = process.env.WASM_POSIX_DEP_NGINX_DIR;
  const phpRoot = process.env.WASM_POSIX_DEP_PHP_DIR;
  const dinitRoot = process.env.WASM_POSIX_DEP_DINIT_DIR;
  const msmtpdRoot = process.env.WASM_POSIX_DEP_MSMTPD_DIR;
  const kernelRoot = process.env.WASM_POSIX_DEP_KERNEL_DIR;
  await buildWordPressVfsImage({
    shellImage: shellRoot === undefined
      ? undefined
      : new Uint8Array(readFileSync(join(shellRoot, "shell.kandelo-disk"))),
    wordpressDirectory: resolveWordPressCoreSource(REPO_ROOT),
    sqliteDirectory: resolveWordPressSqlitePluginSource(REPO_ROOT),
    nginx: new Uint8Array(readFileSync(nginxRoot === undefined
      ? resolveBinary("programs/nginx.wasm")
      : join(nginxRoot, "nginx.wasm"))),
    phpFpm: new Uint8Array(readFileSync(phpRoot === undefined
      ? resolveBinary("programs/php/php-fpm.wasm")
      : join(phpRoot, "php-fpm.wasm"))),
    msmtpd: new Uint8Array(readFileSync(msmtpdRoot === undefined
      ? resolveBinary("programs/msmtpd.wasm")
      : join(msmtpdRoot, "msmtpd.wasm"))),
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
