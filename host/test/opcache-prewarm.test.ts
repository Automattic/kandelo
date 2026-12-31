import { describe, expect, it } from "vitest";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../src/owner/node/computer";
import {
  ensureDirRecursive,
  writeVfsFile,
} from "../../images/vfs/lib/image-helpers";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { prewarmOpcache } from "../../images/vfs/scripts/opcache-prewarm";
import { startOpcacheCompiler } from "../../images/vfs/scripts/opcache-fpm";

const phpPath = tryResolveBinary("programs/php/php.wasm");
const phpFpmPath = tryResolveBinary("programs/php/php-fpm.wasm");
const OPCACHE_AVAILABLE =
  !!phpPath && existsSync(phpPath);

const PHP_RUNTIME_INI_ARGS = [
  "-d", "extension_dir=/usr/lib/php/extensions",
  "-d", "opcache.enable=1",
  "-d", "opcache.enable_cli=1",
  "-d", "opcache.file_cache=/var/cache/opcache",
  "-d", "opcache.file_cache_only=1",
  "-d", "opcache.validate_timestamps=0",
];

describe.skipIf(!OPCACHE_AVAILABLE)("opcache prewarmer", () => {
  it("splits compile groups that contain duplicate declarations", async () => {
    const previousSkip = process.env.KANDELO_NO_OPCACHE_PREWARM;
    delete process.env.KANDELO_NO_OPCACHE_PREWARM;

    try {
      const fs = KandeloImageFs.create();
      for (const dir of [
        "/tmp",
        "/srv/www",
        "/var/cache",
        "/usr/lib/php/extensions",
      ]) {
        ensureDirRecursive(fs, dir);
      }
      writeVfsFile(
        fs,
        "/srv/www/a.php",
        "<?php function duplicate_for_prewarm_test() { return 1; }\n",
      );
      writeVfsFile(
        fs,
        "/srv/www/b.php",
        "<?php function duplicate_for_prewarm_test() { return 2; }\n",
      );

      const written = await prewarmOpcache(fs, {
        sourceRoots: ["/srv/www"],
        label: "duplicate-declarations-test",
      });
      expect(written).toBeGreaterThanOrEqual(2);
    } finally {
      if (previousSkip === undefined) {
        delete process.env.KANDELO_NO_OPCACHE_PREWARM;
      } else {
        process.env.KANDELO_NO_OPCACHE_PREWARM = previousSkip;
      }
    }
  }, 60_000);

  it("writes cache files that a later PHP process can consume", async () => {
    const previousSkip = process.env.KANDELO_NO_OPCACHE_PREWARM;
    delete process.env.KANDELO_NO_OPCACHE_PREWARM;

    try {
      const fs = createPrewarmFs();
      writeVfsFile(fs, "/srv/www/hit.php",
        '<?php function cached_value(string $name = "cached-ok"): string { return $name; }\n');

      const written = await prewarmOpcache(fs, {
        sourceRoots: ["/srv/www"],
        label: "cache-consumption-test",
      });
      expect(written).toBeGreaterThanOrEqual(1);

      writeVfsFile(fs, "/srv/www/hit.php", "<?php this is invalid php ;\n");

      const { exitCode, stdout, stderr } = await runPhpFromImage(
        await fs.saveImage(),
        "require '/srv/www/hit.php'; echo cached_value(), '/', (new ReflectionParameter('cached_value', 0))->getDefaultValue();",
      );
      expect(stderr).toBe("");
      expect(stdout).toBe("cached-ok/cached-ok");
      expect(exitCode).toBe(0);
    } finally {
      if (previousSkip === undefined) {
        delete process.env.KANDELO_NO_OPCACHE_PREWARM;
      } else {
        process.env.KANDELO_NO_OPCACHE_PREWARM = previousSkip;
      }
    }
  }, 60_000);

  it.skipIf(!phpFpmPath)("warms the cache consumed by the packaged PHP-FPM executable", async () => {
    const fs = createPrewarmFs();
    const owner = { uid: 65534, gid: 65534 };
    const php = new Uint8Array(readFileSync(phpPath!));
    const phpFpm = new Uint8Array(readFileSync(phpFpmPath!));
    const kernelPath = tryResolveBinary("kernel.wasm")!;
    const kernel = new Uint8Array(readFileSync(kernelPath));
    const filename = "/srv/www/hit.php";
    writeVfsFile(fs, filename, "<?php function fpm_cache_test() { return 1; }\n");
    expect(await prewarmOpcache(fs, {
      sourceRoots: ["/srv/www"], label: "fpm-sapi-cache-test", cacheOwner: owner,
      programs: { php, phpFpm, kernel },
    })).toBe(1);

    // Invalid source forces the second FPM instance to find the prewarmed
    // bytecode under its own SAPI identity.
    writeVfsFile(fs, filename, "<?php this is invalid php ;\n");
    const chunks: Buffer[] = [];
    const host = new NodeComputer({ maxWorkers: 8,
      onStdout: (_pid, bytes) => chunks.push(Buffer.from(bytes)),
    });
    try {
      await host.start({ from: await fs.saveImage(), kernel: kernel.buffer });
      const compile = await startOpcacheCompiler(host, phpFpm.buffer, PHP_RUNTIME_INI_ARGS, owner,
        async (_phase, args, stdin) => {
          expect(await (await host.spawn(php.buffer, ["php", ...args], { stdin, env: ["HOME=/tmp"] })).exit).toBe(0);
          return Buffer.concat(chunks);
        });
      expect(await compile("read prewarmed entry", [filename])).toBe(1);
    } finally {
      await host.destroy();
    }
  }, 120_000);

  // On 32-bit targets PHP 8.5.12 stores a process-local pointer to a
  // constant's attributes in the file cache (php/php-src#24745). A later
  // process then loses the attributes or traps.
  it("loads an attributed constant from the file cache", async () => {
    const previousSkip = process.env.KANDELO_NO_OPCACHE_PREWARM;
    delete process.env.KANDELO_NO_OPCACHE_PREWARM;

    try {
      const fs = createPrewarmFs();
      writeVfsFile(fs, "/srv/www/hit.php",
        "<?php #[Deprecated(message: 'cached-ok')] const ATTRIBUTED_FOR_PREWARM_TEST = 4;\n");

      const written = await prewarmOpcache(fs, {
        sourceRoots: ["/srv/www"],
        label: "attributed-constant-test",
      });
      expect(written).toBeGreaterThanOrEqual(1);

      writeVfsFile(fs, "/srv/www/hit.php", "<?php this is invalid php ;\n");

      const { exitCode, stdout, stderr } = await runPhpFromImage(
        await fs.saveImage(),
        "require '/srv/www/hit.php'; echo (new ReflectionConstant('ATTRIBUTED_FOR_PREWARM_TEST'))->getAttributes()[0]->getArguments()['message'];",
      );
      expect(stderr).toBe("");
      expect(stdout).toBe("cached-ok");
      expect(exitCode).toBe(0);
    } finally {
      if (previousSkip === undefined) {
        delete process.env.KANDELO_NO_OPCACHE_PREWARM;
      } else {
        process.env.KANDELO_NO_OPCACHE_PREWARM = previousSkip;
      }
    }
  }, 60_000);

  it("lets the unprivileged FPM owner read prewarmed entries and cache new scripts", async () => {
    const previousSkip = process.env.KANDELO_NO_OPCACHE_PREWARM;
    delete process.env.KANDELO_NO_OPCACHE_PREWARM;
    try {
      const fs = createPrewarmFs();
      writeVfsFile(fs, "/srv/www/hit.php", "<?php echo 'cached-ok:';\n");
      const written = await prewarmOpcache(fs, {
        sourceRoots: ["/srv/www"],
        label: "fpm-cache-owner-test",
        cacheOwner: { uid: 65534, gid: 65534 },
      });
      expect(written).toBeGreaterThanOrEqual(1);
      writeVfsFile(fs, "/srv/www/hit.php", "<?php this is invalid php ;\n");
      writeVfsFile(fs, "/srv/www/new.php", "<?php echo 'new';\n");
      const { exitCode, stdout, stderr } = await runPhpFromImage(
        await fs.saveImage(),
        `require '/srv/www/hit.php';
         if (!opcache_compile_file('/srv/www/new.php')) { exit(2); }
         $files = new RecursiveIteratorIterator(new RecursiveDirectoryIterator('/var/cache/opcache'));
         foreach ($files as $file) {
             if ($file->getFilename() === 'new.php.bin') {
                 echo 'new-cache-owner=', $file->getOwner();
                 exit(0);
             }
         }
         exit(3);`,
        ["-d", "opcache.file_update_protection=0"],
        { uid: 65534, gid: 65534 },
      );
      expect(stderr).toBe("");
      expect(stdout).toBe("cached-ok:new-cache-owner=65534");
      expect(exitCode).toBe(0);
    } finally {
      if (previousSkip === undefined) {
        delete process.env.KANDELO_NO_OPCACHE_PREWARM;
      } else {
        process.env.KANDELO_NO_OPCACHE_PREWARM = previousSkip;
      }
    }
  }, 60_000);

  // The nginx-php image keeps opcache.validate_timestamps=1, so its runtime
  // discards (and unlinks) any entry whose recorded source mtime differs
  // from the shipped file's. The shipped mtime is SOURCE_DATE_EPOCH — set
  // here to the Nix dev shell's value, which differs from the reference
  // instant the live tree carries — so the prewarm must compile against the
  // timestamps the image is exported with.
  it("writes entries a timestamp-validating runtime accepts", async () => {
    const previousSkip = process.env.KANDELO_NO_OPCACHE_PREWARM;
    const previousEpoch = process.env.SOURCE_DATE_EPOCH;
    delete process.env.KANDELO_NO_OPCACHE_PREWARM;
    process.env.SOURCE_DATE_EPOCH = "315532800";

    try {
      const fs = createPrewarmFs();
      writeVfsFile(fs, "/srv/www/hit.php", "<?php echo 'cached-ok';\n");

      const written = await prewarmOpcache(fs, {
        sourceRoots: ["/srv/www"],
        label: "validated-timestamps-test",
      });
      expect(written).toBeGreaterThanOrEqual(1);

      // Replace the source. A runtime that accepts the prewarmed entry still
      // prints the cached output; one that rejects it recompiles and fails.
      // The export below stamps the same instant the shipped image carries.
      writeVfsFile(fs, "/srv/www/hit.php", "<?php this is invalid php ;\n");

      const { exitCode, stdout, stderr } = await runPhpFromImage(
        await fs.saveImage({ normalizeTimestampsMs: 315532800 * 1000 }),
        "require '/srv/www/hit.php';",
        ["-d", "opcache.validate_timestamps=1", "-d", "opcache.revalidate_freq=0"],
      );
      expect(stderr).toBe("");
      expect(stdout).toBe("cached-ok");
      expect(exitCode).toBe(0);
    } finally {
      if (previousSkip === undefined) {
        delete process.env.KANDELO_NO_OPCACHE_PREWARM;
      } else {
        process.env.KANDELO_NO_OPCACHE_PREWARM = previousSkip;
      }
      if (previousEpoch === undefined) {
        delete process.env.SOURCE_DATE_EPOCH;
      } else {
        process.env.SOURCE_DATE_EPOCH = previousEpoch;
      }
    }
  }, 60_000);

  // Image packages ship the prewarmed cache, so the prewarm must be a pure
  // function of its inputs: two runs over the same tree, seconds apart, must
  // write byte-identical .bin files. Timestamp validation stays at PHP's
  // default (on), as in the nginx-php image, because that is the mode in
  // which opcache records per-compile wall-clock state
  // (`dynamic_members.revalidate`); packages/registry/php/build-php.sh keeps
  // it out of the file cache.
  it("writes byte-identical cache files when run again later", async () => {
    const previousSkip = process.env.KANDELO_NO_OPCACHE_PREWARM;
    delete process.env.KANDELO_NO_OPCACHE_PREWARM;

    try {
      const runOnce = async (): Promise<Map<string, string>> => {
        const fs = createPrewarmFs();
        writeVfsFile(
          fs,
          "/srv/www/index.php",
          '<?php function greet(string $n = "x"): string { return "hi $n"; }\n'
            + 'function sum(int ...$values): int { return array_sum($values); }\n'
            + 'echo greet(), sum(1, 2);\n',
        );
        const written = await prewarmOpcache(fs, {
          sourceRoots: ["/srv/www"],
          label: "reproducibility-test",
        });
        expect(written).toBeGreaterThanOrEqual(1);
        return cacheFileDigests(fs);
      };

      const first = await runOnce();
      // PHP's request time has one-second resolution; make sure the second
      // run cannot share the first run's second.
      await new Promise((resolve) => setTimeout(resolve, 1_100));
      const second = await runOnce();

      expect(first.size).toBeGreaterThanOrEqual(1);
      expect([...second.entries()]).toEqual([...first.entries()]);
    } finally {
      if (previousSkip === undefined) {
        delete process.env.KANDELO_NO_OPCACHE_PREWARM;
      } else {
        process.env.KANDELO_NO_OPCACHE_PREWARM = previousSkip;
      }
    }
  }, 120_000);
});

