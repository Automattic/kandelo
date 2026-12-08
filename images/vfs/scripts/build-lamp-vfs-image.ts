import { installProductManifest } from "./product-manifest";
import { installImageSessions } from "./image-session-files";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
/**
 * Build a fully-bootable VFS image for the WordPress + MariaDB (LAMP)
 * browser demo. The image starts from shell.kandelo-disk, then dinit, the first
 * user process, brings up the full stack:
 *
 *   mariadb           (process)  — starts from a build-time-initialized /var/lib/mysql
 *   wp-config-init    (internal) — dependency marker. The browser host writes
 *                                  runtime wp-config.php before dinit starts.
 *   smtp-capture      (process)  — local SMTP sink storing mail under /var/mail
 *   wordpress-secrets (scripted) — this machine's WordPress keys, on first boot
 *   mariadb-ready     (scripted) — waits for the MariaDB socket
 *   php-fpm           (process)  — depends-on mariadb-ready, wp-config-init,
 *                                  smtp-capture, wordpress-secrets
 *   nginx             (process)  — depends-on php-fpm
 *
 * Produces: apps/browser-demos/public/lamp.vfs
 */
import { readFileSync, existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { resolveBinary, findRepoRoot } from "../../../host/src/binary-resolver";
import {
  writeVfsFile,
} from "./vfs-image-helpers";
import {
  addDinitManifest,
  type DinitBinaryInputs,
} from "./dinit-image-helpers";
import { ensureSourceExtract } from "./source-extract-helper";
import { prewarmOpcache } from "./opcache-prewarm";
import {
  WORDPRESS_CONFIG_INIT_SCRIPT,
  WORDPRESS_DEMO_ADMIN_EMAIL_MU_PLUGIN,
  patchWordPressMysqliPersistentSource,
  renderWordPressConfig,
  wordpressConfigTemplate,
} from "../../../apps/browser-demos/lib/init/wordpress-runtime-config";
import {
  populateSmtpCaptureConfig,
  wordpressSmtpCaptureMuPlugin,
} from "./smtp-capture-helpers";
import {
  populateWordPressFirstBootSecrets,
} from "./wordpress-first-boot";
import { MYSQL_BENCHMARK_PHP } from "../../../apps/browser-demos/lib/init/mysql-benchmark";
import {
  loadShellBaseFileSystem,
  loadShellBaseFileSystemFromImage,
  saveShellDerivedVfsImage,
} from "./package-shell-vfs-build";
import {
  SHELL_DERIVED_VFS_PROFILE_MAX_BYTES,
} from "../../../web-libs/kandelo-session/src/vfs-capacity";
import { preinstallWordPressMariaDb } from "./wordpress-preinstall";
import {
  copyWordPressCoreSource,
  resolveWordPressCoreSource,
} from "./wordpress-source-layout";
import { prepareMariadbWritableDirectories } from "./mariadb-image-helpers";

const REPO_ROOT = findRepoRoot();
const BROWSER_DIR = join(REPO_ROOT, "apps", "browser-demos");
// WordPress + MariaDB source-tree fallbacks so the demo builds in a
// fetch-only checkout. The mariadbd binary comes from the resolver;
// the system_tables SQL files are shipped only in the upstream MariaDB
// source tarball, so we extract them on demand the same way
// the standalone MariaDB build does.
const MARIADB_LEGACY_INSTALL = join(REPO_ROOT, "packages", "registry", "mariadb", "mariadb-install");
const OUT_FILE = join(BROWSER_DIR, "public", "lamp.kandelo-disk");
const LAMP_IMAGE_MAX_BYTES = SHELL_DERIVED_VFS_PROFILE_MAX_BYTES;

function populateMariadb(
  fs: VfsImageFilesystem,
  mariadbd: Uint8Array,
  systemTablesDirectory: string,
): void {
  const systemTablesSql = readFileSync(
    join(systemTablesDirectory, "mysql_system_tables.sql"),
    "utf-8",
  );
  const systemDataSql = readFileSync(
    join(systemTablesDirectory, "mysql_system_tables_data.sql"),
    "utf-8",
  );
  const bootstrapSql = `use mysql;\n${systemTablesSql}\n${systemDataSql}\nCREATE DATABASE IF NOT EXISTS wordpress;\n`;
  installProductManifest(fs, "lamp#mariadb", {
    mariadbd,
    "bootstrap-sql": new TextEncoder().encode(bootstrapSql),
  });
}


const decoder = new TextDecoder();

function patchWordPressPersistentMysqli(fs: VfsImageFilesystem): void {
  for (const path of [
    "/srv/www/html/wp-includes/class-wpdb.php",
    "/srv/www/html/wp-includes/wp-db.php",
  ]) {
    const source = readOptionalVfsText(fs, path);
    if (source === null) continue;
    const patched = patchWordPressMysqliPersistentSource(source);
    if (patched !== source) writeVfsFile(fs, path, patched);
  }
}

function readOptionalVfsText(fs: VfsImageFilesystem, path: string): string | null {
  try {
    const st = fs.stat(path);
    const fd = fs.open(path, 0, 0);
    try {
      const out = new Uint8Array(st.size);
      let off = 0;
      while (off < out.byteLength) {
        const n = fs.read(fd, out.subarray(off), null, out.byteLength - off);
        if (n <= 0) break;
        off += n;
      }
      return decoder.decode(out.subarray(0, off));
    } finally {
      fs.close(fd);
    }
  } catch {
    return null;
  }
}

export interface LampVfsImageBuildInputs {
  shellImage?: Uint8Array;
  wordpressDirectory: string;
  mariadbSystemTablesDirectory: string;
  mariadbd: Uint8Array;
  nginx: Uint8Array;
  phpFpm: Uint8Array;
  msmtpd: Uint8Array;
  dinit?: DinitBinaryInputs;
  buildPrograms?: {
    kernel: Uint8Array;
    php: Uint8Array;
    mariadb: Uint8Array;
  };
  outputPath: string;
}

export async function buildLampVfsImage(
  inputs: LampVfsImageBuildInputs,
): Promise<void> {
  console.log("Loading shell base image...");
  const fs = inputs.shellImage === undefined
    ? await loadShellBaseFileSystem(LAMP_IMAGE_MAX_BYTES)
    : await loadShellBaseFileSystemFromImage(
        inputs.shellImage,
        LAMP_IMAGE_MAX_BYTES,
      );
  prepareMariadbWritableDirectories(fs);
  installProductManifest(fs, "lamp#binaries", {
    nginx: inputs.nginx,
    "php-fpm": inputs.phpFpm,
    msmtpd: inputs.msmtpd,
  });

  console.log("Writing MariaDB binary + bootstrap SQL...");
  populateMariadb(fs, inputs.mariadbd, inputs.mariadbSystemTablesDirectory);

  installProductManifest(fs, "lamp#config");
  populateSmtpCaptureConfig(fs);
  populateWordPressFirstBootSecrets(fs);

  // Build-time MariaDB bootstrap script + default wp-config. The browser host
  // overwrites wp-config.php with the current page prefix/protocol before dinit starts.
  installProductManifest(fs, "lamp#bootstrap");
  installProductManifest(fs, "lamp#app-config", {
    "wp-template": new TextEncoder().encode(wordpressConfigTemplate("mariadb")),
    "wp-init": new TextEncoder().encode(WORDPRESS_CONFIG_INIT_SCRIPT),
    "wp-config": new TextEncoder().encode(renderWordPressConfig("mariadb", "/app", "http")),
    "mysql-benchmark": new TextEncoder().encode(MYSQL_BENCHMARK_PHP),
    "smtp-plugin": new TextEncoder().encode(wordpressSmtpCaptureMuPlugin()),
    "admin-email-plugin": new TextEncoder().encode(WORDPRESS_DEMO_ADMIN_EMAIL_MU_PLUGIN),
  });

  console.log("Writing WordPress core files...");
  const wpCount = copyWordPressCoreSource(fs, inputs.wordpressDirectory);
  installProductManifest(fs, "lamp#uploads");
  patchWordPressPersistentMysqli(fs);
  console.log(`  WordPress core: ${wpCount} files`);

  // Service tree
  installProductManifest(fs, "lamp#readiness");
  addDinitManifest(fs, "lamp#services", { binaries: inputs.dinit });

  await preinstallWordPressMariaDb(fs, inputs.buildPrograms);

  // Prewarm opcache so PHP-FPM can load the compiled files on its first request.
  await prewarmOpcache(fs, {
    sourceRoots: ["/srv/www"],
    label: "lamp",
    cacheOwner: { uid: 65534, gid: 65534 }, // FPM's nobody account.
    programs: inputs.buildPrograms,
    determinismSeed: 0,
    excludePaths: [
      "/srv/www/html/wp-config.php",
      "/srv/www/html/wp-includes/SimplePie/autoloader.php",
    ],
  });
  installProductManifest(fs, "lamp#demo");

  installImageSessions(fs, "lamp");
  await saveShellDerivedVfsImage(fs, inputs.outputPath);
  console.log(`${wpCount} WordPress files total`);
}

function resolveLegacySystemTablesDirectory(): string {
  const installed = join(MARIADB_LEGACY_INSTALL, "share", "mysql");
  if (
    existsSync(join(installed, "mysql_system_tables.sql")) &&
    existsSync(join(installed, "mysql_system_tables_data.sql"))
  ) {
    return installed;
  }
  return join(ensureSourceExtract("mariadb", REPO_ROOT), "scripts");
}

export function resolveLampSystemTablesDirectory(
  mariadbRoot: string | undefined = process.env.WASM_POSIX_DEP_MARIADB_DIR,
  directFallback: () => string = resolveLegacySystemTablesDirectory,
): string {
  return mariadbRoot === undefined
    ? directFallback()
    : join(mariadbRoot, "share", "mysql");
}

async function main(): Promise<void> {
  const shellRoot = process.env.WASM_POSIX_DEP_SHELL_DIR;
  const mariadbRoot = process.env.WASM_POSIX_DEP_MARIADB_DIR;
  const nginxRoot = process.env.WASM_POSIX_DEP_NGINX_DIR;
  const phpRoot = process.env.WASM_POSIX_DEP_PHP_DIR;
  const dinitRoot = process.env.WASM_POSIX_DEP_DINIT_DIR;
  const msmtpdRoot = process.env.WASM_POSIX_DEP_MSMTPD_DIR;
  const kernelRoot = process.env.WASM_POSIX_DEP_KERNEL_DIR;
  const mariadbd = new Uint8Array(
    readFileSync(mariadbRoot === undefined
      ? resolveBinary("programs/mariadb/mariadbd.wasm")
      : join(mariadbRoot, "mariadbd.wasm")),
  );
  await buildLampVfsImage({
    shellImage: shellRoot === undefined
      ? undefined
      : new Uint8Array(readFileSync(join(shellRoot, "shell.kandelo-disk"))),
    wordpressDirectory: resolveWordPressCoreSource(REPO_ROOT),
    mariadbSystemTablesDirectory: resolveLampSystemTablesDirectory(mariadbRoot),
    mariadbd,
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
          mariadb: mariadbd,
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
