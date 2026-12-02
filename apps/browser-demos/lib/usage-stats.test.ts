import assert from "node:assert/strict";
import test from "node:test";
import { bucket, catalogEvent, UsageStats, valueAllowed, USAGE_STATS_SCHEMA, type UsageStatsOptions } from "./usage-stats.ts";

function harness(overrides: Partial<UsageStatsOptions> = {}) {
  const sent: { url: string; body: { schema: string; events: { name: string; props: Record<string, string> }[] }; unloading: boolean }[] = [];
  const timers: (() => void)[] = [];
  const storage = new Map<string, string>();
  const privacy = { globalPrivacyControl: false, doNotTrack: false };
  const stats = new UsageStats({
    url: "https://kandelo.test/usage-stats",
    transport: { send: (url, body, unloading) => { sent.push({ url, body: JSON.parse(body), unloading }); } },
    privacy: () => privacy,
    storage: { getItem: key => storage.get(key) ?? null, setItem: (key, value) => { storage.set(key, value); }, removeItem: key => { storage.delete(key); } },
    schedule: callback => { timers.push(callback); return timers.length; },
    cancel: () => {},
    ...overrides,
  });
  return { stats, sent, timers, storage, privacy };
}

test("buckets use exclusive upper bounds and saturate", () => {
  assert.equal(bucket("count", 0), "0");
  assert.equal(bucket("count", 1), "1");
  assert.equal(bucket("count", 5), "2-5");
  assert.equal(bucket("count", 6), "6-20");
  assert.equal(bucket("count", 1e9), "21+");
  assert.equal(bucket("duration", 999), "<1s");
  assert.equal(bucket("duration", 1000), "1-5s");
  assert.equal(bucket("age", 86_399_999), "same-day");
  assert.equal(bucket("bytes", Number.NaN), "<1MB");
  assert.throws(() => bucket("nope", 1), /Unknown usage-stats bucket/);
});

test("catalog values are closed: unknown events, properties and values never leave the page", () => {
  assert.equal(valueAllowed("pattern:id", "browser-main-shell"), true);
  assert.equal(valueAllowed("pattern:id", "https://example.com/image.vfs?token=x"), false);
  assert.equal(valueAllowed("pattern:referrer", "news.ycombinator.com"), true);
  assert.equal(valueAllowed("pattern:referrer", `${"a".repeat(120)}.example.com`), false);
  assert.equal(valueAllowed("bucket:count", "2-5"), true);
  assert.equal(valueAllowed("bucket:nope", "2-5"), false);
  assert.equal(valueAllowed(["a"], "b"), false);

  assert.deepEqual(catalogEvent("not.catalogued"), { event: null, problems: ["unknown event not.catalogued"] });
  const { event, problems } = catalogEvent("computer.created", {
    source: "library", template: "My Secret Project", retention: undefined, path: "/home/me",
  });
  assert.deepEqual(event, { name: "computer.created", props: { source: "library" } });
  assert.equal(problems.length, 2);
});

test("events batch into one request and once() deduplicates within the page", () => {
  const { stats, sent, timers } = harness();
  stats.count("terminal.created", { via: "dock" });
  stats.once("visit", "visit", { entry: "direct" });
  stats.once("visit", "visit", { entry: "computer" });
  assert.equal(sent.length, 0, "nothing is sent until the batch timer fires");
  assert.equal(timers.length, 1, "one timer per batch");
  timers[0]!();
  assert.equal(sent.length, 1);
  assert.equal(sent[0]!.url, "https://kandelo.test/usage-stats");
  assert.equal(sent[0]!.unloading, false);
  assert.deepEqual(sent[0]!.body, { schema: USAGE_STATS_SCHEMA, events: [
    { name: "terminal.created", props: { via: "dock" } },
    { name: "visit", props: { entry: "direct" } },
  ] });
});

test("full batches flush at once and large batches split under the body limit", () => {
  const { stats, sent } = harness();
  for (let i = 0; i < 64; i++) stats.count("preview.navigated");
  assert.equal(sent.length, 1, "the 64th event flushes the batch");
  assert.equal(sent[0]!.body.events.length, 64);

  const big = harness();
  const host = `${"a".repeat(60)}.${"b".repeat(56)}.example`;
  const build = "f".repeat(40);
  for (let i = 0; i < 63; i++) big.stats.count("visit", { referrer: host, build, entry: "descriptor_link", script: "no", engine: "blink", device: "desktop" });
  big.stats.flush(false);
  assert.ok(big.sent.length > 1, "a body over 16 KiB is split");
  for (const request of big.sent) assert.ok(JSON.stringify(request.body).length <= 16384);
  assert.equal(big.sent.reduce((total, request) => total + request.body.events.length, 0), 63);
});

test("unload runs final reports, then sends with the unloading transport", () => {
  const { stats, sent } = harness();
  stats.onUnload(() => stats.once("page.end", "page.end", { visible: "<1m" }));
  stats.onUnload(() => { throw new Error("one report fails"); });
  stats.unload();
  stats.unload();
  assert.equal(sent.length, 1);
  assert.equal(sent[0]!.unloading, true);
  assert.deepEqual(sent[0]!.body.events, [{ name: "page.end", props: { visible: "<1m" } }]);
});

test("nothing is counted without a collector, with privacy signals, after opting out, or after discard", () => {
  const none = harness({ url: null });
  none.stats.count("terminal.created");
  none.stats.flush(false);
  assert.equal(none.sent.length, 0);
  assert.equal(none.stats.disabledReason, "not-configured");

  for (const signal of ["globalPrivacyControl", "doNotTrack"] as const) {
    const h = harness();
    h.privacy[signal] = true;
    h.stats.count("terminal.created");
    h.stats.flush(false);
    assert.equal(h.sent.length, 0, signal);
    assert.equal(h.stats.enabled, false);
  }

  const optOut = harness();
  let notified = 0;
  optOut.stats.subscribe(() => notified++);
  optOut.stats.count("terminal.created");
  optOut.stats.setOptedOut(true);
  assert.equal(optOut.storage.get("kandelo.usageStats.optOut"), "1");
  optOut.stats.count("terminal.created");
  optOut.stats.flush(false);
  assert.equal(optOut.sent.length, 0, "opting out also drops what was queued");
  assert.equal(optOut.stats.disabledReason, "opted-out");
  optOut.stats.setOptedOut(false);
  assert.equal(optOut.storage.has("kandelo.usageStats.optOut"), false);
  assert.equal(optOut.stats.enabled, true);
  assert.equal(notified, 2);

  const replaced = harness();
  replaced.stats.count("terminal.created");
  replaced.stats.discard();
  replaced.stats.onUnload(() => replaced.stats.count("page.end"));
  replaced.stats.unload();
  assert.equal(replaced.sent.length, 0, "a page replaced for isolation counts nothing");
});

test("an unavailable storage still lets a visitor opt out for this page", () => {
  const { stats } = harness({ storage: { getItem() { throw new Error("denied"); }, setItem() { throw new Error("denied"); }, removeItem() {} } });
  assert.equal(stats.optedOut, false);
  stats.setOptedOut(true);
  assert.equal(stats.enabled, false, "the choice holds for this page even though it cannot be stored");
});
