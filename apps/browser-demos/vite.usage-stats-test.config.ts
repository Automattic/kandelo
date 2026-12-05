import { request } from "node:http";
import type { IncomingMessage, ServerResponse } from "node:http";
import { defineConfig, type Plugin } from "vite";
import appConfig from "./vite.config";

/**
 * The app with anonymous usage counting turned on, for
 * playwright.usage-stats*.config.ts. Counting sends to a same-origin path
 * this server records, so a spec can read exactly what the browser sent.
 * With KANDELO_USAGE_STATS_FORWARD set (the full-stack config), each body
 * is also forwarded to the real PHP collector and its status is returned.
 */
export const USAGE_STATS_TEST_PATH = "/__usage-stats-test";
process.env.VITE_KANDELO_USAGE_STATS_URL = USAGE_STATS_TEST_PATH;

function usageStatsRecorder(): Plugin {
  const bodies: string[] = [];
  const forward = process.env.KANDELO_USAGE_STATS_FORWARD;
  return {
    name: "kandelo-usage-stats-recorder",
    configureServer(server) {
      server.middlewares.use((req: IncomingMessage, res: ServerResponse, next: () => void) => {
        const path = (req.url ?? "").split("?")[0];
        if (path === `${USAGE_STATS_TEST_PATH}/recorded`) {
          if (req.method === "DELETE") bodies.length = 0;
          res.setHeader("content-type", "application/json");
          res.end(JSON.stringify(bodies));
          return;
        }
        if (path !== USAGE_STATS_TEST_PATH) { next(); return; }
        const chunks: Buffer[] = [];
        req.on("data", chunk => chunks.push(chunk as Buffer));
        req.on("end", () => {
          const body = Buffer.concat(chunks);
          if (req.method === "POST") bodies.push(body.toString("utf8"));
          if (!forward) { res.statusCode = req.method === "POST" ? 204 : 405; res.end(); return; }
          // The collector checks Origin or Referer against Host, so the
          // browser's own headers go through unchanged.
          const upstream = request(forward, {
            method: req.method,
            headers: { ...req.headers, "content-length": String(body.length) },
          }, reply => {
            res.statusCode = reply.statusCode ?? 502;
            reply.pipe(res);
          });
          upstream.on("error", error => { res.statusCode = 502; res.end(String(error)); });
          upstream.end(body);
        });
      });
    },
  };
}

// Use the same worker pipeline, artifact resolution and runtime policy as the
// application, as vite.grouped-vfs-test.config.ts does.
export default defineConfig(async env => {
  const config = typeof appConfig === "function" ? await appConfig(env) : await appConfig;
  return {
    ...config,
    plugins: [usageStatsRecorder(), ...(config.plugins ?? [])],
    server: { ...config.server, host: "127.0.0.1", hmr: false },
  };
});
