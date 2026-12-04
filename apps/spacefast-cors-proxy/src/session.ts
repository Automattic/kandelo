import { SESSION_KEY_TABLE } from "./guest-session.ts";
import { clientBucketKey, type ProxyDatabase } from "./rate-limit.ts";

/**
 * The /cors-proxy-session route as a JavaScript Function. Spacefast removed
 * PHP Functions in November 2026, taking sf_auth()'s verified identity with
 * them, so this route issues the same signed quota credential from what a
 * Function can see:
 *
 * - Spacefast's Function host fills `cf-connecting-ip` from trusted origin
 *   context and strips any value a visitor sends (forged values did not
 *   arrive in a live check on 2026-12-03). When it is present, the
 *   credential's subject is derived from the address, so every credential
 *   for one IPv4 address or IPv6 /64 shares a budget, as in Playground.
 * - Production does not supply that address yet (Spacefast SF-1366). Until
 *   it does, each browser gets a random subject. Clearing browser storage
 *   yields a fresh budget, as a fresh Spacefast guest identity did before, so
 *   new credentials come from one Space-wide issuance bucket that bounds how
 *   fast anyone can mint them.
 *
 * The worker's verification in guest-session.ts is unchanged.
 */
export const TRUSTED_IP_HEADER = "cf-connecting-ip";
export const ISSUANCE_TABLE = "kandelo_cors_proxy_session_issuance_v1";
export const ISSUANCE_CAPACITY = 60;
export const ISSUANCE_REFILL_PER_MINUTE = 30;
const LIFETIME_SECONDS = 30 * 86400;

export interface SessionEnvironment { DB?: ProxyDatabase }
interface QueryResult { success?: boolean; results?: Record<string, unknown>[]; meta?: { changes?: number } }

/** The origin of an HTTP(S) Referer, or null when it has another scheme, credentials or a fragment. */
export function refererOrigin(value: string | null): string | null {
  if (value === null) return null;
  let url: URL;
  try { url = new URL(value); } catch { return null; }
  if ((url.protocol !== "https:" && url.protocol !== "http:") || url.username || url.password || value.includes("#")) return null;
  return url.origin;
}

const hex = (bytes: ArrayBuffer | Uint8Array) => [...new Uint8Array(bytes)].map(n => n.toString(16).padStart(2, "0")).join("");
const unhex = (value: string) => Uint8Array.from(value.match(/../g)!, pair => parseInt(pair, 16));

async function hmac(secret: string, data: string): Promise<string> {
  const key = await crypto.subtle.importKey("raw", unhex(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return hex(await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(data)));
}

export function createSessionRoute(approvedOrigins: readonly string[]) {
  return async (request: Request, env: SessionEnvironment): Promise<Response> => {
    const self = new URL(request.url).origin;
    const approved = approvedOrigins.length ? approvedOrigins : [self];
    const origin = request.headers.get("origin");
    const referer = request.headers.get("referer");
    const headers = new Headers({
      "Cache-Control": "no-store", "Cross-Origin-Resource-Policy": "cross-origin", "Vary": "Origin, Referer",
    });
    if (origin !== null && approved.includes(origin)) {
      headers.set("Access-Control-Allow-Origin", origin);
      headers.set("Access-Control-Allow-Methods", "GET, OPTIONS");
    }
    const json = (value: unknown, status: number) => {
      headers.set("Content-Type", "application/json");
      return new Response(JSON.stringify(value), { status, headers });
    };
    const fromReferer = refererOrigin(referer);
    const admitted = (origin === null || approved.includes(origin)) && (request.method === "OPTIONS"
      ? origin !== null && (referer === null || fromReferer === origin)
      : fromReferer !== null && approved.includes(fromReferer) && (origin === null || origin === fromReferer));
    if (!admitted) return json({ error: "Forbidden: unapproved Referer origin" }, 403);
    if (request.method === "OPTIONS") return new Response(null, { status: 204, headers });
    if (request.method !== "GET") {
      headers.set("Allow", "GET, OPTIONS");
      return json({ error: "Method Not Allowed" }, 405);
    }
    try {
      const db = env.DB;
      if (!db) throw new Error("Proxy session database unavailable");
      const query = async (sql: string, ...values: (string | number)[]): Promise<QueryResult> => {
        const prepared = db.prepare(sql);
        const result = await (values.length ? prepared.bind(...values) : prepared).all();
        if (result.success === false) throw new Error("Proxy session query failed");
        return result;
      };
      await query(`CREATE TABLE IF NOT EXISTS ${SESSION_KEY_TABLE} (id INT PRIMARY KEY, secret CHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL)`);
      await query(`INSERT IGNORE INTO ${SESSION_KEY_TABLE} (id, secret) VALUES (1, ?)`, hex(crypto.getRandomValues(new Uint8Array(32))));
      const secret = (await query(`SELECT secret FROM ${SESSION_KEY_TABLE} WHERE id = 1`)).results?.[0]?.secret;
      if (typeof secret !== "string" || !/^[a-f0-9]{64}$/.test(secret)) throw new Error("Proxy session key unavailable");

      let subject: string;
      const ip = request.headers.get(TRUSTED_IP_HEADER);
      if (ip !== null) {
        // A fixed-size pseudonym keeps the address out of the browser protocol
        // and the budget table. Reissuing a credential preserves its budget.
        subject = (await hmac(secret, "ip:" + clientBucketKey(ip))).slice(0, 32);
      } else {
        await query(`CREATE TABLE IF NOT EXISTS ${ISSUANCE_TABLE} (id TINYINT PRIMARY KEY, tokens INT NOT NULL, updated_at DATETIME NOT NULL)`);
        await query(`INSERT IGNORE INTO ${ISSUANCE_TABLE} (id, tokens, updated_at) VALUES (1, ?, NOW())`, ISSUANCE_CAPACITY);
        // The same whole-token refill as the proxy budget: the conditional
        // UPDATE both consumes and reports exactly one token.
        const available = `LEAST(${ISSUANCE_CAPACITY}, tokens + FLOOR(${ISSUANCE_REFILL_PER_MINUTE} * GREATEST(0, TIMESTAMPDIFF(SECOND, updated_at, NOW())) / 60))`;
        const taken = await query(`UPDATE ${ISSUANCE_TABLE} SET tokens = ${available} - 1, updated_at = GREATEST(updated_at, NOW()) WHERE id = 1 AND ${available} >= 1`);
        const changes = taken.meta?.changes;
        if (changes !== 0 && changes !== 1) throw new Error("Invalid proxy session issuance result");
        if (changes === 0) {
          headers.set("Retry-After", "2");
          return json({ error: "Too many new proxy sessions; try again shortly" }, 429);
        }
        subject = hex(crypto.getRandomValues(new Uint8Array(16)));
      }
      const expires = Math.floor(Date.now() / 1000) + LIFETIME_SECONDS;
      const unsigned = `v1.${subject}.${expires}`;
      const signature = await hmac(secret, `kandelo-cors-proxy\n${self}\n${unsigned}`);
      return json({ token: `${unsigned}.${signature}`, expiresAt: expires }, 200);
    } catch {
      // Never disclose SQL, addresses or signing material.
      return json({ error: "Proxy session unavailable" }, 503);
    }
  };
}
