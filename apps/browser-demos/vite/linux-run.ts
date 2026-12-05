import { createHash } from "node:crypto";
import { createReadStream, existsSync, readFileSync } from "node:fs";
import { chmod, copyFile, lstat, mkdir, mkdtemp, readdir, rename, rm, stat, writeFile } from "node:fs/promises";
import type { ServerResponse } from "node:http";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import type { Plugin } from "vite";
import catalog from "../../../host/src/linux/distros.json";
import { BUILTIN_DISTROS, UNKERNEL_VERSION } from "../../../host/src/linux/engine";

function byteRange(header: string | undefined, size: number): [number, number] | null {
  if (!header) return [0, size - 1];
  const match = /^bytes=(\d*)-(\d*)$/.exec(header);
  if (!match || (!match[1] && !match[2])) return null;
  const start = match[1] ? Number(match[1]) : Math.max(0, size - Number(match[2]));
  const end = match[1] && match[2] ? Math.min(size - 1, Number(match[2])) : size - 1;
  return start >= 0 && start <= end && Number.isSafeInteger(start) && Number.isSafeInteger(end)
    ? [start, end] : null;
}

async function serveFile(
  path: string, rangeHeader: string | undefined, method: string, response: ServerResponse,
  immutable = false,
): Promise<void> {
  const { size } = await stat(path);
  const range = byteRange(rangeHeader, size);
  response.setHeader("Accept-Ranges", "bytes");
  if (immutable) response.setHeader("Cache-Control", "public, max-age=31536000, immutable, no-transform");
  response.setHeader("Cross-Origin-Resource-Policy", "same-origin");
  response.setHeader("Content-Type", path.endsWith(".mjs") ? "text/javascript" :
    path.endsWith(".wasm") ? "application/wasm" : "application/octet-stream");
  if (!range) {
    response.writeHead(416, { "Content-Range": "bytes */" + size }).end();
    return;
  }
  const [start, end] = range;
  response.statusCode = rangeHeader ? 206 : 200;
  response.setHeader("Content-Length", end - start + 1);
  if (rangeHeader) response.setHeader("Content-Range", "bytes " + start + "-" + end + "/" + size);
  if (method === "HEAD") {
    response.end();
    return;
  }
  const stream = createReadStream(path, { start, end });
  response.once("close", () => stream.destroy());
  stream.once("error", (error) => response.destroy(error)).pipe(response);
}

/** Serve the pinned SDK intact so its module worker and WASM URLs stay relative. */
export function linuxRun(repoRoot: string): Plugin {
  const requireHost = createRequire(join(repoRoot, "host/package.json"));
  const images = new Map<string, Promise<string>>();
  const sources = join(repoRoot, "local-binaries/linux-run-source", "v" + UNKERNEL_VERSION);
  const hasSources = existsSync(sources);
  const releasePath = "__kandelo_linux_run/v" + UNKERNEL_VERSION;
  let outputRoot: string;

  function distroImage(distro: (typeof BUILTIN_DISTROS)[number]): Promise<string> {
    let image = images.get(distro.name);
    if (!image) {
      const nodeEntry = requireHost.resolve("unkernel/node");
      image = import(pathToFileURL(nodeEntry).href).then(
        (sdk: typeof import("../../../host/node_modules/unkernel/dist/node.mjs")) =>
          sdk.fetchDistro(distro.name, { releaseUrl: new URL(".", distro.image).href }),
      );
      images.set(distro.name, image);
      void image.catch(() => { images.delete(distro.name); });
    }
    return image;
  }

  return {
    name: "kandelo-linux-run",
    config(_config, { command }) {
      return {
        define: {
          __KANDELO_LINUX_RUN_RELEASE__: JSON.stringify(command === "build" && hasSources ? releasePath + "/" : null),
        },
      };
    },
    configResolved(config) {
      outputRoot = resolve(config.root, config.build.outDir);
    },
    configureServer(server) {
      const base = server.config.base.replace(/\/?$/, "/");
      const prefix = base + "__kandelo_linux_run/";
      server.middlewares.use(async (request, response, next) => {
        const url = new URL(request.url ?? "/", "http://dev.invalid");
        if (!url.pathname.startsWith(prefix)) return next();
        const key = url.pathname.slice(prefix.length);
        const method = request.method ?? "";
        if (method !== "GET" && method !== "HEAD") {
          response.writeHead(405).end();
          return;
        }
        try {
          const nodeEntry = requireHost.resolve("unkernel/node");
          const distro = BUILTIN_DISTROS.find(({ name }) => key === name + ".erofs");
          if (distro) {
            await serveFile(await distroImage(distro), request.headers.range, method, response);
            return;
          }
          if (/^(?:web\.mjs|unkernel\.wasm|_chunks\/[\w.-]+\.mjs)$/.test(key)) {
            await serveFile(join(dirname(nodeEntry), key), request.headers.range, method, response);
            return;
          }
          response.writeHead(404).end();
        } catch (error) {
          response.writeHead(503, { "Content-Type": "text/plain; charset=utf-8" })
            .end(error instanceof Error ? error.message : String(error));
        }
      });
    },
    configurePreviewServer(server) {
      const prefix = server.config.base.replace(/\/?$/, "/") + releasePath + "/";
      server.middlewares.use((request, response, next) => {
        // Serve these files before Vite's compression and static middleware.
        // EROFS offsets and source archive digests refer to the original bytes.
        const pathname = new URL(request.url ?? "/", "http://preview.invalid").pathname;
        const method = request.method;
        if (!pathname.startsWith(prefix) || (method !== "GET" && method !== "HEAD")) return next();
        const key = pathname.slice(prefix.length);
        const isImage = BUILTIN_DISTROS.some(({ name }) => key === name + ".erofs");
        const isArchive = /^source\/[a-zA-Z0-9][a-zA-Z0-9_.-]*\.(?:tar(?:\.(?:gz|xz|bz2|zst))?|tgz|rpm)$/.test(key);
        if (!isImage && !isArchive) return next();
        void serveFile(join(outputRoot, releasePath, key), request.headers.range, method, response, true).catch(next);
      });
    },
    async writeBundle() {
      if (!hasSources) return;
      const inventory = sourceInventory(sources);
      const sdk = dirname(requireHost.resolve("unkernel/node"));
      const sdkVersion = JSON.parse(readFileSync(join(sdk, "../package.json"), "utf8")).version;
      if (sdkVersion !== UNKERNEL_VERSION) throw new Error("Installed Unkernel does not match the Linux release catalog");

      const destination = join(outputRoot, releasePath);
      await mkdir(dirname(destination), { recursive: true });
      const staging = await mkdtemp(join(dirname(destination), ".building-"));
      try {
        await mkdir(join(staging, "_chunks"));
        for (const name of await readdir(join(sdk, "_chunks"))) {
          if (!/^[\w.-]+\.mjs$/.test(name)) continue;
          await copyChecked(join(sdk, "_chunks", name), join(staging, "_chunks", name));
        }
        await copyChecked(join(sdk, "web.mjs"), join(staging, "web.mjs"));
        await copyChecked(join(sdk, "unkernel.wasm"), join(staging, "unkernel.wasm"), catalog.unkernelWasm);
        for (const distro of BUILTIN_DISTROS) {
          await copyChecked(await distroImage(distro), join(staging, distro.name + ".erofs"), distro);
        }
        await stageSources(sources, join(staging, "source"), sdk, inventory);
        // mkdtemp keeps the incomplete release private. The finished assets
        // need the same access as the surrounding static site.
        await chmod(staging, (await stat(dirname(destination))).mode & 0o777);
        await rm(destination, { recursive: true, force: true });
        await rename(staging, destination);
      } finally {
        await rm(staging, { recursive: true, force: true });
      }
    },
  };
}

