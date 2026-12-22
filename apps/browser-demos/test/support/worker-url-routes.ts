import type { Plugin } from "esbuild";

/**
 * Resolve Vite's `*.ts?worker&url` imports to a route the spec's own server
 * serves. These specs bundle host sources with esbuild alone, which has no
 * such import. An import without a route fails the bundle.
 */
export function workerUrlRoutes(routes: Readonly<Record<string, string>>): Plugin {
  const suffix = "?worker&url";
  return {
    name: "worker-url-routes",
    setup(build) {
      build.onResolve({ filter: /\?worker&url$/ }, ({ path }) => {
        const name = path.slice(path.lastIndexOf("/") + 1, -suffix.length);
        return name in routes
          ? { path: routes[name], namespace: "worker-url-route" }
          : { errors: [{ text: `no route for Worker entry ${path}` }] };
      });
      build.onLoad({ filter: /.*/, namespace: "worker-url-route" }, ({ path }) => ({
        contents: `export default ${JSON.stringify(path)};`,
      }));
    },
  };
}

/** The kernel's fork resume generator Worker, which forking programs need. */
export const forkResumeWorkerRoute = {
  route: "/fork-resume.mjs",
  source: "host/src/fork-resume-service-worker-browser.ts",
  plugin: () => workerUrlRoutes({ "fork-resume-service-worker-browser.ts": "/fork-resume.mjs" }),
} as const;
