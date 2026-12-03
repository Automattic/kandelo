/**
 * Execute the deployable collector against real MariaDB, once through
 * mysqli (WP Cloud and other PHP hosts) and once through a Spacefast
 * sf_db()/sf_auth() double that forwards SQL to the same server.
 */
import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { createServer } from "node:http";
import { once } from "node:events";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { mysql } from "../../signalling/spacefast/test/mysql.ts";
import { buildCollector } from "../build.mjs";

const execute = promisify(execFile);
const SCHEMA = "kandelo-usage/1";
const HOST = "kandelo.example";
const sameOrigin = { HTTP_HOST: HOST, HTTP_ORIGIN: `https://${HOST}` };

type Sql = Awaited<ReturnType<typeof mysql>>;
interface Request {
  server?: Record<string, string>;
  body?: string;
  env?: Record<string, string>;
  auth?: unknown;
  /** The test expects a 503 and its logged reason is not a failure. */
  expectUnavailable?: boolean;
}

async function fixture(t: TestContext, mode: "mysqli" | "spacefast", options: { unbuilt?: boolean } = {}) {
  const sql = await mysql(); t.after(() => sql.close());
  const root = await mkdtemp(join(tmpdir(), "kusage-php-")); t.after(() => rm(root, { recursive: true, force: true }));
  const collector = join(root, "collect.php");
  if (options.unbuilt) await writeFile(collector, await readFile(new URL("../collect.php", import.meta.url), "utf8"));
  else await buildCollector(collector);

  let brokerUrl = "";
  if (mode === "spacefast") {
    const broker = createServer(async (req, res) => {
      try {
        let body = ""; for await (const chunk of req) body += chunk;
        const { statement, values } = JSON.parse(body);
        res.end(JSON.stringify(await sql.query(statement, values)));
      } catch (error) { res.writeHead(503); res.end(JSON.stringify({ error: String(error) })); }
    });
    broker.listen(0, "127.0.0.1"); await once(broker, "listening");
    t.after(() => new Promise<void>(resolve => broker.close(() => resolve())));
    brokerUrl = `http://127.0.0.1:${(broker.address() as { port: number }).port}`;
  }

  const wrapper = join(root, "run.php");
  const platform = mode === "spacefast" ? `
function sf_auth() { global $input; if (($input['auth'] ?? null) === 'throw') throw new RuntimeException('auth down'); return $input['auth']; }
function sf_db() { return new TestDb(); }
class TestDb {
  function send($statement, $values) {
    $body = file_get_contents(${JSON.stringify(brokerUrl)}, false, stream_context_create(['http' => ['method' => 'POST', 'header' => 'Content-Type: application/json', 'content' => json_encode(compact('statement', 'values')), 'ignore_errors' => true]]));
    $reply = json_decode($body, true);
    if (!is_array($reply) || isset($reply['error'])) throw new RuntimeException('SQL failed: ' . $body);
    return $reply;
  }
  function execute($statement, $values = []) { return $this->send($statement, $values); }
  function query($statement, $values = []) { return $this->send($statement, $values)['results']; }
}` : "";
  await writeFile(wrapper, `<?php
$input = json_decode(file_get_contents($argv[1]), true);
$_SERVER = $input['server'];
foreach ($input['env'] as $name => $value) putenv("$name=$value");
define('KANDELO_USAGE_TEST_BODY_FILE', $input['bodyFile']);
${platform}
ob_start();
require ${JSON.stringify(collector)};
$output = ob_get_clean();
echo json_encode(['status' => http_response_code() ?: 200, 'output' => $output]);
`);

  const dbEnv = mode === "mysqli"
    ? { DB_HOST: `localhost:${sql.socket}`, DB_USER: "root", DB_NAME: "signalling" }
    : {};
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
      auth: request.auth ?? { userId: "guest:anon_" + "a".repeat(32), isGuest: true },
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

const batch = (events: unknown[]) => JSON.stringify({ schema: SCHEMA, events });

for (const mode of ["mysqli", "spacefast"] as const) {
  test(`${mode}: catalogued events become daily counters and nothing else is stored`, { timeout: 120000 }, async t => {
    const { sql, post, counters } = await fixture(t, mode);
    assert.equal(await post({ body: batch([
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
    ]) }), 204);
    assert.deepEqual(await counters(), {
      "computer.created": 3,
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
    });

    // A second batch adds to the same rows.
    assert.equal(await post({ body: batch([
      { name: "computer.created", props: { source: "library", template: "shell" } },
    ]) }), 204);
    const after = await counters();
    assert.equal(after["computer.created"], 4);
    assert.equal(after["computer.created:template=shell"], 2);

    // The only other state is the rate-limit key and the secret behind it.
    const tables = await sql.query("SELECT table_name AS name FROM information_schema.tables WHERE table_schema = 'signalling' AND table_name LIKE 'kandelo_usage%' ORDER BY table_name");
    assert.deepEqual(tables.results.map(row => row.name), ["kandelo_usage_daily", "kandelo_usage_rate", "kandelo_usage_secret"]);
    const keys = await sql.query("SELECT rate_key FROM kandelo_usage_rate");
    assert.equal(keys.results.length, 1);
    assert.match(String(keys.results[0].rate_key), /^[a-f0-9]{64}$/);
    for (const raw of ["203.0.113.5", "anon_"]) {
      const leaked = await sql.query(`SELECT COUNT(*) AS n FROM kandelo_usage_rate WHERE rate_key LIKE '%${raw}%'`);
      assert.equal(Number(leaked.results[0].n), 0, "rate-limit keys never store the raw source");
    }
  });

  test(`${mode}: requests the collector refuses store nothing`, { timeout: 120000 }, async t => {
    const { post, counters } = await fixture(t, mode);
    const valid = batch([{ name: "preview.navigated" }]);
    assert.equal(await post({ body: valid, server: { REQUEST_METHOD: "GET" } }), 405);
    assert.equal(await post({ body: valid, server: { HTTP_ORIGIN: "https://evil.example" } }), 403);
    assert.equal(await post({ body: valid, server: { HTTP_ORIGIN: "", HTTP_REFERER: `https://${HOST}/` } }), 204);
    assert.equal(await post({ body: valid, server: { HTTP_ORIGIN: "", HTTP_REFERER: "https://evil.example/" } }), 403);
    assert.equal(await post({ body: valid, server: { HTTP_ORIGIN: "" } }), 403, "an origin is required");
    assert.equal(await post({ body: valid, server: { HTTP_ORIGIN: `http://${HOST}:8080` } }), 403, "the port is part of the origin");
    assert.equal(await post({ body: "x".repeat(20000) }), 413);
    assert.equal(await post({ body: valid, server: { CONTENT_LENGTH: "999999" } }), 413);
    assert.equal(await post({ body: "not json" }), 400);
    assert.equal(await post({ body: JSON.stringify({ schema: "other/1", events: [] }) }), 400);
    assert.equal(await post({ body: JSON.stringify({ schema: SCHEMA, events: { name: "preview.navigated" } }) }), 400);
    assert.deepEqual(await counters(), { "preview.navigated": 1 }, "only the same-origin Referer request counted");
  });

  test(`${mode}: each source gets a bounded rate`, { timeout: 120000 }, async t => {
    const { sql, post, counters } = await fixture(t, mode);
    const one = batch([{ name: "preview.navigated" }]);
    assert.equal(await post({ body: one }), 204);
    await sql.query("UPDATE kandelo_usage_rate SET tokens = 0, updated_at = UTC_TIMESTAMP()");
    assert.equal(await post({ body: one }), 429, "an empty bucket refuses the batch");
    assert.equal((await counters())["preview.navigated"], 1);
    await sql.query("UPDATE kandelo_usage_rate SET updated_at = UTC_TIMESTAMP() - INTERVAL 5 SECOND");
    assert.equal(await post({ body: one }), 204, "tokens refill over time");
    // A different source has its own bucket.
    const other = mode === "spacefast"
      ? { auth: { userId: "guest:anon_" + "b".repeat(32), isGuest: true } }
      : { server: { REMOTE_ADDR: "198.51.100.7" } };
    assert.equal(await post({ body: one, ...other }), 204);
    assert.equal((await sql.query("SELECT COUNT(*) AS n FROM kandelo_usage_rate")).results[0].n, "2");
    // Keys idle for more than a day are deleted by the next request.
    await sql.query("UPDATE kandelo_usage_rate SET updated_at = UTC_TIMESTAMP() - INTERVAL 2 DAY");
    assert.equal(await post({ body: one }), 204);
    assert.equal((await sql.query("SELECT COUNT(*) AS n FROM kandelo_usage_rate")).results[0].n, "1");
  });

  test(`${mode}: an unavailable platform fails without counting`, { timeout: 120000 }, async t => {
    const { post, counters } = await fixture(t, mode);
    const body = batch([{ name: "preview.navigated" }]);
    if (mode === "spacefast") {
      assert.equal(await post({ body, auth: "throw", expectUnavailable: true }), 503);
      assert.equal(await post({ body, auth: { isGuest: true }, expectUnavailable: true }), 503, "a verified identity is required");
    } else {
      assert.equal(await post({ body, env: { DB_HOST: "", DB_NAME: "" }, expectUnavailable: true }), 503);
      assert.equal(await post({ body, server: { REMOTE_ADDR: "not-an-address" }, expectUnavailable: true }), 503);
    }
    assert.deepEqual(await counters(), {});
  });
}

test("mysqli: one IPv6 /64 is one rate-limit source", { timeout: 120000 }, async t => {
  const { sql, post } = await fixture(t, "mysqli");
  const one = batch([{ name: "preview.navigated" }]);
  assert.equal(await post({ body: one, server: { REMOTE_ADDR: "2001:db8:1:2::10" } }), 204);
  assert.equal(await post({ body: one, server: { REMOTE_ADDR: "2001:db8:1:2:ffff::1" } }), 204);
  assert.equal(await post({ body: one, server: { REMOTE_ADDR: "2001:db8:1:3::10" } }), 204);
  assert.equal((await sql.query("SELECT COUNT(*) AS n FROM kandelo_usage_rate")).results[0].n, "2");
});

test("mysqli: the bucket caps a burst from one source", { timeout: 120000 }, async t => {
  const { sql, post } = await fixture(t, "mysqli");
  const one = batch([{ name: "preview.navigated" }]);
  assert.equal(await post({ body: one }), 204);
  // Leave two tokens: two more requests pass, the third is refused. Each
  // PHP request can take over a second under load, so the last update is
  // moved ahead of the database clock before each one; no time elapses as
  // far as the refill is concerned.
  await sql.query("UPDATE kandelo_usage_rate SET tokens = 2");
  const noRefill = () => sql.query("UPDATE kandelo_usage_rate SET updated_at = UTC_TIMESTAMP() + INTERVAL 1 HOUR");
  await noRefill();
  assert.equal(await post({ body: one }), 204);
  await noRefill();
  assert.equal(await post({ body: one }), 204);
  await noRefill();
  assert.equal(await post({ body: one }), 429);
});

test("an unbuilt collector refuses to count", { timeout: 120000 }, async t => {
  const { post, counters } = await fixture(t, "mysqli", { unbuilt: true });
  assert.equal(await post({ body: batch([{ name: "preview.navigated" }]), expectUnavailable: true }), 503);
  assert.deepEqual(await counters(), {});
});

/** The SQL blocks under "Useful queries" in the README, each with its leading comment. */
async function readmeQueries(): Promise<{ title: string; sql: string }[]> {
  const readme = await readFile(new URL("../README.md", import.meta.url), "utf8");
  const section = readme.split("\nUseful queries")[1];
  assert.ok(section, "the README has a Useful queries section");
  const block = section.split("```sql\n")[1]!.split("\n```")[0]!;
  return block.split(";").map(chunk => {
    const lines = chunk.trim().split("\n");
    const comments = lines.filter(line => line.trim().startsWith("--"));
    return {
      title: comments.map(line => line.replace(/^\s*--\s?/, "")).join(" "),
      sql: lines.filter(line => !line.trim().startsWith("--")).join("\n").trim(),
    };
  }).filter(query => query.sql);
}

test("the README's queries answer from counters the collector stored", { timeout: 120000 }, async t => {
  const { sql, post } = await fixture(t, "mysqli");
  assert.equal(await post({ body: batch([
    { name: "visit", props: { entry: "direct", referrer: "hacker_news" } },
    { name: "visit", props: { entry: "direct", referrer: "github" } },
    { name: "visit", props: { entry: "computer", referrer: "github" } },
    { name: "computer.created", props: { source: "library", template: "shell" } },
    { name: "computer.created", props: { source: "page_load", template: "custom" } },
    { name: "boot.completed", props: { template: "shell", duration: "1-5s" } },
    { name: "boot.failed", props: { template: "shell", stage: "download" } },
    { name: "activity.launched", props: { activity: "custom", kind: "package" } },
    { name: "webmcp.tool_called", props: { tool: "run_command", outcome: "ok" } },
    { name: "webmcp.tool_called", props: { tool: "run_command", outcome: "ENOENT" } },
    { name: "network.session_created" },
    { name: "network.join_result", props: { result: "connected", engine: "blink" } },
  ]) }), 204);

  const queries = await readmeQueries();
  assert.ok(queries.length >= 9, `found ${queries.length} README queries`);
  const answers = new Map<string, Record<string, unknown>[]>();
  for (const query of queries) {
    assert.ok(query.title, `every README query has a comment: ${query.sql}`);
    const { results } = await sql.query(query.sql);
    // Each query is covered by the events above, so an empty answer means
    // the README names a counter the collector does not store.
    assert.ok(results.length > 0, `README query returned nothing: ${query.title}`);
    answers.set(query.title, results.map(row => Object.fromEntries(
      Object.entries(row).filter(([key]) => key !== "day").map(([key, value]) => [key, String(value)]))));
  }
  const answer = (prefix: string) => {
    const match = [...answers].find(([title]) => title.startsWith(prefix));
    assert.ok(match, `README query "${prefix}" exists`);
    return match[1];
  };
  assert.deepEqual(answer("Daily totals for one event"), [{ count: "2" }]);
  assert.deepEqual(answer("Where visitors came from"), [{ referrer: "github", visits: "2" }, { referrer: "hacker_news", visits: "1" }]);
  assert.deepEqual(answer("Boots that completed and failed"), [{ completed: "1", failed: "1" }]);
  assert.deepEqual(answer("Failed boots by template"), [{ template: "shell", stage: "download", failures: "1" }]);
  assert.deepEqual(answer("WebMCP calls per tool"), [{ tool: "run_command", calls: "2", failed: "1" }]);
  assert.deepEqual(answer("Network sessions created"), [
    { name: "network.join_result:result", value: "connected", total: "1" },
    { name: "network.session_created", value: "", total: "1" },
  ]);
});