const licenseFiles = ["LICENSE", "LICENSE-MIT", "THIRD-PARTY.md"];
const reservedSourceFiles = [...licenseFiles, "SHA256SUMS", "index.html"];

interface SourceFile {
  name: string;
  sha256: string;
}

function sourceInventory(dir: string): SourceFile[] {
  const files = readFileSync(join(dir, "SHA256SUMS"), "utf8").trim().split("\n").map(line => {
    const match = /^([0-9a-f]{64})  ([a-zA-Z0-9][a-zA-Z0-9_.-]*)$/.exec(line);
    if (!match || reservedSourceFiles.includes(match[2])) {
      throw new Error("Invalid Linux distribution source inventory entry");
    }
    return { name: match[2], sha256: match[1] };
  });
  if (new Set(files.map(file => file.name)).size !== files.length ||
      !files.some(file => file.name === "NOTICE.md") ||
      ["unkernel-", "linux-", "alpine-", "debian-"].some(
        prefix => !files.some(file => file.name.startsWith(prefix)),
      )) {
    throw new Error("Linux distribution requires a notice and sources for Unkernel, Linux, Alpine, and Debian");
  }
  return files;
}

async function copyChecked(
  input: string, output: string, expected: { size?: number; sha256?: string } = {},
): Promise<void> {
  const metadata = await lstat(input);
  if (!metadata.isFile() || !metadata.size) throw new Error("Linux distribution input must be a nonempty regular file: " + input);
  await copyFile(input, output);
  if (!expected.sha256) return;
  const hash = createHash("sha256");
  let size = 0;
  for await (const chunk of createReadStream(output)) {
    size += chunk.length;
    hash.update(chunk);
  }
  if ((expected.size !== undefined && expected.size !== size) || hash.digest("hex") !== expected.sha256) {
    throw new Error("Linux distribution input does not match its pinned digest: " + input);
  }
}

async function stageSources(dir: string, output: string, sdk: string, inventory: SourceFile[]): Promise<void> {
  await mkdir(output);
  for (const name of licenseFiles) {
    await copyChecked(join(sdk, "..", name), join(output, name));
  }
  for (const file of inventory) {
    await copyChecked(join(dir, file.name), join(output, file.name), file);
  }
  await writeFile(join(output, "SHA256SUMS"), inventory.map(file => file.sha256 + "  " + file.name + "\n").join(""));
  const links = ["NOTICE.md", ...licenseFiles, "SHA256SUMS",
    ...inventory.filter(file => file.name !== "NOTICE.md").map(file => file.name)];
  await writeFile(join(output, "index.html"),
    "<!doctype html><meta charset=utf-8><title>Linux support source code and licenses</title>" +
    "<h1>Linux support source code and licenses</h1><p>Unkernel " + UNKERNEL_VERSION + "</p><ul>" +
    links.map(name => '<li><a href="' + name + '">' + name + "</a></li>").join("") + "</ul>\n");
}
