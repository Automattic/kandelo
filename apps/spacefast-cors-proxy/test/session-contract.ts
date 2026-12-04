/** The session route's SQL against real MariaDB, through the D1-shaped interface. */
import assert from "node:assert/strict";
import { test } from "node:test";
import { mysql } from "../../signalling/spacefast/test/mysql.ts";
import { guestBucketKey, SESSION_KEY_TABLE } from "../src/guest-session.ts";
import { createDatabaseRateLimit, BUCKET_TABLE } from "../src/rate-limit.ts";
import { createSessionRoute, ISSUANCE_CAPACITY, ISSUANCE_TABLE, TRUSTED_IP_HEADER } from "../src/session.ts";

const app = "https://kandelo.dev";
const proxy = "https://proxy.example";

test("issued credentials hold budgets in real SQL; issuance and key bootstrap are atomic", { timeout: 60000 }, async t => {
  const sql = await mysql(); t.after(() => sql.close());
  const route = createSessionRoute([app]);
  const issue = async (headers: Record<string, string> = {}) => {
    const response = await route(new Request(`${proxy}/cors-proxy-session`, { headers: { Origin: app, Referer: `${app}/`, ...headers } }), { DB: sql.db });
    return { status: response.status, token: response.status === 200 ? (await response.json() as { token: string }).token : "" };
  };
  const proxied = (token: string) => new Request(`${proxy}/cors-proxy`, { headers: { "X-Kandelo-Proxy-Session": token } });

  await t.test("concurrent first requests agree on one signing key", async () => {
    const tokens = await Promise.all(Array.from({ length: 8 }, () => issue({ [TRUSTED_IP_HEADER]: "198.51.100.4" })));
    assert.deepEqual(new Set(tokens.map(r => r.status)), new Set([200]));
    assert.equal((await sql.query(`SELECT COUNT(*) AS n FROM ${SESSION_KEY_TABLE}`)).results[0]!.n, "1");
    const subjects = new Set(await Promise.all(tokens.map(async r => await guestBucketKey(sql.db, proxied(r.token)))));
    assert.equal(subjects.size, 1, "one address is one budget across renewals");
  });

  await t.test("a renewed credential keeps its budget and concurrent consumers are counted exactly", async () => {
    const first = await issue({ [TRUSTED_IP_HEADER]: "198.51.100.5" });
    const limit = createDatabaseRateLimit(sql.db);
    assert.equal(await limit(proxied(first.token)), undefined);
    const key = await guestBucketKey(sql.db, proxied(first.token)) as string;
    const renewed = await issue({ [TRUSTED_IP_HEADER]: "198.51.100.5" });
    await sql.query(`UPDATE ${BUCKET_TABLE} SET tokens = 5, updated_at = DATE_ADD(NOW(), INTERVAL 10 SECOND) WHERE client_key = ?`, [key]);
    const results = await Promise.all(Array.from({ length: 12 }, () => createDatabaseRateLimit(sql.db)(proxied(renewed.token))));
    assert.equal(results.filter(r => r === undefined).length, 5);
    assert.equal(results.filter(r => r?.status === 429).length, 7);
  });

  await t.test("without an address, the issuance bucket admits exactly its capacity", async () => {
    await sql.query(`DROP TABLE IF EXISTS ${ISSUANCE_TABLE}`);
    const results = await Promise.all(Array.from({ length: ISSUANCE_CAPACITY + 10 }, () => issue()));
    assert.equal(results.filter(r => r.status === 200).length, ISSUANCE_CAPACITY);
    assert.equal(results.filter(r => r.status === 429).length, 10);
    const subjects = new Set(await Promise.all(results.filter(r => r.status === 200).map(r => guestBucketKey(sql.db, proxied(r.token)))));
    assert.equal(subjects.size, ISSUANCE_CAPACITY, "each browser has its own budget");
    await sql.query(`UPDATE ${ISSUANCE_TABLE} SET updated_at = DATE_SUB(NOW(), INTERVAL 10 SECOND)`);
    assert.equal((await issue()).status, 200, "issuance refills over time");
  });
});
