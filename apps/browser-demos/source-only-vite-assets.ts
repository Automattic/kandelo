import { createHash } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  createReadStream,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { parse } from "@babel/parser";
import { browserSourceParserPlugins } from "./browser-binary-imports.mjs";
import type { Plugin, ResolvedConfig, ViteDevServer } from "vite";
import type { DevLazyAssetSource } from "./vite/dev-lazy-assets";
import type {
  SourceOnlyBinarySnapshot,
  SourceOnlyBinarySnapshotSession,
} from "../../host/src/shared/binary-resolver";

const VIRTUAL_PREFIX = "\0kandelo-source-only-asset:";
const MODULE_PREFIX = "virtual:kandelo-source-only-asset:";
const PUBLIC_PREFIX = "__kandelo_source_only_assets__";

/** Bound the complete Vite snapshot set before the consumer allocates bytes. */
export const SOURCE_ONLY_VITE_RETAINED_MAX_BYTES = 1024 * 1024 * 1024;

interface RetainedSourceOnlyAsset {
  relPath: string;
  sha256: string;
  size: number;
  snapshotPath: string;
}

export interface SourceOnlyViteAssets {
  resolve(relPath: string): string;
  tryResolve(relPath: string): string | null;
  /** Serve an image-owned member without retaining a new import URL. */
  serveLazyAsset(relPath: string, base: string): DevLazyAssetSource | null;
  plugin(): Plugin;
  dispose(): void;
}

interface SourceOnlyViteAssetsOptions {
  maxRetainedBytes?: number;
  resolveMirrorImport?: (specifier: string, importer: string) => string | null;
  denyFallbackGlob?: (specifier: string, importer: string) => boolean;
  denyPublicPath?: (relPath: string) => boolean;
  disposeWith?: () => void;
}

export interface SourceOnlyPublicSnapshot {
  path: string;
  deniesRequestPath(relPath: string): boolean;
  dispose(): void;
}

/** Closed authored-public inputs; package members may have any suffix. */
export const SOURCE_ONLY_PUBLIC_FILE_ALLOWLIST = new Set([
  "blob-iframe-interceptor.js",
  "service-worker.js",
  "terminal-fonts-OFL.txt",
  "terminate-atomics-test.html",
  "terminate-atomics-worker.js",
  "trap-signal-test.html",
  "wasm-memory-reclaim-test.html",
  "wasm-memory-reclaim-worker.js",
]);

/** Snapshot only authored static web files; public binary fallbacks stay out. */
export function createSourceOnlyPublicSnapshot(
  publicRoot: string,
): SourceOnlyPublicSnapshot {
  const rootMetadata = lstatSync(publicRoot);
  if (!rootMetadata.isDirectory() || rootMetadata.isSymbolicLink()) {
    throw new Error(`SourceOnly public root is not a real directory: ${publicRoot}`);
  }
  const privateRoot = mkdtempSync(join(tmpdir(), "kandelo-vite-public-"));
  chmodSync(privateRoot, 0o700);
  const snapshotPath = join(privateRoot, "public");
  mkdirSync(snapshotPath, { mode: 0o700 });
  const deniedRequestPaths = new Set<string>();
  let disposed = false;

  function dispose(): void {
    if (disposed) return;
    disposed = true;
    rmSync(privateRoot, { recursive: true, force: true });
  }

  function scanDirectory(source: string, prefix: string): void {
    for (const entry of readdirSync(source, { withFileTypes: true }).sort(
      (left, right) => left.name.localeCompare(right.name),
    )) {
      const sourcePath = join(source, entry.name);
      const relPath = prefix === "" ? entry.name : `${prefix}/${entry.name}`;
      const metadata = lstatSync(sourcePath);
      if (metadata.isSymbolicLink()) {
        throw new Error(`SourceOnly public input is a symlink: ${sourcePath}`);
      }
      if (metadata.isDirectory()) {
        scanDirectory(sourcePath, relPath);
        continue;
      }
      if (!metadata.isFile()) {
        throw new Error(`SourceOnly public input is not a regular file: ${sourcePath}`);
      }
      if (!SOURCE_ONLY_PUBLIC_FILE_ALLOWLIST.has(relPath)) {
        deniedRequestPaths.add(relPath);
        continue;
      }
      const destinationPath = join(snapshotPath, relPath);
      mkdirSync(dirname(destinationPath), { recursive: true, mode: 0o700 });
      copyFileSync(sourcePath, destinationPath);
      // Vite preserves these modes when copying public files into the site.
      // The 0700 parent keeps the snapshot private; deployed files must also
      // be readable by a web server running as another user.
      chmodSync(destinationPath, 0o644);
    }
  }

  try {
    scanDirectory(publicRoot, "");
  } catch (error) {
    dispose();
    throw error;
  }
  process.once("exit", dispose);
  return {
    path: snapshotPath,
    deniesRequestPath(relPath) {
      return deniedRequestPaths.has(relPath.replace(/^\/+/, ""));
    },
    dispose,
  };
}

