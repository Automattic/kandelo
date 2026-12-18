#!/usr/bin/env node --experimental-strip-types
/**
 * WordPress service demo — boots the WordPress VFS on the Node host.
 *
 * dinit starts wp-config-init, SMTP capture, PHP-FPM, and nginx from the
 * baked /etc/dinit.d service tree. This intentionally mirrors the browser
 * demo instead of using PHP's built-in development server.
 *
 * Usage:
 *   npx tsx packages/registry/wordpress/demo/serve.ts [port]
 */

import {
  bootDinitServiceVfs,
  configureWordPressRuntime,
  finishWhenDinitExits,
  installSignalHandlers,
  trackDinitExit,
  waitForHttp,
} from "../../service-vfs-demo";

async function main() {
  const port = parsePort(process.argv[2] ?? "3000");

  console.log("Booting WordPress VFS with dinit...");
  const { host, exitPromise } = await bootDinitServiceVfs({
    image: {
      relPath: "programs/wordpress.kandelo-disk",
      publicFile: "wordpress.kandelo-disk",
      buildHint: "./run.sh build wp-vfs",
    },
    target: "nginx",
    maxTotalProcessMemoryBytes: 3 * 1024 ** 3,
    maxPages: 4096,
    configure: (fs) => configureWordPressRuntime(fs, {
      port,
      freshSqliteDatabase: true,
      phpFpmWorkers: 6,
    }),
    env: [
      "HOME=/root",
      "TERM=xterm-256color",
      "PATH=/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin",
      "WP_APP_PATH=/",
      "WP_PROTO=http",
    ],
  });

  installSignalHandlers(host);
  const dinitExited = trackDinitExit(exitPromise);

  console.log(`Waiting for WordPress on http://localhost:${port}/...`);
  await waitForHttp(`http://localhost:${port}/`, 180_000, dinitExited);

  console.log("\nWordPress running behind nginx + php-fpm!");
  console.log(`  Homepage:  curl http://localhost:${port}/`);
  console.log(`  Admin:     http://localhost:${port}/wp-admin/`);
  console.log("\nPress Ctrl+C to stop.");

  await finishWhenDinitExits(host, exitPromise);
}

function parsePort(value: string): number {
  const port = Number(value);
  if (!Number.isInteger(port) || port <= 0 || port > 65535) {
    throw new Error(`Invalid port: ${value}`);
  }
  return port;
}

main().catch((err) => {
  console.error("Fatal error:", err);
  process.exit(1);
});
