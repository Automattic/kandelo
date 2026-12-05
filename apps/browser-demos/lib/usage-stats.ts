/**
 * Anonymous usage counters for a Kandelo deployment.
 *
 * Events and their allowed property values are declared in
 * apps/usage-stats/catalog.json; apps/usage-stats/README.md documents the
 * catalog and the privacy rules. The collector only adds to daily counters,
 * so nothing here may identify a person, a computer or a page load:
 *
 * - no identifier is created, stored or sent;
 * - every property value is a catalogued enum, a bucket label, or an ID
 *   shipped by a built-in image (callers map anything else to "custom");
 * - guest content (commands, paths, URLs, names, file data) never appears.
 *
 * Collection is off unless the deployment was built with a collector URL,
 * and it stays off for visitors who send Global Privacy Control or Do Not
 * Track, or who turn it off in the About dialog.
 */
import catalog from "../../usage-stats/catalog.json";

export const USAGE_STATS_SCHEMA = "kandelo-usage/1";
/** Matches the collector's per-request limits. */
const MAX_EVENTS_PER_BATCH = 64;
const MAX_BODY_BYTES = 16384;
/** Batch nearby events into one request; flush early when the page hides. */
const FLUSH_DELAY_MS = 15000;
/** A page that runs for days must not build an unbounded queue. */
const MAX_QUEUED_EVENTS = 512;
const OPT_OUT_KEY = "kandelo.usageStats.optOut";

type Rule = readonly string[] | string;
interface EventSpec { description: string; props?: Record<string, Rule>; pairs?: readonly (readonly [string, string])[] }
interface Catalog {
  schema: string;
  patterns: Record<string, string>;
  buckets: Record<string, { labels: readonly string[]; bounds: readonly number[] }>;
  events: Record<string, EventSpec>;
}
const CATALOG = catalog as unknown as Catalog;

export type UsageEventName = keyof typeof catalog.events & string;
export type UsageProps = Record<string, string | undefined>;
export interface UsageEvent { name: string; props: Record<string, string> }

export interface UsageStatsTransport {
  /** Best-effort delivery. Must never throw into the app. */
  send(url: string, body: string, unloading: boolean): void;
}

export interface UsageStatsOptions {
  url: string | null;
  transport?: UsageStatsTransport;
  /** Browser privacy signals and the stored opt-out; injectable for tests. */
  privacy?: () => { globalPrivacyControl: boolean; doNotTrack: boolean };
  storage?: Pick<Storage, "getItem" | "setItem" | "removeItem"> | null;
  schedule?: (callback: () => void, ms: number) => unknown;
  cancel?: (handle: unknown) => void;
  /** Development builds report catalog violations loudly. */
  strict?: boolean;
  /**
   * Request body limit; defaults to the collector's. Catalogued events are
   * small enough that a full batch fits, so tests lower it to exercise the
   * split that guards against a future catalog with longer values.
   */
  maxBodyBytes?: number;
}

/** Label of the bucket containing `value` (bounds are exclusive upper edges). */
export function bucket(name: string, value: number): string {
  const spec = CATALOG.buckets[name];
  if (!spec) throw new Error(`Unknown usage-stats bucket ${name}`);
  if (!Number.isFinite(value)) return spec.labels[0];
  const index = spec.bounds.findIndex(bound => value < bound);
  return spec.labels[index === -1 ? spec.labels.length - 1 : index];
}

/** Check one value against a catalog rule, exactly as the collector does. */
export function valueAllowed(rule: Rule, value: string): boolean {
  if (Array.isArray(rule)) return rule.includes(value);
  if (typeof rule !== "string") return false;
  if (rule.startsWith("bucket:")) return CATALOG.buckets[rule.slice(7)]?.labels.includes(value) ?? false;
  if (rule.startsWith("pattern:")) {
    const pattern = CATALOG.patterns[rule.slice(8)];
    return pattern !== undefined && new RegExp(pattern).test(value);
  }
  return false;
}

/**
 * Normalise a caller's event against the catalog. Unknown events and
 * invalid values are dropped here as well as at the collector, so a mistake
 * in app code cannot send content the catalog does not allow.
 */
