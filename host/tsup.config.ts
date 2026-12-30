import { build as bundle } from "esbuild";
import { defineConfig, type Options } from "tsup";
import { copyFileSync, mkdirSync, rmSync } from "node:fs";
import { dirname, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { ensureBindings } from "./scripts/ensure-bindings.mjs";
import { hostBuildFingerprintBanner } from "./src/shared/compiled-worker-entry";
import { nodeWorkerSources } from "./src/shared/node/worker-files";

ensureBindings();

const hostRoot = dirname(fileURLToPath(import.meta.url));

// Both builds below write here at the same time, so neither can clean it.
if (!process.argv.includes("--dts-only")) rmSync(resolve(hostRoot, "dist"), { recursive: true, force: true });

const inSource = (path: string) => resolve(hostRoot, "src", path);

/** Our own pages are built by Vite, which gives the address of a file for an
 * import that ends in `?url`. The package does without. */
const fileUrls: NonNullable<Options["esbuildPlugins"]>[number] = {
  name: "file-urls",
  setup(build) {
    const files: Record<string, string> = {
      "@kernel-wasm?url": "../wasm/kernel.wasm",
      "@rootfs-vfs?url": "../wasm/rootfs.kandelo-disk",
    };
    build.onResolve({ filter: /[?&]url$/ }, ({ path, importer, resolveDir }) => {
      const source = resolve(resolveDir, path.replace(/\?.*/, ""));
      return importer === inSource("owner/browser/computer.ts") || files[path]
        ? { namespace: "address", path: files[path] ?? `./${relative(inSource(""), source).replace(/\.ts$/, ".js")}` }
        : { namespace: "code", path: source };
    });
    // What a page's code names becomes a file of the package. Bundlers know this
    // form, and copy the file.
    build.onLoad({ filter: /.*/, namespace: "address" }, ({ path }) => ({
      contents: `export default new URL(${JSON.stringify(path)}, import.meta.url).href;`,
    }));
    // They do not look into the files they copy. So what a Worker starts is in
    // the Worker's own file.
    build.onLoad({ filter: /.*/, namespace: "code" }, async ({ path }) => {
      const { outputFiles } = await bundle({
        entryPoints: [path], bundle: true, write: false, format: "esm", platform: "browser", target: "es2022",
      });
      const code = JSON.stringify(outputFiles[0]!.text);
      return { contents: `export default URL.createObjectURL(new Blob([${code}], { type: "text/javascript" }));` };
    });
  },
};

/** The types of what the package gives. What is `@internal` is not in them. */
const types = (entry: string): Options["dts"] => ({ entry, compilerOptions: { stripInternal: true } });

const both: Options = {
  sourcemap: true,
  target: "es2022",
  splitting: false,
  banner: {
    js: hostBuildFingerprintBanner(hostRoot),
  },
};

export default defineConfig([
  {
    ...both,
    name: "node",
    entry: {
      index: "src/index.ts",
      // The CI base image's guest daemon (images/ci-base/), a Node program.
      "guest-exec-daemon-main": "src/owner/node/guest-exec-daemon-main.ts",
      // The files that these start as Workers.
      ...nodeWorkerSources(),
    },
    format: ["esm", "cjs"],
    dts: types("src/index.ts"),
  },
  {
    ...both,
    name: "browser",
    // `browser.ts`, and the module Workers that it starts.
    entry: [
      "src/browser.ts",
      "src/kernel/browser/kernel-worker.ts",
      "src/program/browser/program-worker.ts",
      "src/linux/browser-worker.ts",
    ],
    // Only modules have `import.meta.url`, by which they find each other.
    format: ["esm"],
    dts: types("src/browser.ts"),
    platform: "browser",
    // A bundler copies a Worker's file as it is, so each has all of its code.
    noExternal: [/.*/],
    esbuildPlugins: [fileUrls],
    // Where files are that an image names without an address, if `start` is not
    // told. Vite says it to our own pages.
    define: { "import.meta.env.BASE_URL": '"/"' },
    onSuccess: async () => {
      const outputDir = resolve(hostRoot, "dist/audio");
      mkdirSync(outputDir, { recursive: true });
      copyFileSync(
        resolve(hostRoot, "src/audio/pcm-audio-worklet.js"),
        resolve(outputDir, "pcm-audio-worklet.js"),
      );
    },
  },
]);
