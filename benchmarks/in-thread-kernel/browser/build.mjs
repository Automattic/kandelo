// Bundle page.ts and BrowserKernel's Workers with esbuild, standing in for the
// Vite features the host uses (`?worker&url`, asset `?url`, import.meta.env).
// Usage: node build.mjs <outdir>
import { build } from "esbuild";
import { resolve, dirname, basename } from "node:path";
import { mkdirSync } from "node:fs";

const out = resolve(process.argv[2]);
mkdirSync(out, { recursive: true });
const assets = {
  "@kernel-wasm": "/kernel.wasm",
  "@rootfs-vfs": "/rootfs.vfs",
  "@kandelo-image-module32-wasm": "/image32.wasm",
  "@kandelo-image-module-positioned32-wasm": "/image32-positioned.wasm",
};
let n = 0;
const built = new Map();
const vitePlugin = {
  name: "vite-isms",
  setup(b) {
    b.onResolve({ filter: /\?worker&url$/ }, (args) => ({
      path: resolve(args.resolveDir, args.path.replace(/\?worker&url$/, "")), namespace: "worker-url",
    }));
    b.onLoad({ filter: /.*/, namespace: "worker-url" }, async (args) => {
      let name = built.get(args.path);
      if (!name) {
        name = `w${n++}-${basename(args.path).replace(/\.ts$/, "")}.mjs`;
        built.set(args.path, name);
        await bundle(args.path, name);
      }
      return { contents: `export default ${JSON.stringify("/" + name)};`, loader: "js" };
    });
    b.onResolve({ filter: /\?url$/ }, (args) => {
      const key = args.path.replace(/\?url$/, "");
      if (!(key in assets)) throw new Error(`unmapped asset ${args.path}`);
      return { path: key, namespace: "asset-url" };
    });
    b.onLoad({ filter: /.*/, namespace: "asset-url" }, (args) => ({
      contents: `export default ${JSON.stringify(assets[args.path])};`, loader: "js",
    }));
  },
};
async function bundle(entry, name) {
  await build({
    entryPoints: [entry], bundle: true, format: "esm", platform: "browser", target: "es2022",
    outfile: resolve(out, name), plugins: [vitePlugin], logLevel: "error",
    define: { "import.meta.env.BASE_URL": '"/"', "import.meta.env.DEV": "false", "import.meta.env.PROD": "true", "import.meta.env.MODE": '"production"' },
    external: ["node:*", "fs", "path", "url", "os", "net", "child_process", "worker_threads", "crypto"],
  });
}
await bundle(resolve(dirname(new URL(import.meta.url).pathname), "page.ts"), "page.mjs");
console.log(`bundled page + ${built.size} workers into ${out}`);
