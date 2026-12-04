/**
 * The Spacefast JavaScript collector against real MariaDB through the same
 * D1-shaped interface Spacefast's env.DB provides, and its agreement with
 * the PHP collector on identical input.
 */
import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import { mysql } from "../../signalling/spacefast/test/mysql.ts";
import catalog from "../catalog.json" with { type: "json" };
import usageStatsRoute, { collectBumps, RATE_CAPACITY, resetForTesting, type Database } from "../spacefast.ts";
import { batch, fixture, MIXED_COUNTERS, MIXED_EVENTS } from "./support.ts";

const ORIGIN = "https://kandelo.example";

async function database(t: TestContext) {
  const sql = await mysql(); t.after(() => sql.close());
  resetForTesting();
  return sql;
}

function post(db: Database | undefined, body: string, headers: Record<string, string> = {}, method = "POST") {
  const init: RequestInit = { method, headers: { origin: ORIGIN, ...headers } };
  if (method !== "GET" && method !== "HEAD") init.body = body;
  return usageStatsRoute(new Request(`${ORIGIN}/usage-stats`, init), { env: { DB: db } });
}

async function counters(sql: Awaited<ReturnType<typeof mysql>>): Promise<Record<string, number>> {
  const exists = await sql.query("SELECT COUNT(*) AS n FROM information_schema.tables WHERE table_schema = 'signalling' AND table_name = 'kandelo_usage_daily'");
  if (Number(exists.results[0]!.n) === 0) return {};
  const rows = await sql.query("SELECT name, value, count, day = UTC_DATE() AS today FROM kandelo_usage_daily");
  return Object.fromEntries(rows.results.map(row => {
    assert.equal(String(row.today), "1", "counters are keyed by the UTC day");
    return [row.value === "" ? String(row.name) : `${row.name}=${row.value}`, Number(row.count)];
  }));
}

test("catalogued events become daily counters and nothing about visitors is stored", { timeout: 120000 }, async t => {
  const sql = await database(t);
  assert.equal((await post(sql.db, batch(MIXED_EVENTS))).status, 204);
  assert.deepEqual(await counters(sql), MIXED_COUNTERS);
  assert.equal((await post(sql.db, batch([{ name: "computer.created", props: { template: "shell" } }]))).status, 204);
  const after = await counters(sql);
  assert.equal(after["computer.created"], 5);
  assert.equal(after["computer.created:template=shell"], 2);
  // Besides counters, the only state is one Space-wide rate-limit row.
  const tables = await sql.query("SELECT table_name AS name FROM information_schema.tables WHERE table_schema = 'signalling' AND table_name LIKE 'kandelo_usage%' ORDER BY table_name");
  assert.deepEqual(tables.results.map(row => row.name), ["kandelo_usage_daily", "kandelo_usage_rate"]);
  assert.equal((await sql.query("SELECT COUNT(*) AS n FROM kandelo_usage_rate")).results[0]!.n, "1");
});

/** Deterministic pseudo-random batches that mix valid, invalid and unknown input. */
function fuzzBatches(seed: number, count: number): unknown[][] {
  let state = seed;
  const random = () => (state = (state * 1103515245 + 12345) % 2147483648) / 2147483648;
  const pick = <T>(items: T[]) => items[Math.floor(random() * items.length)]!;
  const names = [...Object.keys(catalog.events), "not.catalogued"];
  const junk = ["", "x", "Has Spaces", "a".repeat(129), "https://example.com/a?b", "ok", "1", "2-5", "custom", "shell"];
  const valueFor = (rule: unknown): unknown => {
    if (random() < 0.25) return random() < 0.2 ? 7 : pick(junk);
    if (Array.isArray(rule)) return pick(rule);
    if (typeof rule === "string" && rule.startsWith("bucket:")) return pick((catalog.buckets as Record<string, { labels: string[] }>)[rule.slice(7)]!.labels);
    return pick(["shell", "browser-main-shell", "custom", "f".repeat(40), "ENOENT", "ok"]);
  };
  return Array.from({ length: count }, () => Array.from({ length: 1 + Math.floor(random() * 64) }, () => {
    const name = pick(names);
    const rules = ((catalog.events as Record<string, { props?: Record<string, unknown> }>)[name]?.props) ?? {};
    const props: Record<string, unknown> = {};
    for (const [prop, rule] of Object.entries(rules)) if (random() < 0.8) props[prop] = valueFor(rule);
    if (random() < 0.2) props.extra = "x";
    return random() < 0.05 ? name : { name, props };
  }));
}

test("the JavaScript and PHP collectors store the same counters for the same input", { timeout: 300000 }, async t => {
  const php = await fixture(t);
  const sql = await database(t);
  for (const events of fuzzBatches(20261203, 6)) {
    assert.equal(await php.post({ body: batch(events) }), 204);
    assert.equal((await post(sql.db, batch(events))).status, 204);
  }
  const expected = await php.counters();
  assert.ok(Object.keys(expected).length > 50, "the fuzz batches exercise many counters");
  assert.deepEqual(await counters(sql), expected);
});