interface SyntaxNode {
  type?: string;
  start?: number | null;
  end?: number | null;
  [key: string]: unknown;
}

function stringLiteralValue(node: unknown): string | null {
  return typeof node === "object"
      && node !== null
      && (node as SyntaxNode).type === "StringLiteral"
      && typeof (node as { value?: unknown }).value === "string"
    ? (node as { value: string }).value
    : null;
}

function isSupportedUrlGlobOptions(node: unknown): boolean {
  if (
    typeof node !== "object"
    || node === null
    || (node as SyntaxNode).type !== "ObjectExpression"
  ) return false;
  const properties = (node as { properties?: unknown }).properties;
  if (!Array.isArray(properties) || properties.length !== 2) return false;
  const options = new Map<string, string>();
  for (const property of properties) {
    if (
      typeof property !== "object"
      || property === null
      || (property as SyntaxNode).type !== "ObjectProperty"
      || (property as { computed?: unknown }).computed === true
    ) return false;
    const rawKey = (property as { key?: unknown }).key;
    const key = typeof rawKey === "object"
        && rawKey !== null
        && (rawKey as SyntaxNode).type === "Identifier"
        && typeof (rawKey as { name?: unknown }).name === "string"
      ? (rawKey as { name: string }).name
      : stringLiteralValue(rawKey);
    const value = stringLiteralValue((property as { value?: unknown }).value);
    if (key === null || value === null || options.has(key)) return false;
    options.set(key, value);
  }
  return options.get("query") === "?url"
    && options.get("import") === "default";
}

/**
 * The one byte range a `Range` header asks of a `size`-byte asset, or `null`
 * to send the whole asset: no header, a header with several ranges, or one
 * this server does not parse. `"unsatisfiable"` answers 416.
 */
export function sourceOnlyByteRange(
  header: string | undefined,
  size: number,
): { start: number; end: number } | "unsatisfiable" | null {
  const match = header === undefined ? null : /^bytes=(\d*)-(\d*)$/.exec(header.trim());
  if (match === null) return null;
  const [, first, last] = match;
  if (first === "" && last === "") return null;
  if (first === "") {
    const length = Number(last);
    if (length === 0 || size === 0) return "unsatisfiable";
    return { start: Math.max(0, size - length), end: size - 1 };
  }
  const start = Number(first);
  if (last !== "" && Number(last) < start) return null;
  if (start >= size) return "unsatisfiable";
  return { start, end: last === "" ? size - 1 : Math.min(Number(last), size - 1) };
}

function contentType(relPath: string): string {
  if (relPath.endsWith(".wasm")) return "application/wasm";
  if (relPath.endsWith(".json")) return "application/json";
  if (relPath.endsWith(".zip")) return "application/zip";
  return "application/octet-stream";
}

/** Resolve exact lazy binary globs through the same authority as imports.
 * Filesystem globbing alone misses products in the implicit source tree.
 * SourceOnly retains its strict syntax and fallback-denial policy.
 */