export function catalogEvent(name: string, props: UsageProps = {}): { event: UsageEvent | null; problems: string[] } {
  const spec = CATALOG.events[name];
  if (!spec) return { event: null, problems: [`unknown event ${name}`] };
  const problems: string[] = [];
  const kept: Record<string, string> = {};
  for (const [prop, value] of Object.entries(props)) {
    if (value === undefined) continue;
    const rule = spec.props?.[prop];
    if (rule === undefined) problems.push(`${name}.${prop} is not catalogued`);
    else if (!valueAllowed(rule, value)) problems.push(`${name}.${prop} rejects ${JSON.stringify(value)}`);
    else kept[prop] = value;
  }
  return { event: { name, props: kept }, problems };
}

const browserTransport: UsageStatsTransport = {
  send(url, body, unloading) {
    try {
      // text/plain keeps this a simple request. Same-origin credentials let a
      // private Spacefast Space admit the request; no cookie of ours exists.
      if (unloading && typeof navigator.sendBeacon === "function" &&
          navigator.sendBeacon(url, new Blob([body], { type: "text/plain;charset=UTF-8" }))) return;
      void fetch(url, {
        method: "POST", body, keepalive: true, credentials: "same-origin",
        headers: { "content-type": "text/plain;charset=UTF-8" },
      }).catch(() => {});
    } catch {
      // Counting is best effort and must never affect the computer.
    }
  },
};

function browserPrivacy() {
  const nav = typeof navigator === "undefined" ? undefined : navigator as Navigator & { globalPrivacyControl?: boolean };
  return { globalPrivacyControl: nav?.globalPrivacyControl === true, doNotTrack: nav?.doNotTrack === "1" };
}

function browserStorage(): UsageStatsOptions["storage"] {
  try { return typeof localStorage === "undefined" ? null : localStorage; } catch { return null; }
}

export class UsageStats {
  private readonly url: string | null;
  private readonly transport: UsageStatsTransport;
  private readonly privacy: () => { globalPrivacyControl: boolean; doNotTrack: boolean };
  private readonly storage: UsageStatsOptions["storage"];
  private readonly schedule: (callback: () => void, ms: number) => unknown;
  private readonly cancel: (handle: unknown) => void;
  private readonly strict: boolean;
  private readonly maxBodyBytes: number;
  private queue: UsageEvent[] = [];
  private timer: unknown = null;
  private readonly seen = new Set<string>();
  private readonly listeners = new Set<() => void>();
  private readonly unloadReporters: (() => void)[] = [];
  private discarded = false;
  /** The visitor's choice on this page, which holds even if storage refuses it. */
  private optOutChoice: boolean | null = null;

  constructor(options: UsageStatsOptions) {
    this.url = options.url;
    this.transport = options.transport ?? browserTransport;
    this.privacy = options.privacy ?? browserPrivacy;
    this.storage = options.storage === undefined ? browserStorage() : options.storage;
    this.schedule = options.schedule ?? ((callback, ms) => setTimeout(callback, ms));
    this.cancel = options.cancel ?? (handle => clearTimeout(handle as ReturnType<typeof setTimeout>));
    this.strict = options.strict ?? false;
    this.maxBodyBytes = options.maxBodyBytes ?? MAX_BODY_BYTES;
  }

  /** The deployment collects counts at all. */
  get configured(): boolean { return this.url !== null; }

  /** Why counting is off for this visitor, or null when it is on. */
  get disabledReason(): "not-configured" | "global-privacy-control" | "do-not-track" | "opted-out" | "discarded" | null {
    if (!this.configured) return "not-configured";
    if (this.discarded) return "discarded";
    const signals = this.privacy();
    if (signals.globalPrivacyControl) return "global-privacy-control";
    if (signals.doNotTrack) return "do-not-track";
    if (this.optedOut) return "opted-out";
    return null;
  }

  get enabled(): boolean { return this.disabledReason === null; }

  get optedOut(): boolean {
    if (this.optOutChoice !== null) return this.optOutChoice;
    try { return this.storage?.getItem(OPT_OUT_KEY) === "1"; } catch { return false; }
  }

