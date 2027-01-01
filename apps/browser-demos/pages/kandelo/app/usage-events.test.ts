import assert from "node:assert/strict";
import test from "node:test";
import { catalogEvent, setUsageStatsForTesting, UsageStats } from "../../../lib/usage-stats.ts";
import {
  builtInIdOrCustom, classifyEntry, customImageLocation, deviceOf, engineOf, failedStage, joinFailure,
  noteBootImage, noteBootStage, noteComputerCreated, noteComputerOpened, offerFiles, recordActivityLaunched,
  REFERRER_SITES, referrerSource, templateValue, trackBoots, trackNetworkSession,
} from "./usage-events.ts";
import type { ActiveComputer, ComputerProgress } from "../../../../../web-libs/kandelo-session/src/kernel-host.ts";
import type { SessionState } from "../../../lib/network-session.ts";
import type { ExchangeSession } from "../../../../../web-libs/kandelo-session/src/exchange-session.ts";

/** Route every count into a list. */
function recording() {
  const events: { name: string; props: Record<string, string> }[] = [];
  const stats = new UsageStats({
    url: "https://kandelo.test/usage-stats",
    transport: { send: (_url, body) => { events.push(...JSON.parse(body).events); } },
    privacy: () => ({ globalPrivacyControl: false, doNotTrack: false }),
    storage: null,
    schedule: () => 0,
    cancel: () => {},
  });
  setUsageStatsForTesting(stats);
  return { events: () => { stats.flush(false); return events; } };
}

test("page entries come from the parsed address", () => {
  const facts = { computer: false, vfsImage: false, descriptorLink: false, descriptorScript: false, invitation: "none" as const };
  assert.equal(classifyEntry(facts), "direct");
  assert.equal(classifyEntry({ ...facts, vfsImage: true }), "vfs_link");
  assert.equal(classifyEntry({ ...facts, computer: true }), "computer");
  assert.equal(classifyEntry({ ...facts, vfsImage: true, descriptorLink: true }), "descriptor_link");
  assert.equal(classifyEntry({ ...facts, descriptorLink: true, invitation: "network" }), "network_invite");
  assert.equal(classifyEntry({ ...facts, invitation: "activity" }), "activity_invite");
});

test("browser engine and device classes", () => {
  const chrome = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
  const safari = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
  const iosChrome = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0 Mobile/15E148 Safari/604.1";
  const firefox = "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0";
  assert.equal(engineOf(chrome), "blink");
  assert.equal(engineOf(safari), "webkit");
  assert.equal(engineOf(iosChrome), "webkit");
  assert.equal(engineOf(firefox), "gecko");
  assert.equal(engineOf("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/131.0 Safari/537.36"), "blink");
  assert.equal(engineOf("curl/8.0"), "other");
  assert.equal(deviceOf(iosChrome, 5), "mobile");
  assert.equal(deviceOf(safari, 5), "mobile", "iPadOS identifies as a Mac with touch");
  assert.equal(deviceOf(safari, 0), "desktop");
});

