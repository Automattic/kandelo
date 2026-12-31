import type { VfsImageFilesystem } from "../lib/vfs-image-filesystem";
/**
 * Build-time opcache prewarmer for PHP VFS images.
 *
 * Boots a `NodeComputer` against the half-built VFS image and compiles
 * `.php` files under the configured source roots. Images use the same
 * PHP-FPM executable that serves them, because Zend's file-cache identity
 * includes SAPI-specific functions. CLI consumers can use CLI compilation.
 *
 * A too-large compile group can contain duplicate declarations. Split it
 * into independent requests so each file can still populate the cache.
 * A final CLI request dumps the cache files for image assembly.
 *
 * Why the stdout round-trip:
 *   The kernel boots from a *snapshot* of the build's memfs — anything
 *   PHP writes lands in the kernel's private copy, not the build's. We
 *   either snapshot the kernel's memfs back out (no API for that today)
 *   or stream the new files over a channel we already have. stdout is
 *   that channel. The protocol is base64-line-framed so the host can
 *   parse the stream as simple newline-delimited text:
 *     ===OCDUMP_BEGIN===\n
 *     <count>\n
 *     <base64(path)>\n
 *     <base64(content)>\n  ×count
 *     ===OCDUMP_END===\n
 *   ~33% overhead, irrelevant at build time, and fully binary-safe.
 *
 * Set `KANDELO_NO_OPCACHE_PREWARM=1` to skip. By default, failures are
 * reported but do not fail the image build; set
 * `KANDELO_OPCACHE_PREWARM_STRICT=1` to make them fatal.
 */
import { readFileSync } from "node:fs";
import { dirname } from "node:path";
import { NodeComputer } from "../../../host/src/owner/node/computer";
import { encodeOpcachePaths, opcacheCompileScript, startOpcacheCompiler } from "./opcache-fpm";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { writeVfsBinary, ensureDirRecursive } from "../lib/image-helpers";
import { sourceDateEpochMilliseconds } from "./vfs-image-helpers";

export interface OpcachePrewarmOptions {
  /** Absolute VFS paths to walk for `.php` files. */
  sourceRoots: string[];
  /** Label used in log lines. */
  label: string;
  /** Runtime cache writer, including ownership of prewarmed subdirectories. */
  cacheOwner?: { uid: number; gid: number };
  /** Absolute VFS paths that must not be compiled into the file cache. */
  excludePaths?: string[];
  /** Seed for a deterministic build guest when the cache records guest entropy. */
  determinismSeed?: number;
  /** Exact staged build inputs. Omit only for the legacy interactive path. */
  programs?: {
    php: Uint8Array;
    phpFpm?: Uint8Array;
    kernel: Uint8Array;
  };
}

// Must match the `opcache.file_cache=` setting in each demo's runtime
// php.ini — runtime FPM reads cache files from the same VFS path the
// prewarm dump wrote them to.
export const CACHE_DIR = "/var/cache/opcache";

const DUMP_BEGIN = "===OCDUMP_BEGIN===\n";
const LIST_BEGIN = "===PHPLIST_BEGIN===\n";
const LIST_END = "===PHPLIST_END===\n";

const PHP_INI_ARGS = [
  "-d", "extension_dir=/usr/lib/php/extensions",
  "-d", "opcache.enable=1",
  "-d", "opcache.enable_cli=1",
  "-d", "opcache.file_cache_only=1",
  "-d", `opcache.file_cache=${CACHE_DIR}`,
  // file_update_protection defaults to 2s; opcache refuses to cache
  // any file whose mtime is within that window of the request time.
  // The booted tree carries the build's SOURCE_DATE_EPOCH, which a
  // caller may set to "now"; disable the window so the prewarm never
  // depends on how recent that instant is.
  "-d", "opcache.file_update_protection=0",
  "-d", "memory_limit=512M",
];

const PHP_ENV = ["HOME=/tmp", "TMPDIR=/tmp"];

/**
 * Pre-populate the opcache file cache inside `fs` by compiling every
 * `.php` under `options.sourceRoots`. Mutates `fs` in place. Returns the
 * number of cache files written. A return of `0` is a soft failure —
 * the build still works, opcache just runs cold on first request.
 */
