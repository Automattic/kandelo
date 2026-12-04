/** Shared by the PHP and JavaScript collector suites against real MariaDB. */
import assert from "node:assert/strict";
import type { TestContext } from "node:test";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { mysql } from "../../signalling/spacefast/test/mysql.ts";
import { buildCollector } from "../build.mjs";

const execute = promisify(execFile);
export const SCHEMA = "kandelo-usage/1";
export const HOST = "kandelo.example";
const sameOrigin = { HTTP_HOST: HOST, HTTP_ORIGIN: `https://${HOST}` };

type Sql = Awaited<ReturnType<typeof mysql>>;
interface Request {
  server?: Record<string, string>;
  body?: string;
  env?: Record<string, string>;
  /** The test expects a 503 and its logged reason is not a failure. */
  expectUnavailable?: boolean;
}

export async function fixture(t: TestContext, options: { unbuilt?: boolean } = {}) {
  const sql = await mysql(); t.after(() => sql.close());
  const root = await mkdtemp(join(tmpdir(), "kusage-php-")); t.after(() => rm(root, { recursive: true, force: true }));
  const collector = join(root, "collect.php");
  if (options.unbuilt) await writeFile(collector, await readFile(new URL("../collect.php", import.meta.url), "utf8"));
  else await buildCollector(collector);

  const wrapper = join(root, "run.php");
  await writeFile(wrapper, `<?php
$input = json_decode(file_get_contents($argv[1]), true);
$_SERVER = $input['server'];
foreach ($input['env'] as $name => $value) putenv("$name=$value");
define('KANDELO_USAGE_TEST_BODY_FILE', $input['bodyFile']);
ob_start();
require ${JSON.stringify(collector)};
$output = ob_get_clean();
echo json_encode(['status' => http_response_code() ?: 200, 'output' => $output]);
`);

  const dbEnv = { DB_HOST: `localhost:${sql.socket}`, DB_USER: "root", DB_NAME: "signalling" };
  let sequence = 0;
  async function post(request: Request = {}): Promise<number> {
    const n = sequence++;
    const bodyFile = join(root, `body-${n}.json`);
    const inputFile = join(root, `input-${n}.json`);
    await writeFile(bodyFile, request.body ?? "");
    const server = { REQUEST_METHOD: "POST", REMOTE_ADDR: "203.0.113.5", ...sameOrigin, ...request.server };
    server.CONTENT_LENGTH ??= String(Buffer.byteLength(request.body ?? ""));
    await writeFile(inputFile, JSON.stringify({
      server, bodyFile, env: { ...dbEnv, ...request.env },
    }));
    // Collector logs go to stderr so an unexpected status explains itself.
    const { stdout, stderr } = await execute(join(sql.tools, "bin", "php"), ["-d", "error_log=", "-d", "log_errors=1", wrapper, inputFile]);
    const reply = JSON.parse(stdout);
    assert.equal(reply.output, "", "the collector writes no response body");
    if (reply.status === 503 && !request.expectUnavailable) assert.fail(`collector unavailable: ${stderr}`);
    return reply.status;
  }
  async function counters(): Promise<Record<string, number>> {
    const exists = await sql.query("SELECT COUNT(*) AS n FROM information_schema.tables WHERE table_schema = 'signalling' AND table_name = 'kandelo_usage_daily'");
    if (Number(exists.results[0].n) === 0) return {};
    const rows = await sql.query("SELECT name, value, count, day = UTC_DATE() AS today FROM kandelo_usage_daily");
    return Object.fromEntries(rows.results.map(row => {
      assert.equal(String(row.today), "1", "counters are keyed by the UTC day");
      return [row.value === "" ? String(row.name) : `${row.name}=${row.value}`, Number(row.count)];
    }));
  }
  return { sql, post, counters };
}

export const batch = (events: unknown[]) => JSON.stringify({ schema: SCHEMA, events });

/** One batch covering valid, invalid and unknown input; both collectors must agree on it. */
export const MIXED_EVENTS: unknown[] = [
  { name: "computer.created", props: { source: "library", template: "shell", retention: "temporary" } },
  { name: "computer.created", props: { source: "library", template: "custom", retention: "saved", bogus: "x" } },
  // Invalid values are dropped; the event itself still counts.
  { name: "computer.created", props: { source: "elsewhere", template: "Has Spaces", retention: 7 } },
  { name: "network.join_result", props: { result: "ice_failed", engine: "webkit", duration: "15-60s" } },
  { name: "webmcp.tool_called", props: { tool: "run_command", outcome: "ok" } },
  // A hostname is not a catalogued referrer, so it is dropped.
  { name: "visit", props: { entry: "direct", referrer: "jane-doe.com" } },
  // Unknown events and malformed entries are ignored.
  { name: "not.catalogued", props: { source: "library" } },
  "computer.created",
  { props: {} },
  ["computer.created"],
  { name: "preview.navigated", props: ["shell"] },
  { name: "boot.failed", props: { template: "shell", stage: "download", ...Object.fromEntries(Array.from({ length: 12 }, (_, i) => [`x${i}`, "y"])) } },
  // Object prototype names are never catalogued properties.
  JSON.parse('{"name":"computer.created","props":{"__proto__":"x","constructor":"library","toString":"shell"}}'),
];
export const MIXED_COUNTERS: Record<string, number> = {
  "computer.created": 4,
  "computer.created:source=library": 2,
  "computer.created:template=shell": 1,
  "computer.created:template=custom": 1,
  "computer.created:retention=temporary": 1,
  "computer.created:retention=saved": 1,
  "network.join_result": 1,
  "network.join_result:result=ice_failed": 1,
  "network.join_result:engine=webkit": 1,
  "network.join_result:duration=15-60s": 1,
  "network.join_result:result+engine=ice_failed|webkit": 1,
  "webmcp.tool_called": 1,
  "webmcp.tool_called:tool=run_command": 1,
  "webmcp.tool_called:outcome=ok": 1,
  "webmcp.tool_called:tool+outcome=run_command|ok": 1,
  "visit": 1,
  "visit:entry=direct": 1,
  "preview.navigated": 1,
  "boot.failed": 1,
  "boot.failed:template=shell": 1,
  "boot.failed:stage=download": 1,
  "boot.failed:template+stage=shell|download": 1,
};

