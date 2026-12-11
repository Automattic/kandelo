export const crossOriginIsolationHeaders = {
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Embedder-Policy": "require-corp",
  "Cross-Origin-Resource-Policy": "same-origin",
};

// The app and benchmarks resolve Vite separately and share this middleware contract.
interface LocalWorkerServer {
  middlewares: {
    use(handler: (
      request: { headers: Record<string, string | string[] | undefined> },
      response: unknown,
      next: () => void,
    ) => void): unknown;
  };
}

/**
 * Serve a full response for worker scripts in the local dev and preview servers.
 * Worker startup in WebKit has failed under COEP when Vite revalidates a cached
 * worker script. Removing the worker request validators makes Vite send the
 * script with the isolation headers and preserves caching for other resources.
 * The deployed service worker applies the isolation headers to cached assets.
 */
export function forceFreshDevWorkerResponses() {
  function attachMiddleware(server: LocalWorkerServer): void {
    server.middlewares.use((req, _res, next) => {
      if (req.headers["sec-fetch-dest"] === "worker") {
        delete req.headers["if-none-match"];
        delete req.headers["if-modified-since"];
      }
      next();
    });
  }

  return {
    name: "force-fresh-dev-worker-responses",
    configureServer: attachMiddleware,
    configurePreviewServer: attachMiddleware,
  };
}
