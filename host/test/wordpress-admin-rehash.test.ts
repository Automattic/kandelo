/**
 * The WordPress image re-salts the published demo admin password's hash on
 * each computer (`wordpressAdminRehashMuPlugin` in
 * `images/vfs/scripts/wordpress-first-boot.ts`).
 *
 * The image is byte-reproducible, so it carries one admin hash for every
 * computer. The contract:
 *
 * - two computers booted from the same image end up with different hashes
 *   after their first request, and the published password logs in to both;
 * - a later boot of the same computer (its filesystem kept) keeps its hash.
 *
 * Runs the real `wordpress` image on the Node host through its dinit service
 * tree, the path `packages/registry/wordpress/demo/serve.ts` uses.
 */
import { describe, expect, it } from "vitest";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { NodeComputer } from "../src/owner/node/computer";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { createShellDerivedImageFilesystem } from "../../images/vfs/scripts/package-shell-vfs-build";
import { writeVfsBinary } from "../../images/vfs/lib/image-helpers";
import { configureWordPressRuntime } from "../../packages/registry/service-vfs-demo";
import {
  WORDPRESS_SECRETS_PATH,
} from "../../apps/browser-demos/lib/init/wordpress-runtime-config";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const imagePath = join(
  repoRoot,
  "local-binaries/source-only-v1/programs/wasm32/wordpress.kandelo-disk",
);
const DATABASE = "/var/lib/wordpress/sqlite/wordpress.db";
// WordPress hashes with PHP's default bcrypt cost: 10 before PHP 8.4, 12
// since. The contract here is a per-computer salt, not the work factor.
const ADMIN_HASH = /\$wp\$2y\$\d{2}\$[./A-Za-z0-9]{53}/;

interface ComputerState {
  database: Uint8Array;
  secrets: Uint8Array;
}

/**
 * Boot one computer from the image (plus `persisted`, the files a kept
 * filesystem would carry), serve one request, log in, and return the admin
 * hash and the state a later boot of this computer would start from.
 */
async function bootComputer(
  port: number,
  persisted?: ComputerState,
): Promise<{ hash: string; loggedIn: boolean; state: ComputerState }> {
  const fs = createShellDerivedImageFilesystem();
  fs.loadImage(readFileSync(imagePath), { maxDecompressedBytes: 1024 ** 3 });
  configureWordPressRuntime(fs, { port, freshSqliteDatabase: false });
  if (persisted) {
    writeVfsBinary(fs, DATABASE, persisted.database, 0o644);
    fs.chown(DATABASE, 65534, 65534);
    writeVfsBinary(fs, WORDPRESS_SECRETS_PATH, persisted.secrets, 0o640);
    fs.chown(WORDPRESS_SECRETS_PATH, 0, 65534);
  }
  const host = new NodeComputer({ maxWorkers: 12, maxProgramMemoryBytes: 256 * 1024 * 1024,
    publishTcpListeners: true });
  try {
    await host.start({ from: await fs.saveImage() });
    await host.spawn(
      "/sbin/dinit",
      ["/sbin/dinit", "--container", "-p", "/run/kandelo-services/dinitctl", "nginx"],
      {
        env: ["HOME=/root", "PATH=/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin", "KANDELO_PREFORK_WORKERS=1"],
        cwd: "/",
      },
    );
    const base = `http://127.0.0.1:${port}`;
    const deadline = Date.now() + 240_000;
    for (;;) {
      const status = await fetch(`${base}/`, { signal: AbortSignal.timeout(60_000) })
        .then(async (r) => { await r.body?.cancel(); return r.status; })
        .catch(() => 0);
      if (status > 0 && status < 500) break;
      if (Date.now() > deadline) throw new Error("WordPress did not start");
      await new Promise((r) => setTimeout(r, 250));
    }
    const login = await fetch(`${base}/wp-login.php`, {
      method: "POST",
      redirect: "manual",
      headers: {
        "content-type": "application/x-www-form-urlencoded",
        cookie: "wordpress_test_cookie=WP%20Cookie%20check",
      },
      body: new URLSearchParams({ log: "admin", pwd: "password", testcookie: "1" }),
    });
    await login.body?.cancel();
    const loggedIn = (login.headers.getSetCookie?.() ?? [])
      .some((cookie) => cookie.startsWith("wordpress_logged_in_"));
    const database = await host.readFileFromVfs(DATABASE);
    const secrets = await host.readFileFromVfs(WORDPRESS_SECRETS_PATH);
    expect(database).not.toBeNull();
    expect(secrets).not.toBeNull();
    const hash = ADMIN_HASH.exec(new TextDecoder("latin1").decode(database!))?.[0];
    expect(hash).toBeDefined();
    return { hash: hash!, loggedIn, state: { database: database!, secrets: secrets! } };
  } finally {
    await host.destroy();
  }
}

function imageHash(): string {
  const fs = KandeloImageFs.create();
  fs.loadImage(new Uint8Array(readFileSync(imagePath)), {
    maxDecompressedBytes: 1024 * 1024 * 1024,
  });
  const hash = ADMIN_HASH.exec(new TextDecoder("latin1").decode(fs.readFile(DATABASE)))?.[0];
  expect(hash, "shipped database contains the demo admin's password hash").toBeDefined();
  return hash!;
}

describe.skipIf(!existsSync(imagePath))("WordPress admin hash re-salting", () => {
  it.each(["wordpress", "lamp"])("%s ships a PHP-FPM-writable uploads directory", (image) => {
    const filesystem = KandeloImageFs.create();
    filesystem.loadImage(new Uint8Array(readFileSync(join(
      repoRoot, `local-binaries/source-only-v1/programs/wasm32/${image}.kandelo-disk`,
    ))), {
      maxDecompressedBytes: 1024 * 1024 * 1024,
    });
    const uploads = filesystem.stat("/srv/www/html/wp-content/uploads");
    expect({ uid: uploads.uid, gid: uploads.gid, mode: uploads.mode & 0o777 })
      .toEqual({ uid: 65534, gid: 65534, mode: 0o775 });
  });

  it("gives each computer its own hash of the demo password and keeps it on a later boot", async () => {
    const shipped = imageHash();
    const port = 39100 + (process.pid % 400);
    const first = await bootComputer(port);
    const second = await bootComputer(port + 1);

    expect(first.hash).not.toBe(shipped);
    expect(second.hash).not.toBe(shipped);
    expect(first.hash).not.toBe(second.hash);
    // The published password still logs in (WordPress verified it).
    expect(first.loggedIn).toBe(true);
    expect(second.loggedIn).toBe(true);

    const later = await bootComputer(port + 2, first.state);
    expect(later.hash).toBe(first.hash);
    expect(later.loggedIn).toBe(true);
  }, 600_000);
});
