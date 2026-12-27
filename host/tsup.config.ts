import { defineConfig } from "tsup";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { ensureHostBindings } from "./scripts/ensure-bindings.mjs";
import { hostBuildFingerprintBanner } from "./src/compiled-worker-entry";

ensureHostBindings();

const hostRoot = dirname(fileURLToPath(import.meta.url));

export default defineConfig({
  entry: [
    "src/index.ts",
    "src/browser.ts",
    "src/worker-entry.ts",
    "src/worker-entry-browser.ts",
    "src/node-kernel-worker-entry.ts",
    "src/node-worker-supervisor-entry.ts",
    "src/node-linux-worker-entry.ts",
    "src/node-lazy-asset-resolver-entry.ts",
    "src/worker-main.ts",
    "src/program-policy-node-worker.ts",
    "src/program-policy-browser-worker.ts",
    // The kernel's fork resume generator Worker (fork-resume-service.ts).
    "src/fork-resume-service-worker-node.ts",
    "src/fork-resume-service-worker-browser.ts",
    // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] The kernel's
    // retirement checks rewriter Worker (retirement-checks-service.ts).
    "src/retirement-checks-worker-browser.ts",
    // The CI base image's guest daemon (images/ci-base/), a Node program.
    "src/guest-exec-daemon-main.ts",
    // The kgpu GPU worker: the Node entry `kgpu-node.ts` starts, and the
    // module the browser runs as a Worker.
    "src/kgpu/gpu-worker-node.ts",
    "src/kgpu/gpu-worker.ts",
    "src/vfs/index.ts",
    "src/networking/index.ts",
    "src/framebuffer/index.ts",
  ],
  format: ["esm", "cjs"],
  dts: true,
  sourcemap: true,
  clean: true,
  target: "es2022",
  splitting: false,
  banner: {
    js: hostBuildFingerprintBanner(hostRoot),
  },
  onSuccess: async () => {
    // Bundling erases the vendored source directory, but redistribution must
    // keep its upstream attribution and documented local modifications.
    const tlsNoticeDir = resolve(hostRoot, "dist/networking/tls");
    mkdirSync(tlsNoticeDir, { recursive: true });
    copyFileSync(
      resolve(hostRoot, "src/networking/tls/NOTICE"),
      resolve(tlsNoticeDir, "NOTICE"),
    );
    const outputDir = resolve(hostRoot, "dist/audio");
    mkdirSync(outputDir, { recursive: true });
    copyFileSync(
      resolve(hostRoot, "src/audio/pcm-audio-worklet.js"),
      resolve(outputDir, "pcm-audio-worklet.js"),
    );
  },
});