test("a full batch is written in chunks the database broker accepts", { timeout: 120000 }, async t => {
  const sql = await database(t);
  const events = Array.from({ length: 64 }, (_, i) => ({
    name: "boot.completed",
    props: { template: `t${i}`, duration: "1-5s", image: "download", image_size: "<1MB" },
  }));
  const bumps = collectBumps(catalog as never, events);
  assert.ok(bumps.length > 100, "more rows than one insert carries");
  assert.equal((await post(sql.db, batch(events))).status, 204);
  const stored = await counters(sql);
  assert.equal(Object.keys(stored).length, bumps.length);
  assert.equal(stored["boot.completed"], 64);
});

test("requests the collector refuses store nothing", { timeout: 120000 }, async t => {
  const sql = await database(t);
  const valid = batch([{ name: "preview.navigated" }]);
  const status = async (...args: Parameters<typeof post>) => (await post(...args)).status;
  assert.equal(await status(sql.db, valid, {}, "GET"), 405);
  assert.equal((await post(sql.db, valid, {}, "PUT")).headers.get("allow"), "POST");
  assert.equal(await status(sql.db, valid, { origin: "https://evil.example" }), 403);
  assert.equal(await status(sql.db, valid, { origin: "", referer: `${ORIGIN}/` }), 204);
  assert.equal(await status(sql.db, valid, { origin: "", referer: "https://evil.example/" }), 403);
  assert.equal(await status(sql.db, valid, { origin: "" }), 403, "an origin is required");
  assert.equal(await status(sql.db, valid, { origin: "https://kandelo.example:8443" }), 403, "the port is part of the origin");
  assert.equal(await status(sql.db, valid, { origin: "not a url" }), 403);
  assert.equal(await status(sql.db, valid, { origin: "ftp://kandelo.example" }), 403);
  assert.equal(await status(sql.db, "x".repeat(20000)), 413);
  assert.equal(await status(sql.db, "not json"), 400);
  assert.equal(await status(sql.db, ""), 400);
  assert.equal(await status(sql.db, JSON.stringify({ schema: "other/1", events: [] })), 400);
  assert.equal(await status(sql.db, JSON.stringify({ schema: "kandelo-usage/1", events: { name: "preview.navigated" } })), 400);
  assert.equal(await status(sql.db, JSON.stringify([])), 400);
  assert.deepEqual(await counters(sql), { "preview.navigated": 1 }, "only the same-origin Referer request counted");
});

test("one Space-wide bucket bounds how fast counters grow", { timeout: 120000 }, async t => {
  const sql = await database(t);
  const one = batch([{ name: "preview.navigated" }]);
  assert.equal((await post(sql.db, one)).status, 204);
  const row = await sql.query("SELECT tokens FROM kandelo_usage_rate");
  assert.equal(row.results[0]!.tokens, String(RATE_CAPACITY - 1));
  // The refill is frozen by moving the last update ahead of the database clock.
  await sql.query("UPDATE kandelo_usage_rate SET tokens = 1, updated_at = UTC_TIMESTAMP() + INTERVAL 1 HOUR");
  assert.equal((await post(sql.db, one)).status, 204);
  await sql.query("UPDATE kandelo_usage_rate SET updated_at = UTC_TIMESTAMP() + INTERVAL 1 HOUR");
  const refused = await post(sql.db, one);
  assert.equal(refused.status, 429, "an empty bucket refuses the batch");
  assert.equal(refused.headers.get("retry-after"), "1");
  assert.equal((await counters(sql))["preview.navigated"], 2);
  await sql.query("UPDATE kandelo_usage_rate SET updated_at = UTC_TIMESTAMP() - INTERVAL 5 SECOND");
  assert.equal((await post(sql.db, one)).status, 204, "tokens refill over time");
});

test("an unavailable database fails without counting or disclosing SQL", { timeout: 120000 }, async t => {
  resetForTesting();
  const body = batch([{ name: "preview.navigated" }]);
  assert.equal((await post(undefined, body)).status, 503);
  const logged: unknown[][] = [];
  const original = console.error;
  console.error = (...args: unknown[]) => { logged.push(args); };
  t.after(() => { console.error = original; });
  const failing: Database = { prepare() { throw new Error("SELECT secret FROM somewhere WHERE value = 'leak'"); } };
  assert.equal((await post(failing, body)).status, 503);
  const refusing: Database = { prepare: () => ({ bind: () => ({ all: async () => ({ success: false }) }), all: async () => ({ success: false }) }) };
  assert.equal((await post(refusing, body)).status, 503);
  assert.ok(logged.length >= 2);
  assert.equal(JSON.stringify(logged).includes("leak"), false, "logs carry the error type, not its message");
  // A failed table setup is retried by the next request.
  const sql = await database(t);
  assert.equal((await post(sql.db, body)).status, 204);
});