export async function prewarmOpcache(
  fs: VfsImageFilesystem,
  options: OpcachePrewarmOptions,
): Promise<number> {
  ensureDirRecursive(fs, CACHE_DIR);
  const fpm = options.programs?.phpFpm;
  const fpmOwner = options.cacheOwner ?? { uid: 65534, gid: 65534 };
  const cacheOwner = fpm === undefined ? options.cacheOwner : fpmOwner;
  if (cacheOwner) fs.chown(CACHE_DIR, cacheOwner.uid, cacheOwner.gid);

  if (process.env.KANDELO_NO_OPCACHE_PREWARM === "1") {
    console.log("[opcache-prewarm] skipped (KANDELO_NO_OPCACHE_PREWARM=1)");
    return 0;
  }

  const { label } = options;

  try {
    console.log(`[opcache-prewarm:${label}] booting kernel against in-memory VFS...`);
    // Boot the tree with the timestamps it will SHIP with. Opcache records
    // each source file's mtime in its cache entry, and a runtime that keeps
    // opcache.validate_timestamps=1 (nginx-php) discards and unlinks every
    // entry whose recorded mtime differs from the file's. The final image
    // save stamps every inode with SOURCE_DATE_EPOCH (the Nix dev shell sets
    // it to 1980-01-01) while the live tree carries the reference instant,
    // so booting the live tree prewarmed entries no runtime could use.
    const timestampMs = sourceDateEpochMilliseconds(process.env.SOURCE_DATE_EPOCH);
    const imageBytes = await fs.saveImage({ normalizeTimestampsMs: timestampMs });

    // SpawnOptions has no per-call onStdout, so a single host-level
    // callback delegates to whichever phase is currently running.
    let activeStdoutSink: ((data: Uint8Array) => void) | null = null;
    const host = new NodeComputer({
      onStdout: (_pid, data) => {
        activeStdoutSink?.(new Uint8Array(data));
      },
      onStderr: (_pid, data) => {
        process.stderr.write(data);
      },
    }, {
      imageBuildDeterminism: options.determinismSeed === undefined ? undefined : {
        seed: options.determinismSeed,
        epochSeconds: timestampMs / 1000,
      },
    });

    let dumpBytes: Uint8Array;
    try {
      await host.start({
        from: imageBytes,
        kernel: options.programs === undefined
        ? undefined
        : exactProgramBuffer(options.programs.kernel, "opcache kernel"),
      });
      const programBytes = options.programs === undefined
        ? exactProgramBuffer(
          new Uint8Array(readFileSync(resolveBinary("programs/php/php.wasm"))),
          "legacy opcache PHP",
        )
        : exactProgramBuffer(options.programs.php, "opcache PHP");

      const runCli = async (phase: string, args: string[], stdin?: Uint8Array): Promise<Uint8Array> => {
        const chunks: Uint8Array[] = [];
        activeStdoutSink = (data) => chunks.push(data);
        try {
          const exitCode = await (await host.spawn(
            programBytes,
            ["php", ...args],
            { env: PHP_ENV, stdin },
          )).exit;
          if (exitCode !== 0) {
            const stdoutText = new TextDecoder("utf-8", { fatal: false }).decode(
              concatChunks(chunks),
            );
            const stdoutTail = stdoutText.slice(-4096);
            throw new Error(
              `[opcache-prewarm:${label}] ${phase} php exited with code ${exitCode}` +
              (stdoutTail ? `\n--- php stdout tail ---\n${stdoutTail}` : ""),
            );
          }
        } finally {
          activeStdoutSink = null;
        }
        return concatChunks(chunks);
      };

      // Phase 1: list every .php under the roots so the host can batch.
      const runPhase = (phase: string, job: PhpJob) =>
        runCli(phase, [...PHP_INI_ARGS, "-r", buildJobScript(job)]);
      console.log(`[opcache-prewarm:${label}] listing .php files...`);
      const listBytes = await runPhase("list", { kind: "list", roots: options.sourceRoots });
      const excluded = new Set(options.excludePaths ?? []);
      const listedPhpPaths = parseList(listBytes);
      const phpPaths = listedPhpPaths.filter((path) => !excluded.has(path));
      if (excluded.size > 0) {
        console.log(
          `[opcache-prewarm:${label}] excluded ${listedPhpPaths.length - phpPaths.length} php files from compile`,
        );
      }
      console.log(`[opcache-prewarm:${label}] ${phpPaths.length} php files to compile`);

      // Phase 2: compile every listed PHP file into the shared kernel memfs
      // cache dir. Some applications contain mutually exclusive fallback
      // files that redeclare the same functions/classes; if a batch trips
      // over one of those pairs, split it and start independent requests.
      console.log(`[opcache-prewarm:${label}] compiling ${phpPaths.length} files...`);
      let compile: CompilePhpFiles;
      if (fpm) {
        compile = await startOpcacheCompiler(host, exactProgramBuffer(fpm, "opcache PHP-FPM"), PHP_INI_ARGS, fpmOwner, runCli);
      } else {
        compile = (phase, files) => runCli(phase, [...PHP_INI_ARGS, "-r", opcacheCompileScript], encodeOpcachePaths(files));
      }
      await compileFiles(label, phpPaths, compile);

      // Phase 3: dump the populated /var/cache/opcache back over stdout.
      console.log(`[opcache-prewarm:${label}] dumping cache files...`);
      dumpBytes = await runPhase("dump", { kind: "dump" });
    } finally {
      await host.destroy().catch(() => {});
    }

    const written = ingestDump(dumpBytes, fs);
    console.log(`[opcache-prewarm:${label}] wrote ${written} cache files into ${CACHE_DIR}`);
    return written;
  } catch (err) {
    if (process.env.KANDELO_OPCACHE_PREWARM_STRICT === "1") {
      throw err;
    }
    console.warn(
      `[opcache-prewarm:${label}] skipped after failure: ${summarizeError(err)}`,
    );
    return 0;
  } finally {
    if (cacheOwner) {
      // Preserve the runtime cache writer on entries copied into the image.
      const ownCacheTree = (path: string): void => {
        fs.chown(path, cacheOwner.uid, cacheOwner.gid);
        if ((fs.lstat(path).mode & 0o170000) === 0o040000) {
          const handle = fs.opendir(path);
          try {
            for (let entry; (entry = fs.readdir(handle)) !== null;) {
              if (entry.name !== "." && entry.name !== "..") {
                ownCacheTree(`${path}/${entry.name}`);
              }
            }
          } finally {
            fs.closedir(handle);
          }
        }
      };
      ownCacheTree(CACHE_DIR);
    }
  }
}