  /** The visitor's own choice; stored only on their device, never sent. */
  setOptedOut(optedOut: boolean): void {
    this.optOutChoice = optedOut;
    try {
      if (optedOut) this.storage?.setItem(OPT_OUT_KEY, "1");
      else this.storage?.removeItem(OPT_OUT_KEY);
    } catch {
      // A private window may refuse storage; the choice then lasts this page.
    }
    if (optedOut) this.drop();
    for (const listener of this.listeners) listener();
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** Count one occurrence. */
  count(name: UsageEventName, props: UsageProps = {}): void {
    if (!this.enabled) return;
    const { event, problems } = catalogEvent(name, props);
    if (problems.length && this.strict) console.warn(`[usage-stats] ${problems.join("; ")}`);
    if (!event) return;
    if (this.queue.length >= MAX_QUEUED_EVENTS) return;
    this.queue.push(event);
    if (this.queue.length >= MAX_EVENTS_PER_BATCH) this.flush(false);
    else if (this.timer === null) this.timer = this.schedule(() => { this.timer = null; this.flush(false); }, FLUSH_DELAY_MS);
  }

  /**
   * Count at most once per page load for this key. The key lives only in
   * memory: it deduplicates within a page, never across visits.
   */
  once(key: string, name: UsageEventName, props: UsageProps = {}): void {
    if (this.seen.has(key)) return;
    this.seen.add(key);
    this.count(name, props);
  }

  /** Run `report` just before the page is hidden or unloaded, then flush. */
  onUnload(report: () => void): void {
    this.unloadReporters.push(report);
  }

  /** The page is hiding or unloading: final reports, then send everything. */
  unload(): void {
    for (const report of this.unloadReporters) {
      try { report(); } catch { /* A report must not block the others. */ }
    }
    this.flush(true);
  }

  /**
   * Forget queued events and count nothing more on this page. Used when the
   * page is about to replace itself, so its successor is the load counted.
   */
  discard(): void {
    this.discarded = true;
    this.drop();
  }

  /** Send queued events. `unloading` prefers sendBeacon, which survives pagehide. */
  flush(unloading: boolean): void {
    if (this.timer !== null) { this.cancel(this.timer); this.timer = null; }
    if (!this.enabled || this.url === null) { this.drop(); return; }
    while (this.queue.length) {
      let take = Math.min(this.queue.length, MAX_EVENTS_PER_BATCH);
      let body = this.body(this.queue.slice(0, take));
      while (body.length > this.maxBodyBytes && take > 1) {
        take = Math.max(1, Math.floor(take / 2));
        body = this.body(this.queue.slice(0, take));
      }
      this.queue.splice(0, take);
      if (body.length <= this.maxBodyBytes) this.transport.send(this.url, body, unloading);
    }
  }

  private body(events: UsageEvent[]): string {
    return JSON.stringify({ schema: USAGE_STATS_SCHEMA, events });
  }

  private drop(): void {
    this.queue = [];
    if (this.timer !== null) { this.cancel(this.timer); this.timer = null; }
  }
}

/** The collector URL baked into this build, or null when collection is off. */
export function configuredUsageStatsUrl(): string | null {
  const configured = viteEnv(() => import.meta.env.VITE_KANDELO_USAGE_STATS_URL as string | undefined);
  return configured ? new URL(configured, location.href).href : null;
}

/**
 * Vite replaces `import.meta.env.*` at build time. Elsewhere (unit tests run
 * app modules directly) it is undefined, and counting must still never throw.
 */
export function viteEnv<T>(read: () => T): T | undefined {
  try { return read(); } catch { return undefined; }
}

let shared: UsageStats | null = null;

/** Replace the page's counter in unit tests, which have no Vite environment. */
export function setUsageStatsForTesting(stats: UsageStats | null): void {
  shared = stats;
}

/** The page's single counter. Flushes when the page is hidden or unloaded. */
export function usageStats(): UsageStats {
  if (shared) return shared;
  shared = new UsageStats({ url: configuredUsageStatsUrl(), strict: viteEnv(() => import.meta.env.DEV) === true });
  const stats = shared;
  if (stats.configured && typeof addEventListener === "function") {
    addEventListener("pagehide", () => stats.unload());
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "hidden") stats.unload();
    });
  }
  return stats;
}
