import type { Plugin, PreviewServer, ViteDevServer } from "vite";

export const crossOriginIsolationHeaders = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
  "Cross-Origin-Resource-Policy": "same-origin",
};

/**
 * Serve a full response for worker scripts in the local dev and preview servers.
 * Worker startup in WebKit has failed under COEP when Vite revalidates a cached
 * worker script. Removing the worker request validators makes Vite send the
 * script with the isolation headers and preserves caching for other resources.
 * The deployed service worker applies the isolation headers to cached assets.
 */
export function forceFreshDevWorkerResponses(): Plugin {
  function attachMiddleware(
    middlewares: ViteDevServer["middlewares"] | PreviewServer["middlewares"],
  ): void {
    middlewares.use((req, _res, next) => {
      if (req.headers["sec-fetch-dest"] === "worker") {
        delete req.headers["if-none-match"];
        delete req.headers["if-modified-since"];
      }
      next();
    });
  }

  return {
    name: "force-fresh-dev-worker-responses",
    configureServer(server) {
      attachMiddleware(server.middlewares);
    },
    configurePreviewServer(server) {
      attachMiddleware(server.middlewares);
    },
  };
}
