/** Render the generated configurations consumed by the image family manifests. */
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { KandeloImageFs } from "../lib/kandelo-image-fs";
import { loadBuildGuestImage } from "./build-guest-image";
import { renderService, SYSLOG_DINIT_SERVICE } from "./dinit-image-helpers";
import { renderServiceActivityFiles, withSyslogWait } from "./service-activities";
import { parseComputerServices } from "../../../web-libs/kandelo-session/src/computer-services";
import { renderWordPressConfig, wordpressConfigTemplate } from "../../../apps/browser-demos/lib/init/wordpress-runtime-config";

const decoder = new TextDecoder("utf-8", { fatal: true });

function residentText(fs: KandeloImageFs, path: string): string {
  return decoder.decode(fs.readFile(path));
}

function substitute(path: string, text: string, replacements: readonly (readonly [string, string])[]): string {
  for (const [before, after] of replacements) {
    if (!text.includes(before)) throw new Error(`${path} is missing expected composition input ${before}`);
    text = text.replaceAll(before, after);
  }
  return text;
}

function rewrite(fs: KandeloImageFs, path: string, replacements: readonly (readonly [string, string])[]): string {
  return substitute(path, residentText(fs, path), replacements);
}

function renderWebStack([phpPath, staticPath, pythonPath, redisPath]: string[]): Record<string, string> {
  const php = loadBuildGuestImage(phpPath);
  const staticApp = loadBuildGuestImage(staticPath);
  const python = loadBuildGuestImage(pythonPath);
  const redis = loadBuildGuestImage(redisPath);
  const nginxService = "/etc/dinit.d/nginx";
  const staticConfig = rewrite(staticApp, "/etc/nginx/nginx.conf", [["/srv/www/html", "/srv/www/static"]]);
  return {
    "web-php": withSyslogWait(rewrite(php, nginxService, [["/etc/nginx/nginx.conf", "/etc/nginx/php.conf"]])),
    "static-config": staticConfig,
    "web-static": withSyslogWait(readFileSync(
      "images/vfs/manifests/products/web-stack/files/etc/dinit.d/web-static", "utf8",
    )),
    "web-python": withSyslogWait(rewrite(python, nginxService, [["/etc/nginx/nginx.conf", "/etc/nginx/python.conf"]])),
    "web-ruby": withSyslogWait(readFileSync(
      "images/vfs/manifests/products/web-stack/files/etc/dinit.d/web-ruby", "utf8",
    )),
    "redis-service": rewrite(redis, "/etc/dinit.d/redis", [['--save "" --appendonly no', '--save "" --appendonly yes']]),
    "web-redis": withSyslogWait(residentText(redis, "/etc/dinit.d/redis-board")),
  };
}

function renderWordPressFamily([lampPath, sqlitePath]: string[]): Record<string, string> {
  const lamp = loadBuildGuestImage(lampPath);
  const wordpress = loadBuildGuestImage(sqlitePath);
  const router = rewrite(lamp, "/srv/www/fpm-router.php", [[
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
  const staticRoute = "location /wp-content/ {\n            try_files $uri @fpm;\n        }";
  const baseNginx = residentText(lamp, "/etc/nginx/nginx.conf");
  const fpm = baseNginx.match(/location @fpm \{([\s\S]*?)\n        \}/);
  if (!fpm || !baseNginx.includes(staticRoute)) throw new Error("WordPress content routing template is missing");
  const nginx = residentText(lamp, "/etc/dinit.d/nginx");
  const configs: Record<string, string> = {};
  for (const backend of ["sqlite", "mariadb"]) {
    configs[`${backend}-config`] = baseNginx
      .replace(staticRoute, `location /wp-content/ {${fpm[1]}\n        }`)
      .replaceAll("/srv/www/fpm-router.php", "/srv/www/wordpress-family-router.php")
      .replaceAll("fastcgi_param REQUEST_URI $request_uri;",
        `fastcgi_param REQUEST_URI $request_uri;\n            fastcgi_param KANDELO_WORDPRESS_BACKEND ${backend};`);
    const service = nginx.replaceAll("/etc/nginx/nginx.conf", `/etc/nginx/wordpress-${backend}.conf`);
    configs[`wordpress-${backend}`] = withSyslogWait(
      service + (backend === "mariadb" ? "depends-on = mariadb-ready\n" : ""),
    );
  }
  const blacklist = residentText(lamp, "/etc/php-opcache-blacklist.txt");
  return {
    ...configs,
    "sqlite-db": rewrite(wordpress, "/srv/www/html/wp-content/db.php", [
      ["{SQLITE_IMPLEMENTATION_FOLDER_PATH}", "/srv/www/html/wp-content/plugins/sqlite-database-integration"],
    ]),
    "wp-template": wordpressConfigTemplate("selectable"),
    "wp-config": renderWordPressConfig("selectable", "/app", "http"),
    router,
    blacklist: `${blacklist}\n/srv/www/html/wp-config.php\n/srv/www/wordpress-family-router.php\n`,
    "php-fpm-service": rewrite(lamp, "/etc/dinit.d/php-fpm", [["depends-on = mariadb-ready\n", ""]]),
  };
}

const [family, output, ...inputs] = process.argv.slice(2);
const isWebStack = family === "web-stack" && inputs.length === 4;
const isWordPressFamily = family === "wordpress-family" && inputs.length === 2;
if (!output || (!isWebStack && !isWordPressFamily)) {
  throw new Error("Usage: stage-image-family.ts FAMILY DESTINATION COMPONENT_IMAGE...");
}
const files = isWebStack ? renderWebStack(inputs) : renderWordPressFamily(inputs);
const activities = parseComputerServices(readFileSync(`packages/registry/${family}-vfs/services.json`, "utf8"))
  .map(service => ({ ...service, target: service.id }));
for (const activity of activities) {
  if (!Object.hasOwn(files, activity.target)) throw new Error(`Missing service configuration for ${activity.target}`);
}
const preflight = isWordPressFamily
  ? 'backend=${target#wordpress-}; /usr/bin/kandelo-wordpress-select "$backend"'
  : "";
const artifacts = {
  ...files,
  ...renderServiceActivityFiles(activities, preflight, true),
  "syslog-service": renderService(SYSLOG_DINIT_SERVICE),
};
for (const [name, content] of Object.entries(artifacts)) writeFileSync(join(output, name), content);