function exactProgramBuffer(bytes: Uint8Array, label: string): ArrayBuffer {
  if (!(bytes instanceof Uint8Array) || bytes.byteLength === 0) {
    throw new Error(`${label} input is empty`);
  }
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

type PhpJob =
  | { kind: "list"; roots: string[] }
  | { kind: "dump" };

type CompilePhpFiles = (phase: string, files: string[]) => Promise<unknown>;

async function compileFiles(
  label: string,
  files: string[],
  compile: CompilePhpFiles,
): Promise<void> {
  if (files.length === 0) return;
  try {
    await compile(`compile (${files.length} files)`, files);
    return;
  } catch (err) {
    if (files.length === 1) throw err;

    const mid = Math.ceil(files.length / 2);
    console.warn(
      `[opcache-prewarm:${label}] compile batch of ${files.length} failed; ` +
      `splitting into ${mid} + ${files.length - mid} (${summarizeError(err)})`,
    );
    await compileFiles(label, files.slice(0, mid), compile);
    await compileFiles(label, files.slice(mid), compile);
  }
}

function summarizeError(err: unknown): string {
  const text = err instanceof Error ? err.message : String(err);
  const phpLine = text
    .split("\n")
    .find((line) => /(?:Fatal error|Parse error|WebAssembly\.Exception|exited with code)/.test(line));
  return (phpLine ?? text.split("\n")[0] ?? "unknown error").trim();
}

function buildJobScript(job: PhpJob): string {
  // Each job script:
  //   - list:    walk roots, emit ===PHPLIST_BEGIN===\n<path>\n…<path>\n===PHPLIST_END===
  //   - dump:    walk cacheDir, emit ===OCDUMP_BEGIN=== framing
  // STDERR carries human-readable progress; STDOUT is the structured channel.
  if (job.kind === "list") {
    return `
$roots = json_decode(${JSON.stringify(JSON.stringify(job.roots))}, true);
echo "===PHPLIST_BEGIN===\\n";
$count = 0;
foreach ($roots as $root) {
    if (!is_dir($root)) { fwrite(STDERR, "[prewarm] skip missing root $root\\n"); continue; }
    $it = new RecursiveIteratorIterator(
        new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS),
        RecursiveIteratorIterator::LEAVES_ONLY
    );
    foreach ($it as $f) {
        if (!$f->isFile()) continue;
        if (strtolower($f->getExtension()) !== 'php') continue;
        echo base64_encode($f->getPathname()) . "\\n";
        $count++;
    }
}
echo "===PHPLIST_END===\\n";
fwrite(STDERR, "[prewarm] listed $count php files\\n");
`.trim();
  }

  // dump
  return `
$cacheDir = ${JSON.stringify(CACHE_DIR)};
$entries = [];
if (is_dir($cacheDir)) {
    $it = new RecursiveIteratorIterator(
        new RecursiveDirectoryIterator($cacheDir, FilesystemIterator::SKIP_DOTS),
        RecursiveIteratorIterator::LEAVES_ONLY
    );
    foreach ($it as $f) {
        if ($f->isFile()) { $entries[] = $f->getPathname(); }
    }
}
// base64-encoded line records keep the host-side parser simple while
// preserving arbitrary cache-file bytes.
echo "===OCDUMP_BEGIN===\\n";
echo count($entries) . "\\n";
$bytes = 0;
foreach ($entries as $path) {
    $contents = @file_get_contents($path);
    if ($contents === false) {
        fwrite(STDERR, "[prewarm] read failed: $path\\n");
        $contents = '';
    }
    echo base64_encode($path) . "\\n";
    echo base64_encode($contents) . "\\n";
    $bytes += strlen($contents);
}
echo "===OCDUMP_END===\\n";
fwrite(STDERR, "[prewarm] dumped " . count($entries) . " cache files, $bytes bytes\\n");
`.trim();
}


function parseList(buf: Uint8Array): string[] {
  const text = new TextDecoder("utf-8").decode(buf);
  const beginAt = text.indexOf(LIST_BEGIN);
  if (beginAt < 0) {
    throw new Error("[opcache-prewarm] PHPLIST_BEGIN marker not found");
  }
  const body = text.substring(beginAt + LIST_BEGIN.length);
  const endAt = body.indexOf(LIST_END);
  if (endAt < 0) {
    throw new Error("[opcache-prewarm] PHPLIST_END marker not found");
  }
  return body
    .substring(0, endAt)
    .split("\n")
    .filter((line) => line.length > 0)
    .map((b64) => new TextDecoder().decode(base64DecodeToBytes(b64)));
}

function concatChunks(chunks: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const c of chunks) total += c.byteLength;
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.byteLength;
  }
  return out;
}