test("referrers reduce to a named site or other, never a hostname", () => {
  const origin = "https://kandelo.example";
  assert.equal(referrerSource("", origin), "direct");
  assert.equal(referrerSource("https://kandelo.example/?computer=x", origin), "internal");
  assert.equal(referrerSource("https://news.ycombinator.com/item?id=1", origin), "hacker_news");
  assert.equal(referrerSource("https://gist.github.com/me/abc", origin), "github");
  assert.equal(referrerSource("https://jane.wordpress.com/2026/12/post/", origin), "wordpress_com");
  assert.equal(referrerSource("https://jane.substack.com/p/x", origin), "substack");
  assert.equal(referrerSource("https://jane.space.fast/", origin), "spacefast");
  assert.equal(referrerSource("https://my.spacefast.com/team/space", origin), "spacefast");
  assert.equal(referrerSource("https://t.co/abc", origin), "x");
  assert.equal(referrerSource("https://l.facebook.com/l.php?u=x", origin), "facebook");
  assert.equal(referrerSource("https://www.google.co.uk/", origin), "search");
  assert.equal(referrerSource("https://mail.google.com/", origin), "other");
  assert.equal(referrerSource("https://claude.ai/chat/1", origin), "ai_assistant");
  assert.equal(referrerSource("https://www.News.Example.com/item?id=1#c", origin), "other");
  assert.equal(referrerSource("https://jane-doe.com/", origin), "other");
  assert.equal(referrerSource("https://github.com.evil.example/", origin), "other");
  assert.equal(referrerSource("http://printer.local/", origin), "private-address");
  assert.equal(referrerSource("http://intranet/wiki", origin), "private-address");
  assert.equal(referrerSource("http://192.168.1.20/", origin), "private-address");
  assert.equal(referrerSource("http://[::1]:8080/", origin), "private-address");
  assert.equal(referrerSource("android-app://com.example", origin), "unknown");
  assert.equal(referrerSource("not a url", origin), "unknown");
  // Every named site is a catalogued value, or the browser would drop it.
  for (const [value] of REFERRER_SITES) {
    assert.deepEqual(catalogEvent("visit", { referrer: value }).event?.props, { referrer: value }, value);
  }
});

test("templates and custom image locations never carry an address", () => {
  assert.equal(templateValue(undefined), undefined);
  assert.equal(templateValue(null), "custom");
  assert.equal(templateValue("browser-wordpress"), "browser-wordpress");
  assert.equal(templateValue("Not An ID"), "custom");
  const origin = "https://kandelo.example";
  assert.equal(customImageLocation("/images/mine.vfs.zst", origin), "same_origin");
  assert.equal(customImageLocation("kandelo:local-vfs", origin), "local_file");
  assert.equal(customImageLocation("https://raw.githubusercontent.com/me/repo/main/a.vfs", origin), "github");
  assert.equal(customImageLocation("https://me.github.io/a.vfs", origin), "github");
  assert.equal(customImageLocation("https://gist.github.com/me/0123abcd/raw/a.vfs", origin), "github");
  assert.equal(customImageLocation("https://gist.githubusercontent.com/me/0123abcd/raw/a.vfs", origin), "github");
  assert.equal(customImageLocation("https://my-images.space.fast/a.vfs", origin), "spacefast");
  assert.equal(customImageLocation("https://my-images.spacefast.com/a.vfs", origin), "spacefast");
  assert.equal(customImageLocation("https://space.fast.evil.example/a.vfs", origin), "other_https");
  assert.equal(customImageLocation("https://spacefast.com.evil.example/a.vfs", origin), "other_https");
  assert.equal(customImageLocation("https://cdn.example.net/a.vfs", origin), "other_https");
  assert.equal(customImageLocation("http://cdn.example.net/a.vfs", origin), "other");
});

test("a failed boot names the stage it reached", () => {
  const image = (patch: Partial<ComputerProgress>): ComputerProgress => ({ phase: "image", label: "", completed: 1, unit: "bytes", status: "loading", ...patch });
  assert.equal(failedStage({}), "unknown");
  assert.equal(failedStage({ stage: "init", progress: image({}) }), "init");
  assert.equal(failedStage({ progress: image({ phase: "destroying", unit: "processes" }) }), "destroying");
  assert.equal(failedStage({ progress: image({ operation: "download" }) }), "download");
  assert.equal(failedStage({ progress: image({ operation: "mount" }) }), "mount");
  assert.equal(failedStage({ progress: image({ decompression: { completed: 1, status: "loading" } }) }), "decompress");
  assert.equal(failedStage({ progress: image({ status: "complete" }) }), "kernel");
});

test("join failures are classified from the controller's own messages", () => {
  const state = (error: string, roomClosed = false) => ({ error, roomClosed });
  assert.equal(joinFailure(state("anything", true)), "not_found");
  assert.equal(joinFailure(state("the hosting computer refused: the session is full")), "full");
  assert.equal(joinFailure(state("the hosting computer did not connect")), "timeout");
  assert.equal(joinFailure(state("the hosting computer did not answer")), "timeout");
  assert.equal(joinFailure(state("the peer connection failed")), "ice_failed");
  assert.equal(joinFailure(state("No signalling server is configured")), "signalling_error");
  assert.equal(joinFailure(state("Something else")), "other");
});

