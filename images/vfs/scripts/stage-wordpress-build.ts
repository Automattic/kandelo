/** Prepare the source and generated inputs for the WordPress contents manifests. */
import { chmodSync, cpSync, lstatSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { MYSQL_BENCHMARK_PHP } from "../../../apps/browser-demos/lib/init/mysql-benchmark";
import {
  WORDPRESS_CONFIG_INIT_SCRIPT,
  WORDPRESS_DEMO_ADMIN_EMAIL_MU_PLUGIN,
  patchWordPressMysqliPersistentSource,
  renderWordPressConfig,
  wordpressConfigTemplate,
} from "../../../apps/browser-demos/lib/init/wordpress-runtime-config";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import { loadBuildGuestImage } from "./build-guest-image";
import { CACHE_DIR, prewarmOpcache } from "./opcache-prewarm";
import { wordpressSmtpCaptureMuPlugin } from "./smtp-capture-helpers";
import {
  WORDPRESS_SECRETS_PLACEHOLDER,
  wordpressAdminRehashMuPlugin,
  wordpressSecretsScript,
} from "./wordpress-first-boot";
import {
  MYSQL_GID,
  MYSQL_UID,
  WORDPRESS_DEFAULT_ADMIN_PASSWORD,
  WORDPRESS_DEFAULT_ADMIN_USER,
  preinstallWordPressMariaDb,
  preinstallWordPressSqlite,
} from "./wordpress-preinstall";
import { resolveWordPressCoreSource, resolveWordPressSqlitePluginSource } from "./wordpress-source-layout";

const repo = fileURLToPath(new URL("../../..", import.meta.url));
const phpUser = { uid: 65534, gid: 65534 };
const mysqlUser = { uid: MYSQL_UID, gid: MYSQL_GID };

function prepareMariaDbInputs(source: string, output: string, systemTables: string) {
  const patchedSource = join(output, "wordpress");
  cpSync(source, patchedSource, { recursive: true, verbatimSymlinks: true });
  const includes = join(patchedSource, "wp-includes");
  const includesStat = lstatSync(includes, { throwIfNoEntry: false });
  if (includesStat && !includesStat.isDirectory()) {
    throw new Error(`Expected a WordPress source directory at ${includes}`);
  }
  for (const name of ["class-wpdb.php", "wp-db.php"]) {
    const path = join(includes, name);
    const stat = lstatSync(path, { throwIfNoEntry: false });
    if (!stat) continue;
    if (!stat.isFile()) throw new Error(`Expected a regular WordPress source file at ${path}`);
    const content = readFileSync(path, "utf8");
    const patched = patchWordPressMysqliPersistentSource(content);
    if (patched !== content) {
      // The resolver's sealed source mode is preserved in this private copy.
      const mode = stat.mode & 0o7777;
      chmodSync(path, mode | 0o200);
      try {
        writeFileSync(path, patched);
      } finally {
        chmodSync(path, mode);
      }
    }
  }
  const tables = readFileSync(join(systemTables, "mysql_system_tables.sql"), "utf8");
  const performance = readFileSync(join(systemTables, "mysql_performance_tables.sql"), "utf8");
  const data = readFileSync(join(systemTables, "mysql_system_tables_data.sql"), "utf8");
  return {
    "wordpress-source-path": patchedSource,
    "mysql-benchmark": MYSQL_BENCHMARK_PHP,
    "bootstrap-sql": `use mysql;\n${tables}\n${performance}\n${data}\nCREATE DATABASE IF NOT EXISTS wordpress;\n`,
  };
}

function prepareSources(output: string, systemTables?: string): void {
  mkdirSync(output, { recursive: true });
  const source = resolveWordPressCoreSource(repo);
  const database = systemTables === undefined ? "sqlite" : "mariadb";
  const inputs = {
    ...(systemTables === undefined
      ? { "wordpress-source-path": source, "sqlite-source-path": resolveWordPressSqlitePluginSource(repo) }
      : prepareMariaDbInputs(source, output, systemTables)),
    "wp-template": wordpressConfigTemplate(database),
    "wp-init": WORDPRESS_CONFIG_INIT_SCRIPT,
    "wp-config": renderWordPressConfig(database, "/app", "http"),
    "smtp-plugin": wordpressSmtpCaptureMuPlugin(),
    "admin-email-plugin": WORDPRESS_DEMO_ADMIN_EMAIL_MU_PLUGIN,
    "admin-rehash": wordpressAdminRehashMuPlugin(
      WORDPRESS_DEFAULT_ADMIN_USER,
      WORDPRESS_DEFAULT_ADMIN_PASSWORD,
    ),
    "secrets-script": wordpressSecretsScript(),
    "secrets-placeholder": WORDPRESS_SECRETS_PLACEHOLDER,
  };
  for (const [name, content] of Object.entries(inputs)) {
    writeFileSync(join(output, name), content);
  }
}

function stageState(
  fs: VfsImageFilesystem,
  path: string,
  destination: string,
  owner: { uid: number; gid: number },
): void {
  const { mode, uid, gid, deferred } = fs.lstat(path);
  if (uid !== owner.uid || gid !== owner.gid) {
    throw new Error(`Unexpected WordPress build-state owner at ${path}`);
  }
  if ((mode & 0o170000) === 0o040000) {
    mkdirSync(destination, { recursive: true });
    for (const name of fs.readDirNames(path)) {
      if (name !== "." && name !== "..") stageState(fs, `${path}/${name}`, join(destination, name), owner);
    }
  } else if ((mode & 0o170000) === 0o100000 && !deferred) {
    writeFileSync(destination, fs.readFile(path));
  } else {
    throw new Error(`Expected resident WordPress build state at ${path}`);
  }
  chmodSync(destination, mode & 0o7777);
}

async function generateState(
  input: string,
  php: string,
  phpFpm: string,
  kernel: string,
  output: string,
  mariadb?: string,
): Promise<void> {
  const fs = loadBuildGuestImage(input);
  const programs = {
    php: new Uint8Array(readFileSync(php)),
    phpFpm: new Uint8Array(readFileSync(phpFpm)),
    kernel: new Uint8Array(readFileSync(kernel)),
    mariadb: mariadb === undefined ? undefined : new Uint8Array(readFileSync(mariadb)),
  };
  if (mariadb === undefined) {
    await preinstallWordPressSqlite(fs, programs);
    stageState(fs, "/var/lib/wordpress/sqlite", join(output, "sqlite-data"), phpUser);
  } else {
    await preinstallWordPressMariaDb(fs, programs);
    stageState(fs, "/var/lib/mysql", join(output, "mysql-data"), mysqlUser);
  }
  await prewarmOpcache(fs, {
    sourceRoots: ["/srv/www"],
    label: mariadb === undefined ? "wp" : "lamp",
    cacheOwner: phpUser,
    programs,
    determinismSeed: 0,
    excludePaths: [
      "/srv/www/html/wp-config.php",
      "/srv/www/html/wp-includes/SimplePie/autoloader.php",
    ],
  });
  stageState(fs, CACHE_DIR, join(output, "opcache"), phpUser);
}

const [action, ...args] = process.argv.slice(2);
if (action === "sources" && (args.length === 1 || args.length === 2)) {
  prepareSources(args[0], args[1]);
} else if (action === "state" && (args.length === 5 || args.length === 6)) {
  const [input, php, phpFpm, kernel, output, mariadb] = args;
  await generateState(input, php, phpFpm, kernel, output, mariadb);
} else {
  throw new Error(
    "Usage: stage-wordpress-build.ts sources OUTPUT [MYSQL_SYSTEM_TABLES] | " +
    "state IMAGE PHP.wasm PHP-FPM.wasm KERNEL.wasm OUTPUT [MARIADBD.wasm]",
  );
}
