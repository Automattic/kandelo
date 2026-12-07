import { installProductManifest, readProductManifest } from "./product-manifest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import type { KandeloImageFs } from "../lib/kandelo-image-fs";
import { writeVfsFile } from "./vfs-image-helpers";
import { createShellDerivedImageFilesystem, resolveVfsArtifact, saveShellDerivedVfsImage } from "./package-shell-vfs-build";
import { copyImageTree, installServiceActivities } from "./service-activities";
import { installImageSessions } from "./image-session-files";
import { parseComputerServices } from "../../../web-libs/kandelo-session/src/computer-services";
import { renderWordPressConfig, wordpressConfigTemplate } from "../../../apps/browser-demos/lib/init/wordpress-runtime-config";

function load(packageName: string, file: string): KandeloImageFs {
  const fs = createShellDerivedImageFilesystem();
  fs.loadImage(new Uint8Array(readFileSync(resolveVfsArtifact(`programs/${file}`, packageName))));
  return fs;
}

function rewrite(fs: KandeloImageFs, path: string, replacements: readonly (readonly [string, string])[]): void {
  let text = new TextDecoder("utf-8", { fatal: true }).decode(fs.readFile(path));
  for (const [before, after] of replacements) {
    if (!text.includes(before)) throw new Error(`${path} is missing expected composition input ${before}`);
    text = text.replaceAll(before, after);
  }
  writeVfsFile(fs, path, text);
}

/** Copy named entries from already verified component images. */
function copyProductEntries(destination: KandeloImageFs, source: KandeloImageFs, fragment: string): void {
  for (const entry of readProductManifest(fragment)) {
    if (entry.kind !== "node" || !entry.artifactSource) {
      throw new Error(`${fragment}: component image entries require artifact_src=`);
    }
    const path = `/${entry.artifactSource}`;
    const mode = source.lstat(path).mode & 0o170000;
    if ((entry.type === "d" && mode !== 0o040000) ||
        (entry.type === "f" && mode !== 0o100000)) {
      throw new Error(`${fragment}: unexpected component entry type at ${path}`);
    }
    copyImageTree(source, destination, path, entry.path);
  }
}

function serviceDeclarations(packageName: string) {
  return parseComputerServices(readFileSync(resolve(`packages/registry/${packageName}/services.json`), "utf8"))
    .map(service => ({ ...service, target: service.id }));
}

export async function buildWebStackImage(output: string): Promise<void> {
  const fs = load("nginx-php-vfs", "nginx-php-vfs.kandelo-disk");
  copyProductEntries(fs, fs, "web-stack#php");
  rewrite(fs, "/etc/dinit.d/web-php", [["/etc/nginx/nginx.conf", "/etc/nginx/php.conf"]]);
  {
    const source = load("nginx-vfs", "nginx-vfs.kandelo-disk");
    copyProductEntries(fs, source, "web-stack#static");
    rewrite(fs, "/etc/nginx/static.conf", [["/srv/www/html", "/srv/www/static"]]);
    installProductManifest(fs, "web-stack#static-service");
  }
  {
    const source = load("nginx-python-vfs", "nginx-python-vfs.kandelo-disk");
    copyProductEntries(fs, source, "web-stack#python");
    rewrite(fs, "/etc/dinit.d/web-python", [["/etc/nginx/nginx.conf", "/etc/nginx/python.conf"]]);
  }
  {
    const source = load("ruby-todo-vfs", "ruby-todo-vfs.kandelo-disk");
    copyProductEntries(fs, source, "web-stack#ruby");
    installProductManifest(fs, "web-stack#ruby-service");
  }
  {
    const source = load("redis-vfs", "redis-vfs.kandelo-disk");
    copyProductEntries(fs, source, "web-stack#redis");
    rewrite(fs, "/etc/dinit.d/redis", [['--save "" --appendonly no', '--save "" --appendonly yes']]);
    installProductManifest(fs, "web-stack#redis-data");
  }
  fs.unlink("/etc/dinit.d/nginx");
  fs.unlink("/usr/share/kandelo/sessions/nginx-php-vfs.json");
  installImageSessions(fs, "web-stack-vfs");
  installServiceActivities(fs, serviceDeclarations("web-stack-vfs"), new Uint8Array(readFileSync(resolveVfsArtifact("programs/service-activity-control.wasm", "service-activity-tools"))), "", syslogdBytes());
  installProductManifest(fs, "web-stack#demo");
  await saveShellDerivedVfsImage(fs, output);
}

/** The syslog daemon these images supervise; staged exactly, never ambient. */
function syslogdBytes(): Uint8Array {
  return new Uint8Array(readFileSync(resolveVfsArtifact("programs/sysklogd/syslogd.wasm", "sysklogd")));
}

