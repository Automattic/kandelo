import { fileURLToPath } from "url";
import path from "path";
import fs from "fs";
import type { Plugin } from "vite";
import { ensureHostBindings } from "../../../../../host/scripts/ensure-bindings.mjs";
import { resolvePackageRuntimeFile } from "../../../../../scripts/package-runtime-file";
import { tryResolveBinary } from "../../../../../host/src/binary-resolver";

ensureHostBindings();

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "../../../../..");

const phpIcuRuntime = resolvePackageRuntimeFile(repoRoot, "php", "icu.dat");

function resolveKernelArtifactsAlias(): Plugin {
  const KERNEL = "@kernel-wasm";
  const ROOTFS = "@rootfs-vfs";
  // The image WRITER, which this harness needs because it edits the rootfs
  // image before booting a kernel from it. `KandeloImageFs.create()` is
  // synchronous and a fetch is not, so a browser page installs the module's
  // bytes once up front — Node reads them off disk and the browser cannot.
  //
  // This config has its own alias list, separate from the browser demos', so
  // an alias the demos resolve is not one this page resolves. That is why the
  // import had to arrive here as well as in the page.
  const IMAGE_MODULE32 = "@kandelo-image-module32-wasm";
  return {
    name: "resolve-kernel-artifacts-alias",
    enforce: "pre",
    resolveId(source) {
      const queryIdx = source.indexOf("?");
      const pathPart = queryIdx === -1 ? source : source.slice(0, queryIdx);
      const query = queryIdx === -1 ? "" : source.slice(queryIdx);

      if (pathPart === KERNEL) {
        const file = tryResolveBinary("kernel.wasm");
        if (file) return file + query;
        this.error(
          "kernel.wasm was not accepted from the standard local, fetched, or packaged locations. " +
          "Run `bash build.sh` from the repo root or fetch package binaries.",
        );
      }

      if (pathPart === IMAGE_MODULE32) {
        const file = tryResolveBinary("kandelo_image_module32.wasm");
        if (file) return file + query;
        this.error(
          "kandelo_image_module32.wasm was not accepted from the standard local, fetched, or packaged locations. " +
          "Run `scripts/dev-shell.sh bash crates/kandelo-image-module/build-wasm.sh`.",
        );
      }

      if (pathPart === ROOTFS) {
        const file = tryResolveBinary("rootfs.kandelo-disk")
          ?? tryResolveBinary("programs/rootfs.kandelo-disk");
        if (file) return file + query;
        this.error(
          "rootfs.kandelo-disk was not accepted from the standard local, fetched, or packaged locations. " +
          "Run `bash build.sh` from the repo root or fetch the rootfs package.",
        );
      }

      return null;
    },
  };
}

function findPhpArtifact(name: string): string | null {
  if (phpIcuRuntime) {
    // All PHP artifacts served by this harness come from the single complete
    // package tier selected with icu.dat. Never let per-file resolver priority
    // compose local and fetched builds.
    return phpIcuRuntime.closureHostPaths.get(`php/${name}`) ?? null;
  }
  if (name === "icu.dat") return null;
  const candidates = [
    path.resolve(__dirname, "../../bin", name),
    ...(name === "php.wasm"
      ? [path.resolve(__dirname, "../../php-src/sapi/cli/php")]
      : []),
  ];
  return candidates.find((candidate) => {
    try {
      return fs.statSync(candidate).isFile();
    } catch {
      return false;
    }
  }) ?? null;
}

function servePhpArtifacts(): Plugin {
  return {
    name: "serve-php-artifacts",
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        if (req.url === "/php-runtime-files/icu.dat") {
          if (!phpIcuRuntime) {
            res.statusCode = 404;
            res.end("the declared PHP icu.dat runtime file is not materialized");
            return;
          }
          res.setHeader("Content-Type", "application/json");
          res.end(JSON.stringify({
            artifact: phpIcuRuntime.artifact,
            guestPath: phpIcuRuntime.guestPath,
            mode: phpIcuRuntime.mode,
          }));
          return;
        }
        const prefix = "/php-artifacts/";
        if (!req.url?.startsWith(prefix)) {
          next();
          return;
        }
        let name: string;
        try {
          name = decodeURIComponent(req.url.slice(prefix.length));
        } catch {
          res.statusCode = 400;
          res.end("invalid percent-encoding in PHP artifact name");
          return;
        }
        if (
          name === "."
          || name === ".."
          || !/^[A-Za-z0-9._-]+$/.test(name)
        ) {
          res.statusCode = 400;
          res.end("invalid PHP artifact name");
          return;
        }
        const artifact = findPhpArtifact(name);
        if (!artifact) {
          res.statusCode = 404;
          res.end(name === "icu.dat"
            ? "the declared PHP icu.dat runtime file is not materialized"
            : `${name} not found. Run \`bash packages/registry/php/build-php.sh\` ` +
              "or fetch package binaries.");
          return;
        }
        const data = fs.readFileSync(artifact);
        res.setHeader(
          "Content-Type",
          name.endsWith(".wasm") || name.endsWith(".so")
            ? "application/wasm"
            : "application/octet-stream",
        );
        res.end(data);
      });
    },
  };
}

// Required for SharedArrayBuffer. A middleware sets these because Vite's own
// `server.headers` are missing from its 304 responses, and WebKit refuses a
// worker's module that answers without them.
function crossOriginIsolation(): Plugin {
  return {
    name: "cross-origin-isolation",
    configureServer(server) {
      server.middlewares.use((_req, res, next) => {
        res.setHeader("Cross-Origin-Opener-Policy", "same-origin");
        res.setHeader("Cross-Origin-Embedder-Policy", "require-corp");
        next();
      });
    },
  };
}

export default {
  root: __dirname,
  plugins: [crossOriginIsolation(), resolveKernelArtifactsAlias(), servePhpArtifacts()],
  server: {
    fs: {
      allow: [repoRoot],
    },
  },
};