function fakeHost() {
  const listeners = { status: new Set<(s: string) => void>(), progress: new Set<(p: ComputerProgress | null) => void>(),
    lazy: new Set<(e: unknown) => void>(), audio: new Set<(s: string) => void>(), process: new Set<(e: unknown) => void>() };
  let status = "booting";
  const add = <T>(set: Set<T>) => (listener: T) => { set.add(listener); return () => set.delete(listener); };
  const host = {
    getStatus: () => status,
    subscribeStatus: add(listeners.status),
    subscribeComputerProgress: add(listeners.progress),
    subscribeLazyDownloads: add(listeners.lazy),
    subscribeAudioState: add(listeners.audio),
    subscribeProcessEvents: add(listeners.process),
  } as unknown as ActiveComputer;
  return {
    host,
    setStatus(next: string) { status = next; for (const listener of listeners.status) listener(next); },
    progress(progress: ComputerProgress | null) { for (const listener of listeners.progress) listener(progress); },
    lazy(event: object) { for (const listener of listeners.lazy) listener(event); },
    audio(state: string) { for (const listener of listeners.audio) listener(state); },
    exit(exitStatus: number) { for (const listener of listeners.process) listener({ kind: "exit", pid: 9, exitStatus }); },
  };
}

test("boots, computers and their template are counted from host state", () => {
  const rec = recording();
  const h = fakeHost();
  const stop = trackBoots(h.host);
  // A cold load created a computer; the boot then matched a built-in product.
  noteComputerCreated("page_load", { retention: "temporary", descriptor: { mounts: [{ path: "/", source: "image" }, { path: "/tmp", source: "scratch" }, { path: "/x", source: "image" }] } as never });
  h.progress({ phase: "image", label: "", completed: 50_000_000, total: 60_000_000, unit: "bytes", status: "loading", operation: "download" });
  noteBootImage("browser-wordpress", "https://kandelo.example/wordpress.vfs.zst");
  // The new computer's saved filesystem is mounted after the download.
  h.progress({ phase: "image", label: "", completed: 0, unit: "bytes", status: "complete", operation: "mount" });
  h.progress(null);
  h.setStatus("running");
  assert.equal(builtInIdOrCustom("nginx"), "nginx", "a built-in computer's IDs are reported");
  recordActivityLaunched("doom/deathmatch", { surface: "display", display: "kms" });
  recordActivityLaunched("terminal-request/nes ~/Downloads/secret.nes", { surface: "terminal" });

  // Switching to a custom image that then fails while starting init.
  h.setStatus("booting");
  noteComputerOpened({ retention: "saved", lastOpenedAt: Date.now() - 3 * 86_400_000 });
  noteBootImage(null, "https://cdn.example.net/mine.vfs");
  assert.equal(builtInIdOrCustom("nginx"), "custom", "a custom computer's IDs are not");
  recordActivityLaunched("image/editor", { surface: "web" });
  noteBootStage("init");
  h.setStatus("error");

  h.lazy({ id: "py", kind: "archive", status: "started", t: 100, loadedBytes: 0 });
  h.lazy({ id: "py", kind: "archive", status: "complete", t: 3_100, loadedBytes: 20_000_000, totalBytes: 20_000_000 });
  h.audio("running"); h.audio("running");
  h.exit(128 + 11); h.exit(0); h.exit(128 + 15);
  stop();

  assert.deepEqual(rec.events(), [
    { name: "computer.created", props: { source: "page_load", template: "browser-wordpress", retention: "temporary" } },
    { name: "computer.mount", props: { kind: "image", root: "built_in" } },
    { name: "computer.mount", props: { kind: "scratch", root: "built_in" } },
    { name: "boot.completed", props: { template: "browser-wordpress", duration: "<1s", image: "download", image_size: "10-100MB" } },
    { name: "activity.launched", props: { activity: "doom/deathmatch", kind: "package", surface: "display", display: "kms" } },
    { name: "activity.launched", props: { activity: "terminal-request", kind: "terminal_request", surface: "terminal" } },
    { name: "computer.switched", props: {} },
    { name: "computer.opened", props: { template: "custom", retention: "saved", idle: "1-7d" } },
    { name: "activity.launched", props: { activity: "custom", kind: "image", surface: "web" } },
    { name: "boot.failed", props: { template: "custom", stage: "init" } },
    { name: "lazy_download", props: { kind: "archive", result: "complete", size: "10-100MB", duration: "1-5s" } },
    { name: "audio.started", props: {} },
    { name: "process.crashed", props: { signal: "SIGSEGV" } },
  ]);
});