export async function buildWordPressFamilyImage(output: string): Promise<void> {
  const fs = load("lamp", "lamp.kandelo-disk");
  const sqlite = load("wordpress", "wordpress.kandelo-disk");
  copyProductEntries(fs, sqlite, "wordpress-family#plugin");
  copyProductEntries(fs, sqlite, "wordpress-family#db-file");
  rewrite(fs, "/etc/wordpress/sqlite-db.php", [["{SQLITE_IMPLEMENTATION_FOLDER_PATH}", "/srv/www/html/wp-content/plugins/sqlite-database-integration"]]);
  installProductManifest(fs, "wordpress-family#sites");
  copyProductEntries(fs, sqlite, "wordpress-family#sqlite-data");
  installProductManifest(fs, "wordpress-family#config", {
    "wp-template": new TextEncoder().encode(wordpressConfigTemplate("selectable")),
    "wp-config": new TextEncoder().encode(renderWordPressConfig("selectable", "/app", "http")),
  });
  rewrite(fs, "/srv/www/fpm-router.php", [[
    "$uri = urldecode(parse_url($_SERVER['REQUEST_URI'], PHP_URL_PATH));",
    `$uri = $_SERVER['DOCUMENT_URI'] ?? '';
if ($uri === '' || $uri[0] !== '/' || strpos($uri, chr(0)) !== false || strpos($uri, chr(92)) !== false || preg_match('#(?:^|/)\\.{1,2}(?:/|$)#', $uri)) {
    http_response_code(400);
    exit;
}`,
  ], [
    "$file = $docRoot . $uri;",
    `$file = $docRoot . $uri;
if (strpos($uri, '/wp-content/') === 0) {
    $backend = $_SERVER['KANDELO_WORDPRESS_BACKEND'] ?? '';
    if (!in_array($backend, array('sqlite', 'mariadb'), true)) {
        throw new RuntimeException('Unknown WordPress site backend.');
    }
    if ($uri === '/wp-content/db.php' || $uri === '/wp-content/database' || strpos($uri, '/wp-content/database/') === 0) {
        http_response_code(404);
        exit;
    }
    $file = '/var/lib/wordpress-sites/' . $backend . $uri;
    if ($uri === '/wp-content/uploads' || strpos($uri, '/wp-content/uploads/') === 0) {
        $uploads = '/var/lib/wordpress-sites/' . $backend . '/wp-content/uploads/';
        $resolved = realpath($file);
        if (!$resolved || strpos($resolved, $uploads) !== 0 || !is_file($resolved) || preg_match('/\\.(php[0-9]*|phtml|phar)(?:$|\\/)/i', $resolved)) {
            http_response_code(404);
            exit;
        }
        $types = array('png' => 'image/png', 'jpg' => 'image/jpeg', 'jpeg' => 'image/jpeg', 'gif' => 'image/gif', 'webp' => 'image/webp', 'avif' => 'image/avif', 'svg' => 'image/svg+xml', 'pdf' => 'application/pdf', 'zip' => 'application/zip', 'mp4' => 'video/mp4', 'mp3' => 'audio/mpeg', 'txt' => 'text/plain');
        header('Content-Type: ' . ($types[strtolower(pathinfo($resolved, PATHINFO_EXTENSION))] ?? 'application/octet-stream'));
        header('X-Content-Type-Options: nosniff');
        header('Content-Length: ' . filesize($resolved));
        readfile($resolved);
        exit;
    }
}`,
  ]]);
  copyProductEntries(fs, fs, "wordpress-family#router");
  fs.unlink("/srv/www/fpm-router.php");
  const baseNginx = new TextDecoder().decode(fs.readFile("/etc/nginx/nginx.conf"));
  const fpm = baseNginx.match(/location @fpm \{([\s\S]*?)\n        \}/);
  if (!fpm || !baseNginx.includes("location /wp-content/ {\n            try_files $uri @fpm;\n        }")) throw new Error("WordPress content routing template is missing");
  const encode = new TextEncoder();
  const nginxConfigs: Record<string, Uint8Array> = {};
  for (const backend of ["sqlite", "mariadb"]) {
    const config = baseNginx.replace("location /wp-content/ {\n            try_files $uri @fpm;\n        }", `location /wp-content/ {${fpm[1]}
        }`).replaceAll("/srv/www/fpm-router.php", "/srv/www/wordpress-family-router.php").replaceAll("fastcgi_param REQUEST_URI $request_uri;", `fastcgi_param REQUEST_URI $request_uri;\n            fastcgi_param KANDELO_WORDPRESS_BACKEND ${backend};`);
    nginxConfigs[backend] = encode.encode(config);
  }
  installProductManifest(fs, "wordpress-family#nginx", nginxConfigs);
  const blacklist = new TextDecoder().decode(fs.readFile("/etc/php-opcache-blacklist.txt"));
  writeVfsFile(fs, "/etc/php-opcache-blacklist.txt", `${blacklist}\n/srv/www/html/wp-config.php\n/srv/www/wordpress-family-router.php\n`);
  rewrite(fs, "/etc/dinit.d/php-fpm", [["depends-on = mariadb-ready\n", ""]]);
  const nginx = new TextDecoder().decode(fs.readFile("/etc/dinit.d/nginx"));
  const siteService = (backend: "sqlite" | "mariadb") =>
    encode.encode(nginx.replaceAll("/etc/nginx/nginx.conf", `/etc/nginx/wordpress-${backend}.conf`) +
      (backend === "mariadb" ? "depends-on = mariadb-ready\n" : ""));
  installProductManifest(fs, "wordpress-family#services", {
    sqlite: siteService("sqlite"), mariadb: siteService("mariadb"),
  });
  fs.unlink("/etc/dinit.d/nginx");
  fs.unlink("/usr/share/kandelo/sessions/lamp.json");
  installImageSessions(fs, "wordpress-family-vfs");
  installServiceActivities(fs, serviceDeclarations("wordpress-family-vfs"), new Uint8Array(readFileSync(resolveVfsArtifact("programs/service-activity-control.wasm", "service-activity-tools"))), 'backend=${target#wordpress-}; /usr/bin/kandelo-wordpress-select "$backend"', syslogdBytes());
  installProductManifest(fs, "wordpress-family#demo");
  await saveShellDerivedVfsImage(fs, output);
}

const invoked = process.argv[1] ? pathToFileURL(resolve(process.argv[1])).href : "";
if (import.meta.url === invoked) {
  const family = process.argv[2];
  const output = process.argv[3];
  if (!output || !["web-stack", "wordpress-family"].includes(family)) throw new Error("Usage: build-image-families.ts web-stack|wordpress-family output");
  await (family === "web-stack" ? buildWebStackImage(output) : buildWordPressFamilyImage(output));
}