export function rewriteBinaryMirrorUrlGlobs(
  code: string,
  importer: string,
  options: {
    resolveMirrorImport: (specifier: string, importer: string) => string | null;
    resolveModule: (relPath: string) => string | null;
    denyFallbackGlob?: (specifier: string, importer: string) => boolean;
    strict?: boolean;
    deferDevImportAnalysis?: boolean;
  },
): string | null {
  if (!code.includes("import.meta.glob")) return null;
  const ast = parse(code, {
    sourceType: "unambiguous",
    sourceFilename: importer,
    plugins: browserSourceParserPlugins(importer),
  });
  const replacements: Array<{ start: number; end: number; text: string }> = [];
  const pending: unknown[] = [ast.program];
  while (pending.length > 0) {
    const candidate = pending.pop();
    if (typeof candidate !== "object" || candidate === null) continue;
    const node = candidate as SyntaxNode;
    if (node.type === "CallExpression") {
      const callee = node.callee as SyntaxNode | undefined;
      const object = callee?.object as SyntaxNode | undefined;
      const property = callee?.property as SyntaxNode | undefined;
      const meta = object?.meta as SyntaxNode | undefined;
      const metaProperty = object?.property as SyntaxNode | undefined;
      if (
        callee?.type === "MemberExpression"
        && (callee.computed as boolean | undefined) === false
        && object?.type === "MetaProperty"
        && meta?.name === "import"
        && metaProperty?.name === "meta"
        && property?.type === "Identifier"
        && property.name === "glob"
      ) {
        const args = node.arguments;
        if (
          Array.isArray(args)
          && typeof args[0] === "object"
          && args[0] !== null
          && (args[0] as SyntaxNode).type === "ArrayExpression"
          && options.strict
        ) {
          throw new Error(
            `array-valued import.meta.glob is not admitted by the SourceOnly Vite boundary: ${importer}`,
          );
        }
        const specifier = Array.isArray(args)
          ? stringLiteralValue(args[0])
          : null;
        if (specifier !== null) {
          const relPath = options.resolveMirrorImport(specifier, importer);
          const deniedFallback = relPath === null
            && (options.denyFallbackGlob?.(specifier, importer) ?? false);
          if (relPath !== null || deniedFallback) {
            if (
              !Array.isArray(args)
              || args.length !== 2
              || !isSupportedUrlGlobOptions(args[1])
              || typeof node.start !== "number"
              || typeof node.end !== "number"
            ) {
              if (options.strict) {
                throw new Error(
                  `SourceOnly mirror glob must use exact lazy { query: "?url", import: "default" } options: ${specifier}`,
                );
              }
              continue;
            }
            const moduleId = relPath === null ? null : options.resolveModule(relPath);
            const moduleImport = options.deferDevImportAnalysis
              ? `((id)=>import(/* @vite-ignore */ id))(${JSON.stringify(moduleId)})`
              : `import(${JSON.stringify(moduleId)})`;
            const replacement = moduleId === null
              ? "({})"
              : `({${JSON.stringify(specifier)}:()=>${moduleImport}.then((module)=>module.default)})`;
            replacements.push({
              start: node.start,
              end: node.end,
              text: replacement,
            });
          }
        }
      }
    }
    for (const value of Object.values(node)) {
      if (Array.isArray(value)) pending.push(...value);
      else if (typeof value === "object" && value !== null) pending.push(value);
    }
  }
  if (replacements.length === 0) return null;
  let rewritten = code;
  for (const replacement of replacements.sort((left, right) =>
    right.start - left.start
  )) {
    rewritten = rewritten.slice(0, replacement.start)
      + replacement.text
      + rewritten.slice(replacement.end);
  }
  return rewritten;
}

