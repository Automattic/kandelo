/**
 * Global setup for playwright.usage-stats-collector.config.ts: real MariaDB
 * and the built PHP collector behind one local HTTP endpoint.
 *
 *   POST /          forwards to the collector (php -S) and returns its status
 *   GET  /counters  the stored daily counters, for specs to assert on
 *
 * The dev server forwards the browser's request bodies here unchanged
 * (vite.usage-stats-test.config.ts), so the collector sees the browser's own
 * Origin and Host checks pass or fail as they would when deployed.
 */
import { spawn } from "node:child_process";
import { createServer, request } from "node:http";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { mysql } from "../../../signalling/spacefast/test/mysql.ts";
import { buildCollector } from "../../../usage-stats/build.mjs";

export default async function setup() {
  const port = Number(process.env.KANDELO_USAGE_STATS_COLLECTOR_PORT);
  if (!port) throw new Error("KANDELO_USAGE_STATS_COLLECTOR_PORT is set by the config");
  // mysql() explains how to provide KANDELO_SIGNALLING_TEST_TOOLS if missing.
  const sql = await mysql();
  const root = await mkdtemp(join(tmpdir(), "kusage-e2e-"));
  const collector = join(root, "collect.php");
  await buildCollector(collector);

  const phpPort = await new Promise<number>(resolve => {
    const probe = createServer().listen(0, "127.0.0.1", () => {
      const { port: free } = probe.address() as { port: number };
      probe.close(() => resolve(free));
    });
  });
  const php = spawn(join(sql.tools, "bin", "php"), ["-S", `127.0.0.1:${phpPort}`, collector], {
    env: { ...process.env, DB_HOST: `localhost:${sql.socket}`, DB_USER: "root", DB_NAME: "signalling" },
    stdio: ["ignore", "ignore", "inherit"],
  });
  for (let attempt = 0; ; attempt++) {
    try { await fetch(`http://127.0.0.1:${phpPort}/`); break; } catch {
      if (attempt > 100) throw new Error("the PHP collector did not start");
      await delay(100);
    }
  }

  const server = createServer(async (req, res) => {
    try {
      if (req.method === "GET" && req.url === "/counters") {
        const exists = await sql.query("SELECT COUNT(*) AS n FROM information_schema.tables WHERE table_schema = 'signalling' AND table_name = 'kandelo_usage_daily'");
        const rows = Number(exists.results[0].n)
          ? (await sql.query("SELECT name, value, count FROM kandelo_usage_daily ORDER BY name, value")).results
          : [];
        res.setHeader("content-type", "application/json");
        res.end(JSON.stringify(rows.map(row => ({ name: String(row.name), value: String(row.value), count: Number(row.count) }))));
        return;
      }
      const chunks: Buffer[] = [];
      for await (const chunk of req) chunks.push(chunk as Buffer);
      const body = Buffer.concat(chunks);
      const upstream = request({ host: "127.0.0.1", port: phpPort, method: req.method, path: "/",
        headers: { ...req.headers, "content-length": String(body.length) } }, reply => {
        res.statusCode = reply.statusCode ?? 502;
        reply.pipe(res);
      });
      upstream.on("error", error => { res.statusCode = 502; res.end(String(error)); });
      upstream.end(body);
    } catch (error) {
      res.statusCode = 500;
      res.end(String(error));
    }
  });
  server.listen(port, "127.0.0.1");
  await once(server, "listening");

  return async () => {
    await new Promise<void>(resolve => server.close(() => resolve()));
    php.kill();
    await sql.close();
    await rm(root, { recursive: true, force: true });
  };
}
