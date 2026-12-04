/**
 * Execute the deployable PHP collector (WP Cloud and other PHP hosts)
 * against real MariaDB through mysqli. The Spacefast JavaScript collector
 * has its own suite in spacefast-collector.ts.
 */
import assert from "node:assert/strict";
import { test } from "node:test";
import { readFile } from "node:fs/promises";
import { batch, fixture, HOST, MIXED_COUNTERS, MIXED_EVENTS, SCHEMA } from "./support.ts";

{
  const mode = "mysqli";
  test(`${mode}: catalogued events become daily counters and nothing else is stored`, { timeout: 120000 }, async t => {
    const { sql, post, counters } = await fixture(t);
    assert.equal(await post({ body: batch(MIXED_EVENTS) }), 204);
    assert.deepEqual(await counters(), MIXED_COUNTERS);

    // A second batch adds to the same rows.
    assert.equal(await post({ body: batch([
      { name: "computer.created", props: { source: "library", template: "shell" } },
    ]) }), 204);
    const after = await counters();
    assert.equal(after["computer.created"], 5);
    assert.equal(after["computer.created:template=shell"], 2);

    // The only other state is the rate-limit key and the secret behind it.
    const tables = await sql.query("SELECT table_name AS name FROM information_schema.tables WHERE table_schema = 'signalling' AND table_name LIKE 'kandelo_usage%' ORDER BY table_name");
    assert.deepEqual(tables.results.map(row => row.name), ["kandelo_usage_daily", "kandelo_usage_rate", "kandelo_usage_secret"]);
    const keys = await sql.query("SELECT rate_key FROM kandelo_usage_rate");
    assert.equal(keys.results.length, 1);
    assert.match(String(keys.results[0].rate_key), /^[a-f0-9]{64}$/);
    for (const raw of ["203.0.113.5"]) {
      const leaked = await sql.query(`SELECT COUNT(*) AS n FROM kandelo_usage_rate WHERE rate_key LIKE '%${raw}%'`);
      assert.equal(Number(leaked.results[0].n), 0, "rate-limit keys never store the raw source");
    }
  });

  test(`${mode}: requests the collector refuses store nothing`, { timeout: 120000 }, async t => {
    const { post, counters } = await fixture(t);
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
    const { sql, post, counters } = await fixture(t);
    const one = batch([{ name: "preview.navigated" }]);
    assert.equal(await post({ body: one }), 204);
    // A PHP request can take over a second under load; dating the last
    // update ahead of the database clock keeps the bucket from refilling.
    await sql.query("UPDATE kandelo_usage_rate SET tokens = 0, updated_at = UTC_TIMESTAMP() + INTERVAL 1 HOUR");
    assert.equal(await post({ body: one }), 429, "an empty bucket refuses the batch");
    assert.equal((await counters())["preview.navigated"], 1);
    await sql.query("UPDATE kandelo_usage_rate SET updated_at = UTC_TIMESTAMP() - INTERVAL 5 SECOND");
    assert.equal(await post({ body: one }), 204, "tokens refill over time");
    // A different source has its own bucket.
    const other = { server: { REMOTE_ADDR: "198.51.100.7" } };
    assert.equal(await post({ body: one, ...other }), 204);
    assert.equal((await sql.query("SELECT COUNT(*) AS n FROM kandelo_usage_rate")).results[0].n, "2");
    // Keys idle for more than a day are deleted by the next request.
    await sql.query("UPDATE kandelo_usage_rate SET updated_at = UTC_TIMESTAMP() - INTERVAL 2 DAY");
    assert.equal(await post({ body: one }), 204);
    assert.equal((await sql.query("SELECT COUNT(*) AS n FROM kandelo_usage_rate")).results[0].n, "1");
  });

  test(`${mode}: an unavailable platform fails without counting`, { timeout: 120000 }, async t => {
    const { post, counters } = await fixture(t);
    const body = batch([{ name: "preview.navigated" }]);
    assert.equal(await post({ body, env: { DB_HOST: "", DB_NAME: "" }, expectUnavailable: true }), 503);
    assert.equal(await post({ body, server: { REMOTE_ADDR: "not-an-address" }, expectUnavailable: true }), 503);
    assert.deepEqual(await counters(), {});
  });
}

test("mysqli: one IPv6 /64 is one rate-limit source", { timeout: 120000 }, async t => {
  const { sql, post } = await fixture(t);
  const one = batch([{ name: "preview.navigated" }]);
  assert.equal(await post({ body: one, server: { REMOTE_ADDR: "2001:db8:1:2::10" } }), 204);
  assert.equal(await post({ body: one, server: { REMOTE_ADDR: "2001:db8:1:2:ffff::1" } }), 204);
  assert.equal(await post({ body: one, server: { REMOTE_ADDR: "2001:db8:1:3::10" } }), 204);
  assert.equal((await sql.query("SELECT COUNT(*) AS n FROM kandelo_usage_rate")).results[0].n, "2");
});

test("mysqli: the bucket caps a burst from one source", { timeout: 120000 }, async t => {
  const { sql, post } = await fixture(t);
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
  const { post, counters } = await fixture(t, { unbuilt: true });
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
  const { sql, post } = await fixture(t);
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