/**
 * Copy one pinned aggregate generation behind virtual Vite modules.
 *
 * The first resolution captures the full authored request batch through one
 * parsed aggregate session. Verified bytes move immediately into a private
 * immutable temp directory, so Vite retains neither mutable producer paths nor
 * an unbounded set of Buffers. Later undeclared requests still use the same
 * pinned session and the remaining total-byte budget.
 *
 * When the session reports a new authority (a rebuild replaced the
 * projection), the store drops the old generation's retained members and
 * invalidates their Vite modules, so the next request captures the new
 * generation. URLs already handed out stay valid: they name content by
 * SHA-256 and keep serving the bytes they named until the store is disposed.
 */
export function createSourceOnlyViteAssets(
  snapshotSession: SourceOnlyBinarySnapshotSession,
  declaredRelPaths: readonly string[],
  options: SourceOnlyViteAssetsOptions = {},
): SourceOnlyViteAssets {
  const maxRetainedBytes = options.maxRetainedBytes
    ?? SOURCE_ONLY_VITE_RETAINED_MAX_BYTES;
  if (!Number.isSafeInteger(maxRetainedBytes) || maxRetainedBytes < 0) {
    throw new Error(
      `SourceOnly Vite retained-byte limit must be a non-negative safe integer: ${maxRetainedBytes}`,
    );
  }
  const declared = [...new Set(declaredRelPaths)];
  const byRelPath = new Map<string, string>();
  const absentRelPaths = new Set<string>();
  const byVirtualId = new Map<string, RetainedSourceOnlyAsset>();
  const byPublicPath = new Map<string, RetainedSourceOnlyAsset>();
  let snapshotRoot: string | null = null;
  let retainedBytes = 0;
  let activeLazyBytes = 0;
  let snapshotCount = 0;
  let initialBatchCaptured = false;
  let disposed = false;
  let generation = snapshotSession.authority?.();
  const servers: ViteDevServer[] = [];

  // A rebuild replaced the aggregate: forget what this generation retained
  // and invalidate the virtual modules whose `export default` named it.
  function refreshGeneration(): void {
    const now = snapshotSession.authority?.();
    if (now === undefined || now === generation) return;
    generation = now;
    const stale = [...byVirtualId.keys()];
    byRelPath.clear();
    absentRelPaths.clear();
    byVirtualId.clear();
    retainedBytes = 0;
    initialBatchCaptured = false;
    for (const server of servers) {
      for (const id of stale) {
        const module = server.moduleGraph.getModuleById(id);
        if (module) server.moduleGraph.invalidateModule(module);
      }
    }
  }

  function dispose(): void {
    if (disposed) return;
    disposed = true;
    if (snapshotRoot !== null) {
      rmSync(snapshotRoot, { recursive: true, force: true });
      snapshotRoot = null;
    }
    options.disposeWith?.();
  }
  process.once("exit", dispose);

  function verifySnapshot(snapshot: SourceOnlyBinarySnapshot): void {
    const actualSha256 = createHash("sha256")
      .update(snapshot.bytes)
      .digest("hex");
    if (actualSha256 !== snapshot.sha256) {
      throw new Error(
        `SourceOnly snapshot for ${JSON.stringify(snapshot.relPath)} has sha256 ${actualSha256}, expected ${snapshot.sha256}`,
      );
    }
  }

  function retainSnapshot(snapshot: SourceOnlyBinarySnapshot): void {
    if (byRelPath.has(snapshot.relPath)) return;
    const size = snapshot.bytes.byteLength;
    if (retainedBytes + size > maxRetainedBytes) {
      throw new Error(
        `SourceOnly Vite snapshot set exceeds the ${maxRetainedBytes}-byte total retained-byte limit`,
      );
    }
    verifySnapshot(snapshot);
    snapshotRoot ??= mkdtempSync(join(tmpdir(), "kandelo-vite-source-only-"));
    chmodSync(snapshotRoot, 0o700);
    const snapshotPath = join(
      snapshotRoot,
      `${(snapshotCount++).toString().padStart(6, "0")}.snapshot`,
    );
    writeFileSync(snapshotPath, snapshot.bytes, { flag: "wx", mode: 0o400 });
    chmodSync(snapshotPath, 0o400);
    const virtualId = `${VIRTUAL_PREFIX}${encodeURIComponent(snapshot.relPath)}`;
    const asset = {
      relPath: snapshot.relPath,
      sha256: snapshot.sha256,
      size,
      snapshotPath,
    };
    retainedBytes += size;
    byRelPath.set(snapshot.relPath, virtualId);
    byVirtualId.set(virtualId, asset);
  }

  function captureBatch(relPaths: readonly string[]): void {
    if (disposed) throw new Error("SourceOnly Vite asset store is disposed");
    const unique = [...new Set(relPaths)].filter(
      (relPath) => !byRelPath.has(relPath) && !absentRelPaths.has(relPath),
    );
    if (unique.length === 0) return;
    const remaining = maxRetainedBytes - retainedBytes;
    const snapshots = snapshotSession.snapshots(unique, remaining);
    if (snapshots.length !== unique.length) {
      throw new Error("SourceOnly snapshot session returned the wrong batch size");
    }
    for (const [index, snapshot] of snapshots.entries()) {
      const requested = unique[index]!;
      if (snapshot === null) {
        absentRelPaths.add(requested);
        continue;
      }
      if (snapshot.relPath !== requested) {
        throw new Error(
          `SourceOnly snapshot returned ${JSON.stringify(snapshot.relPath)} for ${JSON.stringify(requested)}`,
        );
      }
      retainSnapshot(snapshot);
    }
  }

  function retain(relPath: string): string {
    refreshGeneration();
    if (!initialBatchCaptured) {
      captureBatch([...declared, relPath]);
      initialBatchCaptured = true;
    } else if (!byRelPath.has(relPath) && !absentRelPaths.has(relPath)) {
      captureBatch([relPath]);
    }
    const virtualId = byRelPath.get(relPath);
    if (virtualId === undefined) {
      throw new Error(
        `Browser binary ${relPath} is not owned by the pinned SourceOnly projection`,
      );
    }
    return virtualId;
  }

  function tryRetain(relPath: string): string | null {
    refreshGeneration();
    if (!initialBatchCaptured) {
      captureBatch([...declared, relPath]);
      initialBatchCaptured = true;
    } else if (!byRelPath.has(relPath) && !absentRelPaths.has(relPath)) {
      captureBatch([relPath]);
    }
    return byRelPath.get(relPath) ?? null;
  }


  function publish(asset: RetainedSourceOnlyAsset, base: string): string {
    const publicPath =
      `${base}${PUBLIC_PREFIX}/${asset.sha256}/` +
      encodeURIComponent(basename(asset.relPath));
    byPublicPath.set(publicPath, asset);
    return publicPath;
  }

  return {
    resolve: retain,
    tryResolve: tryRetain,
    serveLazyAsset(relPath, base) {
      if (disposed) throw new Error("SourceOnly Vite asset store is disposed");
      refreshGeneration();
      const id = byRelPath.get(relPath);
      const retained = id === undefined ? undefined : byVirtualId.get(id);
      if (retained !== undefined) return { kind: "path", path: publish(retained, base) };

      // Hashed module URLs keep a snapshot for the life of the server.
      // A runtime asset request only owns its snapshot until the response
      // closes, so visiting many guest files cannot exhaust the import budget.
      const remaining = maxRetainedBytes - activeLazyBytes;
      const [snapshot] = snapshotSession.snapshots([relPath], remaining);
      if (snapshot === null) return null;
      if (snapshot === undefined || snapshot.relPath !== relPath) {
        throw new Error(`SourceOnly lazy snapshot did not match ${JSON.stringify(relPath)}`);
      }
      const size = snapshot.bytes.byteLength;
      if (size > remaining) throw new Error("SourceOnly lazy responses exceed their in-flight byte limit");
      verifySnapshot(snapshot);
      activeLazyBytes += size;
      let released = false;
      return {
        kind: "snapshot", bytes: snapshot.bytes, sha256: snapshot.sha256,
        release() {
          if (released) return;
          released = true;
          activeLazyBytes -= size;
        },
      };
    },
    dispose,
    plugin(): Plugin {
      let config: ResolvedConfig | null = null;
      return {
        name: "source-only-verified-assets",
        enforce: "pre",
        configResolved(resolved) {
          config = resolved;
        },
        resolveId(source) {
          if (source.startsWith(MODULE_PREFIX)) {
            return retain(decodeURIComponent(source.slice(MODULE_PREFIX.length)));
          }
          return source.startsWith(VIRTUAL_PREFIX) ? source : null;
        },
        transform(code, id) {
          if (options.resolveMirrorImport === undefined) return null;
          const rewritten = rewriteBinaryMirrorUrlGlobs(code, id, {
            resolveMirrorImport: options.resolveMirrorImport,
            resolveModule: (relPath) => tryRetain(relPath) === null
              ? null : `${MODULE_PREFIX}${encodeURIComponent(relPath)}`,
            denyFallbackGlob: options.denyFallbackGlob,
            strict: true,
          });
          return rewritten === null ? null : { code: rewritten, map: null };
        },
        load(id) {
          // After a generation change the module may be reloaded before
          // anything resolves it again: capture it from the new authority.
          if (id.startsWith(VIRTUAL_PREFIX)) {
            tryRetain(decodeURIComponent(id.slice(VIRTUAL_PREFIX.length)));
          }
          const asset = byVirtualId.get(id);
          if (asset === undefined) return null;
          if (config === null) {
            throw new Error("SourceOnly Vite asset loaded before config resolution");
          }
          if (config.command === "serve") {
            return `export default ${JSON.stringify(publish(asset, config.base))};`;
          }
          const referenceId = this.emitFile({
            type: "asset",
            name: basename(asset.relPath),
            source: readFileSync(asset.snapshotPath),
          });
          return `export default import.meta.ROLLUP_FILE_URL_${referenceId};`;
        },
        configureServer(server: ViteDevServer) {
          servers.push(server);
          server.httpServer?.once("close", dispose);
          server.middlewares.use((request, response, next) => {
            const pathname = new URL(
              request.url ?? "/",
              "http://127.0.0.1",
            ).pathname;
            const asset = byPublicPath.get(pathname);
            if (asset === undefined) {
              let publicRelPath: string;
              try {
                publicRelPath = decodeURIComponent(pathname).replace(/^\/+/, "");
              } catch {
                response.statusCode = 400;
                response.end("Malformed URL encoding");
                return;
              }
              if (options.denyPublicPath?.(publicRelPath) === true) {
                response.statusCode = 404;
                response.end("SourceOnly ambient public files are unavailable");
                return;
              }
              next();
              return;
            }
            if (request.method !== "GET" && request.method !== "HEAD") {
              response.statusCode = 405;
              response.end("Method not allowed");
              return;
            }
            const etag = `\"${asset.sha256}\"`;
            const ifRange = request.headers["if-range"];
            const range = ifRange === undefined || ifRange === etag
              ? sourceOnlyByteRange(request.headers.range, asset.size)
              : null;
            response.setHeader("Accept-Ranges", "bytes");
            response.setHeader("ETag", etag);
            if (range === "unsatisfiable") {
              response.statusCode = 416;
              response.setHeader("Content-Range", `bytes */${asset.size}`);
              response.end();
              return;
            }
            response.statusCode = range === null ? 200 : 206;
            response.setHeader("Content-Type", contentType(asset.relPath));
            response.setHeader(
              "Content-Length",
              range === null ? asset.size : range.end - range.start + 1,
            );
            if (range !== null) {
              response.setHeader(
                "Content-Range",
                `bytes ${range.start}-${range.end}/${asset.size}`,
              );
            }
            response.setHeader(
              "Cache-Control",
              "public, max-age=31536000, immutable",
            );
            if (request.method === "HEAD") {
              response.end();
              return;
            }
            const stream = createReadStream(asset.snapshotPath, range ?? {});
            stream.on("error", (error) => response.destroy(error));
            stream.pipe(response);
          });
        },
      };
    },
  };
}
