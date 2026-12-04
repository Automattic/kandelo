/**
 * Kandelo anonymous usage-stats collector for Spacefast, as a JavaScript
 * Function at /usage-stats. Spacefast retired PHP Functions in November
 * 2026, so collect.php serves WP Cloud and other PHP hosts while this file
 * serves Spacefast. Both validate against the same catalog and write the
 * same tables, so the README's queries work on either; the database suite
 * runs one batch through both and compares the stored counters.
 *
 * What differs is rate limiting. A Spacefast Function sees no visitor
 * address and no verified identity (checked live on 2026-12-03: the request
 * carries only edge geography, and ctx.props is empty), so there is nothing
 * per-visitor to key on. One bucket per Space bounds how fast counters can
 * grow; a flood can pause counting for everyone until it refills, but cannot
 * affect the app or reveal anything about visitors.
 */
import catalogJson from "./catalog.json" with { type: "json" };

export const SCHEMA = "kandelo-usage/1";
export const MAX_BODY_BYTES = 16384;
export const MAX_EVENTS = 64;
export const MAX_PROPS = 12;
/** Space-wide: a few hundred page loads a minute before counting pauses. */
export const RATE_CAPACITY = 600;
export const RATE_REFILL_PER_SECOND = 10;
/** The single rate-limit row; the table is shared with the PHP collector's schema. */
const RATE_KEY = "space".padEnd(64, "-");
/** Spacefast's database broker limits one operation to 64 KiB with framing. */
const ROWS_PER_INSERT = 100;

type Rule = string | string[];
interface Catalog {
  schema: string;
  patterns: Record<string, string>;
  buckets: Record<string, { labels: string[] }>;
  events: Record<string, { props?: Record<string, Rule>; pairs?: [string, string][] }>;
}
export interface Database {
  prepare(sql: string): {
    bind(...values: (string | number)[]): { all(): Promise<QueryResult> };
    all(): Promise<QueryResult>;
  };
}
export interface QueryResult { success?: boolean; results?: Record<string, unknown>[] }
export interface Bump { name: string; value: string; count: number }

const own = (object: object, key: string) => Object.prototype.hasOwnProperty.call(object, key);
const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const bytes = (value: string) => new TextEncoder().encode(value).length;

export function valueAllowed(catalog: Catalog, rule: Rule | undefined, value: string): boolean {
  // The counter table stores at most 128 ASCII characters per value.
  if (value === "" || bytes(value) > 128) return false;
  if (Array.isArray(rule)) return rule.includes(value);
  if (typeof rule !== "string") return false;
  if (rule.startsWith("bucket:")) {
    const name = rule.slice(7);
    return own(catalog.buckets, name) && catalog.buckets[name]!.labels.includes(value);
  }
  if (rule.startsWith("pattern:")) {
    const name = rule.slice(8);
    // Without the m flag, $ matches only at the end, like PHP's /D modifier.
    return own(catalog.patterns, name) && new RegExp(catalog.patterns[name]!).test(value);
  }
  return false;
}

/**
 * Validate each event against the catalog and reduce it to counter bumps,
 * exactly as collect.php does: unknown events are dropped, and an invalid
 * property is dropped while its event still counts.
 */
export function collectBumps(catalog: Catalog, events: unknown[]): Bump[] {
  const bumps = new Map<string, Bump>();
  const add = (name: string, value: string) => {
    const key = `${name}\0${value}`;
    const bump = bumps.get(key);
    if (bump) bump.count++;
    else bumps.set(key, { name, value, count: 1 });
  };
  for (const event of events.slice(0, MAX_EVENTS)) {
    if (!isObject(event) || typeof event.name !== "string") continue;
    const name = event.name;
    if (!own(catalog.events, name)) continue;
    const spec = catalog.events[name]!;
    add(name, "");
    const props = isObject(event.props) || Array.isArray(event.props) ? event.props : {};
    const valid: Record<string, string> = {};
    let checked = 0;
    for (const [prop, value] of Object.entries(props)) {
      if (++checked > MAX_PROPS) break;
      // PHP sees a JSON list's keys as integers, which are never property names.
      if (Array.isArray(props) || typeof value !== "string") continue;
      const rules = spec.props ?? {};
      if (!own(rules, prop) || !valueAllowed(catalog, rules[prop], value)) continue;
      valid[prop] = value;
      add(`${name}:${prop}`, value);
    }
    for (const [first, second] of spec.pairs ?? []) {
      if (own(valid, first) && own(valid, second)) add(`${name}:${first}+${second}`, `${valid[first]}|${valid[second]}`);
    }
  }
  return [...bumps.values()];
}

/** The request's Origin (or Referer) must name the host it was sent to. */
export function isSameOrigin(request: Request): boolean {
  const host = (request.headers.get("host") ?? new URL(request.url).host).toLowerCase();
  if (!/^[a-z0-9.-]+(:\d{1,5})?$/.test(host)) return false;
  let seen = false;
  for (const header of ["origin", "referer"]) {
    const value = request.headers.get(header);
    if (!value) continue;
    seen = true;
    let url: URL;
    try { url = new URL(value); } catch { return false; }
    if (url.protocol !== "http:" && url.protocol !== "https:") return false;
    if (url.host.toLowerCase() !== host) return false;
  }
  return seen;
}

