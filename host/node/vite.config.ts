import { defineConfig } from "vite";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { ensureBindings } from "../scripts/ensure-bindings.mjs";
import { hostBuildFingerprintBanner } from "./src/compiled-worker-entry";

ensureBindings();

// WHY TypeScript: this file configures the build of an npm package that runs
// on Node.js, and Vite reads its configuration as a JavaScript module.

const packageRoot = dirname(fileURLToPath(import.meta.url));
const hostRoot = dirname(packageRoot);

const entries = [
  ["index", "src/index.ts"],
  ["worker-entry", "src/worker-entry.ts"],
  ["node-kernel-worker-entry", "src/node-kernel-worker-entry.ts"],
  ["node-worker-supervisor-entry", "src/node-worker-supervisor-entry.ts"],
  ["node-linux-worker-entry", "src/node-linux-worker-entry.ts"],
  ["node-lazy-asset-resolver-entry", "src/node-lazy-asset-resolver-entry.ts"],
  ["fork-resume-service-worker-node", "src/fork-resume-service-worker-node.ts"],
  // The CI base image's guest daemon (images/ci-base/).
  ["guest-exec-daemon-main", "src/guest-exec-daemon-main.ts"],
  ["kgpu/gpu-worker-node", "src/kgpu/gpu-worker-node.ts"],
  ["vfs/index", "src/vfs/index.ts"],
  ["networking/index", "src/networking/index.ts"],
];

export default defineConfig({
  build: {
    // WHY ssr: the entries are bundled as plain modules with their npm
    // dependencies left external. A client build would rewrite the Node
    // host's `new URL("./x.ts", import.meta.url)` worker lookups into assets.
    ssr: true,
    lib: {
      entry: Object.fromEntries(
        entries.map(([entry, source]) => [entry, resolve(packageRoot, source)]),
      ),
      formats: ["es", "cjs"],
    },
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: true,
    target: "es2022",
    minify: false,
  },
  plugins: [
    {
      name: "kandelo-host-build-fingerprint",
      generateBundle(_options, bundle) {
        const fingerprint = hostBuildFingerprintBanner(hostRoot);
        for (const output of Object.values(bundle)) {
          if (output.type !== "chunk") continue;
          const sourceMapComment = output.code.lastIndexOf("\n//# sourceMappingURL=");
          const end = sourceMapComment === -1 ? output.code.length : sourceMapComment;
          output.code = `${output.code.slice(0, end).trimEnd()}\n${fingerprint}${output.code.slice(end)}`;
        }
      },
    },
  ],
});
