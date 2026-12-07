import { installProductManifest } from "./product-manifest";
import { installImageSessions } from "./image-session-files";
/**
 * Build a fully-bootable VFS image for the Redis demo. dinit, the first user process,
 * brings up redis-server on port 6379 and a PHP voting board on port 8080.
 *
 * Produces: apps/browser-demos/public/redis-vfs.kandelo-disk, or the path given as
 * the first argument (a resolver build passes one under its work root).
 *
 * Usage: npx tsx images/vfs/scripts/build-redis-vfs-image.ts [output]
 */
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { KandeloImageFs } from "../lib/kandelo-image-fs";
import { resolveBinary, findRepoRoot } from "../../../host/src/binary-resolver";
import {
  exactVfsImageMetadata,
  saveImage,
  type ExactVfsImageAbi,
} from "./vfs-image-helpers";
import {
  addDinitManifest,
  type DinitBinaryInputs,
} from "./dinit-image-helpers";

export interface RedisVfsImageBuildInputs {
  redis: Uint8Array;
  redisCli?: Uint8Array;
  php: Uint8Array;
  phar: Uint8Array;
  phpCacheAdminSource: string;
  dinit?: DinitBinaryInputs;
  services?: Uint8Array;
  outputPath: string;
  targetAbi?: ExactVfsImageAbi;
}

export async function buildRedisVfsImage(
  inputs: RedisVfsImageBuildInputs,
): Promise<void> {
  const fs = KandeloImageFs.create();
  // The declared capacity the product's publication gate checks the artifact
  // against. It was the SharedArrayBuffer's `maxByteLength`; the buffer itself
  // was never anything but the old constructor's first argument.
  fs.setImageCapacity(128 * 1024 * 1024);

  installProductManifest(fs, "redis#base", {
    "redis-server": inputs.redis,
    php: inputs.php,
    phar: inputs.phar,
    "admin-source": { root: inputs.phpCacheAdminSource, sort: true },
  });

  if (inputs.redisCli) {
    installProductManifest(fs, "redis#terminal", { "redis-cli": inputs.redisCli });
    installProductManifest(fs, "redis#demo");
    installImageSessions(fs, "redis-vfs");
  }

  // dinit + service tree.
  // Persistence disabled (--save "" --appendonly no) since the in-kernel
  // VFS doesn't survive page reload anyway. --io-threads 1 keeps the
  // process count manageable for the browser's worker budget.
  addDinitManifest(fs, "redis#services", { binaries: inputs.dinit, services: inputs.services });

  await saveImage(fs, inputs.outputPath, inputs.targetAbi === undefined
    ? {}
    : {
        kernelAbi: inputs.targetAbi.version,
        metadata: exactVfsImageMetadata(
          inputs.targetAbi,
          "images/vfs/scripts/build-redis-vfs-image.ts",
        ),
      });
}

async function main(): Promise<void> {
  const repositoryRoot = findRepoRoot();
  const redisRoot = process.env.WASM_POSIX_DEP_REDIS_DIR;
  const dinitRoot = process.env.WASM_POSIX_DEP_DINIT_DIR;
  const phpRoot = process.env.WASM_POSIX_DEP_PHP_DIR;
  await buildRedisVfsImage({
    redis: new Uint8Array(
      readFileSync(redisRoot ? join(redisRoot, "redis-server.wasm") : resolveBinary("programs/redis/redis-server.wasm")),
    ),
    redisCli: new Uint8Array(readFileSync(redisRoot ? join(redisRoot, "redis-cli.wasm") : resolveBinary("programs/redis/redis-cli.wasm"))),
    php: new Uint8Array(readFileSync(phpRoot ? join(phpRoot, "php.wasm") : resolveBinary("programs/php/php.wasm"))),
    phar: new Uint8Array(readFileSync(phpRoot ? join(phpRoot, "phar.so") : resolveBinary("programs/php/phar.so"))),
    phpCacheAdminSource: process.env.REDIS_PHP_CACHE_ADMIN_SOURCE_DIR
      ?? (() => { throw new Error("Run build-redis-vfs-image.sh to resolve phpCacheAdmin source"); })(),
    // Resolver builds use their immutable dependency roots, even while an
    // older browser projection is still selected in the checkout.
    dinit: dinitRoot === undefined ? undefined : {
      dinit: new Uint8Array(readFileSync(join(dinitRoot, "dinit.wasm"))),
      dinitctl: new Uint8Array(readFileSync(join(dinitRoot, "dinitctl.wasm"))),
    },
    services: new Uint8Array(readFileSync(join(repositoryRoot, "images/rootfs/etc/services"))),
    outputPath: process.argv[2]
      ? resolve(process.argv[2])
      : join(
        repositoryRoot,
        "apps",
        "browser-demos",
        "public",
        "redis-vfs.kandelo-disk",
      ),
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