async function readBody(request: Request): Promise<string | null> {
  const reader = request.body?.getReader();
  if (!reader) return "";
  const chunks: Uint8Array[] = [];
  let size = 0;
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      size += value.length;
      if (size > MAX_BODY_BYTES) { await reader.cancel(); return null; }
      chunks.push(value);
    }
  } finally { reader.releaseLock(); }
  const out = new Uint8Array(size);
  let offset = 0;
  for (const chunk of chunks) { out.set(chunk, offset); offset += chunk.length; }
  return new TextDecoder().decode(out);
}

async function query(db: Database, sql: string, ...values: (string | number)[]): Promise<Record<string, unknown>[]> {
  const prepared = db.prepare(sql);
  const result = await (values.length ? prepared.bind(...values) : prepared).all();
  if (result.success === false) throw new Error("Usage-stats database query failed");
  return result.results ?? [];
}

let ready: WeakMap<Database, Promise<void>> = new WeakMap();
/** Tests reset this between disposable databases. */
export function resetForTesting() { ready = new WeakMap(); }

function ensureTables(db: Database): Promise<void> {
  let promise = ready.get(db);
  if (!promise) {
    promise = (async () => {
      await query(db, `CREATE TABLE IF NOT EXISTS kandelo_usage_daily (
        day DATE NOT NULL,
        name VARCHAR(96) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
        value VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
        count BIGINT UNSIGNED NOT NULL DEFAULT 0,
        PRIMARY KEY (day, name, value),
        INDEX (name, day)
      )`);
      await query(db, `CREATE TABLE IF NOT EXISTS kandelo_usage_rate (
        rate_key CHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL PRIMARY KEY,
        tokens INT NOT NULL,
        updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
        INDEX (updated_at)
      )`);
    })();
    // A failed initialization must be retried by the next request.
    promise.catch(() => ready.delete(db));
    ready.set(db, promise);
  }
  return promise;
}

async function takeToken(db: Database): Promise<boolean> {
  // The same refill rule as collect.php, on one Space-wide row.
  await query(db,
    `INSERT INTO kandelo_usage_rate (rate_key, tokens, updated_at) VALUES (?, ?, UTC_TIMESTAMP())
      ON DUPLICATE KEY UPDATE
        tokens = GREATEST(-1, LEAST(?, tokens + ? * GREATEST(0, TIMESTAMPDIFF(SECOND, updated_at, UTC_TIMESTAMP()))) - 1),
        updated_at = UTC_TIMESTAMP()`,
    RATE_KEY, RATE_CAPACITY - 1, RATE_CAPACITY, RATE_REFILL_PER_SECOND);
  const rows = await query(db, "SELECT tokens FROM kandelo_usage_rate WHERE rate_key = ?", RATE_KEY);
  return rows.length > 0 && Number(rows[0]!.tokens) >= 0;
}

async function storeBumps(db: Database, bumps: Bump[]): Promise<void> {
  for (let start = 0; start < bumps.length; start += ROWS_PER_INSERT) {
    const rows = bumps.slice(start, start + ROWS_PER_INSERT);
    await query(db,
      `INSERT INTO kandelo_usage_daily (day, name, value, count) VALUES ${rows.map(() => "(UTC_DATE(), ?, ?, ?)").join(", ")}
        ON DUPLICATE KEY UPDATE count = count + VALUES(count)`,
      ...rows.flatMap(bump => [bump.name, bump.value, bump.count]));
  }
}

const respond = (status: number, extra: Record<string, string> = {}) =>
  new Response(null, { status, headers: { "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff", ...extra } });

export function createCollector(catalog: Catalog) {
  return async (request: Request, db: Database | undefined): Promise<Response> => {
    if (request.method !== "POST") return respond(405, { Allow: "POST" });
    // Same-origin only, so other sites cannot write counters through visitors' browsers.
    if (!isSameOrigin(request)) return respond(403);
    if (catalog.schema !== SCHEMA) {
      console.error("Kandelo usage stats: catalog is missing or invalid");
      return respond(503);
    }
    if (Number(request.headers.get("content-length") ?? 0) > MAX_BODY_BYTES) return respond(413);
    const body = await readBody(request);
    if (body === null) return respond(413);
    let payload: unknown;
    try { payload = JSON.parse(body); } catch { return respond(400); }
    if (!isObject(payload) || payload.schema !== SCHEMA || !Array.isArray(payload.events)) return respond(400);
    const bumps = collectBumps(catalog, payload.events);
    if (!db) return respond(503);
    try {
      await ensureTables(db);
      if (!await takeToken(db)) return respond(429, { "Retry-After": "1" });
      await storeBumps(db, bumps);
      return respond(204);
    } catch (error) {
      // Never disclose SQL or its parameters.
      console.error("Kandelo usage stats failed", error instanceof Error ? error.name : "Unknown error");
      return respond(503);
    }
  };
}

const collect = createCollector(catalogJson as Catalog);

/** Spacefast file-router entry at /usage-stats. */
export default function usageStatsRoute(request: Request, context: { env: { DB?: Database } }): Promise<Response> {
  return collect(request, context.env.DB);
}
