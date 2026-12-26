/** The browser app's build configuration, for this one page. */
import path from "node:path";
import { fileURLToPath } from "node:url";
import { browserRootfsModuleSpecifier } from "../../../apps/browser-demos/browser-module-contract.mjs";
import base from "../../../apps/browser-demos/vite.config";

/** This page boots its own image, so it needs no built root file system. */
const withoutRootfs = {
  name: "no-root-file-system",
  enforce: "pre" as const,
  resolveId: (source: string) => source.startsWith(browserRootfsModuleSpecifier) ? "\0no-rootfs" : null,
  load: (id: string) => id === "\0no-rootfs" ? "export default '';" : null,
};

const here = path.dirname(fileURLToPath(import.meta.url));

export default async (environment: { command: "build" | "serve"; mode: string }) => {
  const config = await (base as (environment: unknown) => any)(environment);
  return {
    ...config,
    root: here,
    base: "/",
    publicDir: false,
    plugins: [withoutRootfs, ...config.plugins],
    worker: { ...config.worker, plugins: () => [withoutRootfs, ...config.worker.plugins()] },
    build: {
      ...config.build,
      outDir: process.env.KANDELO_SHLIB_BENCH_DIST,
      minify: false,
      rollupOptions: { input: path.join(here, "index.html") },
    },
  };
};