/** `path -> sha256` for every file the prewarm wrote under /var/cache/opcache. */
function cacheFileDigests(fs: KandeloImageFs): Map<string, string> {
  const digests = new Map<string, string>();
  const walk = (dir: string): void => {
    for (const name of fs.readDirNames(dir).sort()) {
      if (name === "." || name === "..") continue;
      const path = `${dir}/${name}`;
      if ((fs.lstat(path).mode & 0o170000) === 0o040000) {
        walk(path);
      } else {
        digests.set(
          path,
          createHash("sha256").update(fs.readFile(path)).digest("hex"),
        );
      }
    }
  };
  walk("/var/cache/opcache");
  return digests;
}

function createPrewarmFs(): KandeloImageFs {
  const fs = KandeloImageFs.create();
  for (const dir of [
    "/tmp",
    "/srv/www",
    "/var/cache",
    "/usr/lib/php/extensions",
  ]) {
    ensureDirRecursive(fs, dir);
  }
  return fs;
}

async function runPhpFromImage(
  imageBytes: Uint8Array,
  script: string,
  extraIniArgs: string[] = [],
  identity: { uid?: number; gid?: number } = {},
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const phpBytes = readFileSync(phpPath!);
  const programBytes = phpBytes.buffer.slice(
    phpBytes.byteOffset,
    phpBytes.byteOffset + phpBytes.byteLength,
  ) as ArrayBuffer;

  const stdoutChunks: Uint8Array[] = [];
  const stderrChunks: Uint8Array[] = [];
  const host = new NodeComputer({
    onStdout: (_pid, data) => stdoutChunks.push(new Uint8Array(data)),
    onStderr: (_pid, data) => stderrChunks.push(new Uint8Array(data)),
  });

  await host.start({ from: imageBytes });
  try {
    const exitCode = await (await host.spawn(
      programBytes,
      ["php", ...PHP_RUNTIME_INI_ARGS, ...extraIniArgs, "-r", script],
      { env: ["HOME=/tmp", "TMPDIR=/tmp"], ...identity },
    )).exit;
    return {
      exitCode,
      stdout: Buffer.concat(stdoutChunks).toString(),
      stderr: Buffer.concat(stderrChunks).toString(),
    };
  } finally {
    await host.destroy().catch(() => {});
  }
}
