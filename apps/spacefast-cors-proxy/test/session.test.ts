import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
import { test } from "node:test";
import { guestBucketKey } from "../src/guest-session.ts";
import type { ProxyDatabase } from "../src/rate-limit.ts";
import { createSessionRoute, refererOrigin, ISSUANCE_TABLE, TRUSTED_IP_HEADER } from "../src/session.ts";

const secret = "c3".repeat(32);
const proxy = "https://proxy.example";
const app = "https://kandelo.dev";

interface Behaviour { secret?: unknown; results?: "missing" | "empty"; changes?: number | "missing"; failOn?: string }
function database(behaviour: Behaviour = {}) {
  const calls: { sql: string; values: unknown[] }[] = [];
  const db: ProxyDatabase = { prepare(sql) {
    let values: unknown[] = [];
    const statement = { bind(...v: unknown[]) { values = v; return statement; }, async all() {
      calls.push({ sql, values });
      if (behaviour.failOn && sql.startsWith(behaviour.failOn)) return { success: false };
      if (sql.startsWith("SELECT secret")) {
        if (behaviour.results === "missing") return { success: true };
        if (behaviour.results === "empty") return { success: true, results: [] };
        return { success: true, results: [{ secret: "secret" in behaviour ? behaviour.secret : secret }] };
      }
      if (sql.startsWith(`UPDATE ${ISSUANCE_TABLE}`)) {
        return behaviour.changes === "missing" ? { success: true } : { success: true, meta: { changes: behaviour.changes ?? 1 } };
      }
      return { success: true };
    } };
    return statement;
  } };
  return { db, calls };
}

function request(headers: Record<string, string> = {}, method = "GET", url = `${proxy}/cors-proxy-session`) {
  return new Request(url, { method, headers: { Origin: app, Referer: `${app}/page`, ...headers } });
}
const strip = (headers: Record<string, string | null>) => {
  const init = new Headers();
  for (const [name, value] of Object.entries(headers)) if (value !== null) init.set(name, value);
  return Object.fromEntries(init);
};

test("referer origins drop credentials, fragments and non-web schemes", () => {
  assert.equal(refererOrigin(null), null);
  assert.equal(refererOrigin("not a URL"), null);
  assert.equal(refererOrigin("file:///x"), null);
  assert.equal(refererOrigin("https://user@kandelo.dev/"), null);
  assert.equal(refererOrigin("https://:pass@kandelo.dev/"), null);
  assert.equal(refererOrigin("https://kandelo.dev/#fragment"), null);
  assert.equal(refererOrigin("https://Kandelo.DEV:443/app"), "https://kandelo.dev");
  assert.equal(refererOrigin("http://kandelo.dev:8080/"), "http://kandelo.dev:8080");
});

test("an approved caller gets a signed credential the worker accepts", async () => {
  const route = createSessionRoute([app, proxy]);
  const { db } = database();
  const response = await route(request(), { DB: db });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("access-control-allow-origin"), app);
  assert.equal(response.headers.get("cache-control"), "no-store");
  assert.equal(response.headers.get("vary"), "Origin, Referer");
  const body = await response.json() as { token: string; expiresAt: number };
  assert.match(body.token, /^v1\.[a-f0-9]{32}\.[0-9]{10}\.[a-f0-9]{64}$/);
  assert.ok(body.expiresAt > Date.now() / 1000 + 29 * 86400);
  const check = new Request(`${proxy}/cors-proxy`, { headers: { "X-Kandelo-Proxy-Session": body.token } });
  assert.equal(await guestBucketKey(database().db, check), body.token.split(".")[1]);
});

test("a trusted address gives every renewal the same budget; without one each browser gets its own", async () => {
  const route = createSessionRoute([app]);
  const subject = async (headers: Record<string, string>) => {
    const response = await route(request(headers), { DB: database().db });
    return (await response.json() as { token: string }).token.split(".")[1];
  };
  const v4 = await subject({ [TRUSTED_IP_HEADER]: "203.0.113.7" });
  assert.equal(await subject({ [TRUSTED_IP_HEADER]: "203.0.113.7" }), v4);
  assert.notEqual(await subject({ [TRUSTED_IP_HEADER]: "203.0.113.8" }), v4);
  // One IPv6 /64 is one budget, as in Playground.
  assert.equal(await subject({ [TRUSTED_IP_HEADER]: "2001:db8:1:2::1" }), await subject({ [TRUSTED_IP_HEADER]: "2001:db8:1:2:ffff::9" }));
  const expected = createHmac("sha256", Buffer.from(secret, "hex")).update("ip:00000000000000000000ffffcb007107").digest("hex").slice(0, 32);
  assert.equal(v4, expected, "the subject is a keyed pseudonym, never the address");
  const { db, calls } = database();
  await route(request({ [TRUSTED_IP_HEADER]: "203.0.113.7" }), { DB: db });
  assert.ok(!calls.some(call => call.sql.includes(ISSUANCE_TABLE)), "address-based credentials skip the issuance cap");
  assert.ok(!JSON.stringify(calls).includes("203.0.113.7"), "the address never reaches the database");
  const a = await subject({}), b = await subject({});
  assert.notEqual(a, b);
});

