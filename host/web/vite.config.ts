import { defineConfig } from "vite";
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { ensureBindings } from "../scripts/ensure-bindings.mjs";

ensureBindings();

// WHY TypeScript: this file configures the build of an npm package that runs
// in browsers, and Vite reads its configuration as a JavaScript module.

const packageRoot = dirname(fileURLToPath(import.meta.url));
const hostRoot = dirname(packageRoot);
const repoRoot = dirname(hostRoot);

// A Worker is reached through a URL, not an import, so each one is an entry.
const entries = [
  "web/src/index.ts",
  "web/src/vfs/index.ts",
  "web/src/networking/index.ts",
  "web/src/framebuffer/index.ts",
  "web/src/browser-kernel-worker-entry.ts",
  "web/src/worker-entry-browser.ts",
  "web/src/fork-resume-service-worker-browser.ts",
  "web/src/retirement-checks-worker-browser.ts",
  "web/src/linux/browser-worker.ts",
  "src/kgpu/gpu-worker.ts",
];

const KERNEL_URL_MODULE = "\0kandelo-web-kernel-url";
const ROOTFS_URL_MODULE = "\0kandelo-web-rootfs-url";

export default defineConfig({
  build: {
    // WHY ssr: the modules are written out one to one with their npm
    // dependencies left external. A client build would bundle each
    // `new Worker(new URL("./x.js", import.meta.url))` target into an asset
    // that the bundler of the consuming application cannot follow.
    ssr: true,
    lib: {
      entry: entries.map((entry) => resolve(hostRoot, entry)),
      formats: ["es"],
    },
    rolldownOptions: {
      output: {
        // WHY preserveModules: the sources name their Workers and the PCM
        // worklet relative to their own file. Keeping every module at its
        // source path keeps each of those URLs correct in the package.
        preserveModules: true,
        preserveModulesRoot: hostRoot,
        entryFileNames: "[name].js",
      },
    },
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: true,
    target: "es2022",
    minify: false,
  },
  plugins: [
    {
      name: "kandelo-web-default-artifacts",
      enforce: "pre",
      resolveId(source) {
        if (source === "@kernel-wasm?url") return KERNEL_URL_MODULE;
        if (source === "@rootfs-vfs?url") return ROOTFS_URL_MODULE;
        return null;
      },
      load(id) {
        if (id === KERNEL_URL_MODULE) {
          // The bundler writes a module without a source file to
          // `dist/_virtual/`, one directory below the kernel.
          return 'export default new URL("../kernel.wasm", import.meta.url).href;';
        }
        if (id === ROOTFS_URL_MODULE) {
          return 'throw new Error("@kandelo/web ships no rootfs image: pass the image bytes as vfsImage");';
        }
        return null;
      },
    },
    {
      name: "kandelo-web-static-files",
      closeBundle() {
        // The resolver names the kernel every source-checkout host runs, and
        // fails when none is built, so a package never ships without its
        // kernel.
        const kernel = execFileSync(
          "bash",
          [resolve(repoRoot, "scripts/resolve-binary.sh"), "kernel.wasm"],
          { encoding: "utf8" },
        ).trim();
        copyFileSync(kernel, resolve(packageRoot, "dist/kernel.wasm"));
        // An AudioWorklet module is loaded by URL and is plain JavaScript in
        // the sources, so no entry carries it.
        const audioDir = resolve(packageRoot, "dist/web/src/audio");
        mkdirSync(audioDir, { recursive: true });
        copyFileSync(
          resolve(packageRoot, "src/audio/pcm-audio-worklet.js"),
          resolve(audioDir, "pcm-audio-worklet.js"),
        );
      },
    },
  ],
});
