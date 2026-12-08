/** Prepare the source and generated inputs for the WordPress contents manifest. */
import { chmodSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  WORDPRESS_CONFIG_INIT_SCRIPT,
  WORDPRESS_DEMO_ADMIN_EMAIL_MU_PLUGIN,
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
  WORDPRESS_DEFAULT_ADMIN_PASSWORD,
  WORDPRESS_DEFAULT_ADMIN_USER,
  preinstallWordPressSqlite,
} from "./wordpress-preinstall";
import { resolveWordPressCoreSource, resolveWordPressSqlitePluginSource } from "./wordpress-source-layout";

const repo = fileURLToPath(new URL("../../..", import.meta.url));
const phpUser = { uid: 65534, gid: 65534 };

function prepareSources(output: string): void {
  mkdirSync(output, { recursive: true });
  const inputs = {
    "wordpress-source-path": resolveWordPressCoreSource(repo),
    "sqlite-source-path": resolveWordPressSqlitePluginSource(repo),
    "wp-template": wordpressConfigTemplate("sqlite"),
    "wp-init": WORDPRESS_CONFIG_INIT_SCRIPT,
    "wp-config": renderWordPressConfig("sqlite", "/app", "http"),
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

function stageState(fs: VfsImageFilesystem, path: string, destination: string): void {
  const { mode, uid, gid, deferred } = fs.lstat(path);
  if (uid !== phpUser.uid || gid !== phpUser.gid) {
    throw new Error(`Unexpected WordPress build-state owner at ${path}`);
  }
  if ((mode & 0o170000) === 0o040000) {
    mkdirSync(destination, { recursive: true });
    for (const name of fs.readDirNames(path)) {
      if (name !== "." && name !== "..") stageState(fs, `${path}/${name}`, join(destination, name));
    }
  } else if ((mode & 0o170000) === 0o100000 && !deferred) {
    writeFileSync(destination, fs.readFile(path));
  } else {
    throw new Error(`Expected resident WordPress build state at ${path}`);
  }
  chmodSync(destination, mode & 0o7777);
}

async function generateState(input: string, php: string, kernel: string, output: string): Promise<void> {
  const fs = loadBuildGuestImage(input);
  const programs = { php: new Uint8Array(readFileSync(php)), kernel: new Uint8Array(readFileSync(kernel)) };
  await preinstallWordPressSqlite(fs, programs);
  await prewarmOpcache(fs, {
    sourceRoots: ["/srv/www"],
    label: "wp",
    cacheOwner: phpUser,
    programs,
    determinismSeed: 0,
    excludePaths: [
      "/srv/www/html/wp-config.php",
      "/srv/www/html/wp-includes/SimplePie/autoloader.php",
    ],
  });
  stageState(fs, "/var/lib/wordpress/sqlite", join(output, "sqlite-data"));
  stageState(fs, CACHE_DIR, join(output, "opcache"));
}

const [action, ...args] = process.argv.slice(2);
if (action === "sources" && args.length === 1) {
  prepareSources(args[0]);
} else if (action === "state" && args.length === 4) {
  const [input, php, kernel, output] = args;
  await generateState(input, php, kernel, output);
} else {
  throw new Error("Usage: stage-wordpress-build.ts sources OUTPUT | state IMAGE PHP.wasm KERNEL.wasm OUTPUT");
}
