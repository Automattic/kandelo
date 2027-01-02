import { it, expect } from "vitest";
import { resolveBinary } from "../src/shared/binary-resolver";
import { runCentralizedProgram } from "./centralized-test-helper";
import { readFileSync } from "node:fs";

const products = new URL("../../images/vfs/manifests/products/", import.meta.url);
const phpBody = (path: string) => readFileSync(new URL(path, products), "utf8").replace(/^<\?php/, "");

/** `wp-config.php` with the database file that an image's product adds to it. */
function wordpressConfig(product: string): string {
  const database = phpBody(`${product}/files/etc/kandelo/wordpress-database.php`);
  const config = phpBody("wordpress-source/files/srv/www/html/wp-config.php");
  const combined = config.replace("require '/etc/kandelo/wordpress-database.php';", () => database);
  expect(combined).not.toBe(config);
  return combined;
}

it("takes the site address from the request: the server root for a direct client, the forwarded one in a preview", async () => {
  const config = wordpressConfig("wp");
  const body = config.replace("require_once ABSPATH . 'wp-settings.php';", "echo json_encode([WP_HOME, WP_SITEURL]);");
  expect(body).not.toBe(config);
  for (const [server, expected] of [
    [{ HTTP_HOST: "host:8080" }, "http://host:8080"],
    [{ HTTP_HOST: "host:8443", HTTPS: "on" }, "https://host:8443"],
    // Only a bridged request may say what its public scheme is.
    [{ HTTP_HOST: "host:8080", HTTP_X_FORWARDED_PROTO: "https" }, "http://host:8080"],
    [{ HTTP_HOST: "internal:8080", HTTP_X_FORWARDED_HOST: "example.test", HTTP_X_FORWARDED_PROTO: "https", HTTP_X_FORWARDED_PREFIX: "/computer/test/app" }, "https://example.test/computer/test/app"],
    [{ HTTP_HOST: "internal:8080", HTTP_X_FORWARDED_HOST: "localhost:5198", HTTP_X_FORWARDED_PROTO: "http", HTTP_X_FORWARDED_PREFIX: "/computer/test" }, "http://localhost:5198/computer/test"],
    [{ HTTP_HOST: "internal:8080", HTTP_X_FORWARDED_HOST: "example.test", HTTP_X_FORWARDED_PROTO: "https" }, "https://example.test"],
  ] as const) {
    const script = "define('AUTH_KEY', 'public-test-placeholder'); $_SERVER = json_decode(" + JSON.stringify(JSON.stringify(server)) + ", true); " + body;
    const result = await runCentralizedProgram({ programPath: resolveBinary("programs/php/php.wasm"), argv: ["php", "-n", "-r", script], timeout: 30_000 });
    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([expected, expected]);
  }
}, 120_000);

it("selects independent WordPress data directories through request context while sharing the core", async () => {
  const config = wordpressConfig("wordpress-family");
  const body = config.replace("require_once ABSPATH . 'wp-settings.php';", "echo json_encode([DB_HOST, defined('DB_DIR') ? DB_DIR : null, WP_CONTENT_DIR, WP_CONTENT_URL]);");
  expect(body).not.toBe(config);
  for (const backend of ["sqlite", "mariadb"]) {
    const server = { KANDELO_WORDPRESS_BACKEND: backend, HTTP_X_FORWARDED_HOST: "example.test", HTTP_X_FORWARDED_PROTO: "https", HTTP_X_FORWARDED_PREFIX: "/computer/site" };
    const script = "define('AUTH_KEY', 'public-test-placeholder'); $_SERVER = json_decode(" + JSON.stringify(JSON.stringify(server)) + ", true); " + body;
    const result = await runCentralizedProgram({ programPath: resolveBinary("programs/php/php.wasm"), argv: ["php", "-n", "-r", script], timeout: 30_000 });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([
      backend === "sqlite" ? "" : "localhost",
      backend === "sqlite" ? "/var/lib/wordpress-sites/sqlite/wp-content/database/" : null,
      `/var/lib/wordpress-sites/${backend}/wp-content`, "https://example.test/computer/site/wp-content",
    ]);
  }
}, 120_000);