test("a computer whose boot ends before its image is known is still counted", () => {
  const rec = recording();
  const h = fakeHost();
  h.setStatus("error");
  const stop = trackBoots(h.host);
  h.setStatus("booting");
  noteComputerCreated("library", { retention: "saved", descriptor: { mounts: [] } as never });
  h.setStatus("error");
  stop();
  assert.deepEqual(rec.events(), [
    { name: "computer.created", props: { source: "library", retention: "saved" } },
    { name: "boot.failed", props: { stage: "unknown" } },
  ]);
});

test("network sessions are followed through their phases", () => {
  const rec = recording();
  let state = { phase: "offline", error: null, roomClosed: false, snapshot: null } as unknown as SessionState;
  const listeners = new Set<(s: SessionState) => void>();
  const set = (patch: Partial<SessionState>) => { state = { ...state, ...patch }; for (const l of listeners) l(state); };
  const stop = trackNetworkSession({ getState: () => state, subscribe: l => { listeners.add(l); return () => listeners.delete(l); } }, "webkit");
  const members = (n: number) => ({ members: Array.from({ length: n }) }) as never;
  set({ phase: "hosting" });
  set({ phase: "connected", snapshot: members(1) });
  set({ snapshot: members(3) });
  set({ snapshot: members(2) });
  set({ phase: "offline", snapshot: null });
  set({ phase: "joining" });
  set({ phase: "error", error: "the hosting computer did not answer" });
  set({ phase: "joining" });
  set({ phase: "connected", snapshot: members(2) });
  set({ phase: "error", error: "The network session ended." });
  stop();
  assert.deepEqual(rec.events(), [
    { name: "network.session_created", props: {} },
    { name: "network.session_ended", props: { role: "host", length: "<1m", peak_members: "2-5" } },
    { name: "network.join_attempted", props: {} },
    { name: "network.join_result", props: { result: "timeout", engine: "webkit", duration: "<1s" } },
    { name: "network.join_attempted", props: {} },
    { name: "network.join_result", props: { result: "connected", engine: "webkit", duration: "<1s" } },
    { name: "network.session_ended", props: { role: "member", length: "<1m", peak_members: "2-5" } },
  ]);
});

test("offered files are counted once their batch settles", async () => {
  const rec = recording();
  const listeners = new Set<(batches: { key: string; phase: string }[]) => void>();
  let batches: { key: string; phase: string }[] = [];
  const exchange = {
    get batches() { return batches; },
    subscribeBatches: (listener: (b: typeof batches) => void) => { listeners.add(listener); return () => listeners.delete(listener); },
    offer: async () => { batches = [{ key: "b1", phase: "active" }]; return "b1"; },
  } as unknown as ExchangeSession;
  offerFiles(exchange, [{ name: "a.txt", source: new Blob(["x".repeat(2_000_000)]) }, { name: "b.txt" }], "drop");
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(listeners.size, 1);
  batches = [{ key: "b1", phase: "done" }];
  for (const listener of [...listeners]) listener(batches);
  assert.equal(listeners.size, 0, "the subscription ends with the batch");
  assert.deepEqual(rec.events(), [{ name: "files.sent", props: { source: "drop", items: "2-5", size: "1-10MB", outcome: "done" } }]);
});