function ingestDump(buf: Uint8Array, fs: VfsImageFilesystem): number {
  // Decode the entire buffer as UTF-8 (it's now all base64 + ASCII
  // framing). Locate the begin marker line, then read line-pairs:
  //   <count>\n
  //   <base64-path>\n
  //   <base64-content>\n
  //   ... ×count ...
  //   ===OCDUMP_END===\n
  // Anything before the begin marker is stderr leakage or PHP-warning
  // noise and is ignored.
  const text = new TextDecoder("utf-8").decode(buf);
  const beginAt = text.indexOf(DUMP_BEGIN);
  if (beginAt < 0) {
    throw new Error("[opcache-prewarm] OCDUMP_BEGIN marker not found in stdout");
  }
  const body = text.substring(beginAt + DUMP_BEGIN.length);
  const lines = body.split("\n");

  const recordCount = Number.parseInt(lines[0] ?? "", 10);
  if (!Number.isFinite(recordCount)) {
    throw new Error(`[opcache-prewarm] bad record count: ${JSON.stringify(lines[0])}`);
  }

  let cursor = 1;
  let written = 0;
  for (let i = 0; i < recordCount; i++) {
    const pathB64 = lines[cursor++];
    const contentB64 = lines[cursor++];
    if (pathB64 == null || contentB64 == null) {
      throw new Error(`[opcache-prewarm] truncated record ${i}/${recordCount}`);
    }
    const path = new TextDecoder().decode(base64DecodeToBytes(pathB64));
    const content = base64DecodeToBytes(contentB64);
    ensureDirRecursive(fs, dirname(path));
    writeVfsBinary(fs, path, content, 0o644);
    written++;
  }

  const trailer = lines[cursor];
  if (trailer !== "===OCDUMP_END===") {
    throw new Error(
      `[opcache-prewarm] missing OCDUMP_END trailer (got: ${JSON.stringify(trailer)})`,
    );
  }
  return written;
}

function base64DecodeToBytes(b64: string): Uint8Array {
  const bin = Buffer.from(b64, "base64");
  return new Uint8Array(bin.buffer, bin.byteOffset, bin.byteLength);
}