test("credentials without an address come from a Space-wide issuance bucket", async () => {
  const route = createSessionRoute([app]);
  const { db, calls } = database();
  assert.equal((await route(request(), { DB: db })).status, 200);
  assert.ok(calls.some(call => call.sql.startsWith(`UPDATE ${ISSUANCE_TABLE}`)));
  const empty = await route(request(), { DB: database({ changes: 0 }).db });
  assert.equal(empty.status, 429);
  assert.equal(empty.headers.get("retry-after"), "2");
  for (const changes of [2, "missing"] as const) {
    assert.equal((await route(request(), { DB: database({ changes }).db })).status, 503);
  }
});

test("storage and key failures never return a credential or details", async () => {
  const route = createSessionRoute([app]);
  assert.deepEqual(await (await route(request(), {})).json(), { error: "Proxy session unavailable" });
  for (const behaviour of [{ failOn: "CREATE" }, { failOn: "INSERT" }, { failOn: "SELECT" }, { results: "missing" as const },
    { results: "empty" as const }, { secret: 3 }, { secret: "bad" }, { failOn: `UPDATE ${ISSUANCE_TABLE}` }]) {
    const response = await route(request(), { DB: database(behaviour).db });
    assert.equal(response.status, 503, JSON.stringify(behaviour));
    assert.deepEqual(await response.json(), { error: "Proxy session unavailable" });
  }
  // A malformed trusted address fails closed instead of sharing a budget.
  assert.equal((await route(request({ [TRUSTED_IP_HEADER]: "not-an-ip" }), { DB: database().db })).status, 503);
});

test("Referer and Origin rules protect issuance; preflight and methods match the PHP route", async () => {
  const route = createSessionRoute([app]);
  const status = async (headers: Record<string, string | null>, method = "GET") =>
    (await route(new Request(`${proxy}/cors-proxy-session`, { method, headers: strip({ Origin: app, Referer: `${app}/page`, ...headers }) }), { DB: database().db })).status;
  for (const headers of [{ Referer: null }, { Referer: "not a URL" }, { Referer: "file:///x" },
    { Referer: "https://user@kandelo.dev/" }, { Referer: "https://kandelo.dev/#fragment" },
    { Referer: "https://evil.example/" }, { Origin: "https://evil.example" },
    { Referer: `${proxy}/` }, { Referer: "https://kandelo.dev:444/" }, { Referer: "http://kandelo.dev:80/" }]) {
    assert.equal(await status(headers), 403, JSON.stringify(headers));
  }
  assert.equal(await status({ Referer: null }, "OPTIONS"), 204);
  assert.equal(await status({}, "OPTIONS"), 204);
  assert.equal(await status({ Origin: null }, "OPTIONS"), 403);
  assert.equal(await status({ Referer: `${proxy}/` }, "OPTIONS"), 403);
  const post = await route(request({}, "POST"), { DB: database().db });
  assert.equal(post.status, 405);
  assert.equal(post.headers.get("allow"), "GET, OPTIONS");
  assert.equal(await status({ Origin: null }), 200);
  assert.equal(await status({ Referer: "https://kandelo.dev:443/" }), 200);
  const refused = await route(request({ Origin: "https://evil.example" }), { DB: database().db });
  assert.equal(refused.headers.get("access-control-allow-origin"), null);
});

test("without a compiled allowlist only the route's own origin is approved", async () => {
  const route = createSessionRoute([]);
  const own = await route(request({ Origin: proxy, Referer: `${proxy}/` }), { DB: database().db });
  assert.equal(own.status, 200);
  assert.equal((await route(request(), { DB: database().db })).status, 403);
  const plain = await route(request({ Origin: "http://proxy.example", Referer: "http://proxy.example/" }, "GET", "http://proxy.example/cors-proxy-session"), { DB: database().db });
  assert.equal(plain.status, 200);
});
