import { fileURLToPath } from "node:url";
import path from "node:path";
import fs from "node:fs";
import type { Plugin } from "vite";
import { ensureHostBindings } from "../../../../../host/scripts/ensure-bindings.mjs";
import { resolveBinary } from "../../../../../host/src/binary-resolver";

ensureHostBindings();

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "../../../../..");

const binaryAliases = new Map([
  ["@kernel-wasm", "kernel.wasm"],
  ["@rootfs-vfs", "rootfs.kandelo-disk"],
  ["@kandelo-image-module32-wasm", "kandelo_image_module32.wasm"],
  ["@kandelo-image-module-positioned32-wasm", "kandelo_image_module_positioned32.wasm"],
]);

function resolveKernelArtifactsAlias(): Plugin {
  return {
    name: "resolve-kernel-artifacts-alias",
    enforce: "pre",
    resolveId(source) {
      const queryIdx = source.indexOf("?");
      const pathPart = queryIdx === -1 ? source : source.slice(0, queryIdx);
      const query = queryIdx === -1 ? "" : source.slice(queryIdx);

      const artifact = binaryAliases.get(pathPart);
      return artifact === undefined ? null : resolveBinary(artifact) + query;
    },
  };
}

function serveJsWasm(): Plugin {
  return {
    name: "serve-js-wasm",
    configureServer(server) {
      const jsBinary = resolveBinary("programs/wasm32/js.wasm");
      server.middlewares.use((req, res, next) => {
        if (req.url === "/js.wasm") {
          const data = fs.readFileSync(jsBinary);
          res.setHeader("Content-Type", "application/wasm");
          res.end(data);
          return;
        }
        next();
      });
    },
  };
}

export default {
  root: __dirname,
  plugins: [resolveKernelArtifactsAlias(), serveJsWasm()],
  resolve: { alias: { "@host": path.join(repoRoot, "host/src") } },
  server: {
    headers: {
      "Cross-Origin-Opener-Policy": "same-origin",
      "Cross-Origin-Embedder-Policy": "require-corp",
    },
    fs: {
      allow: [repoRoot],
    },
  },
};
