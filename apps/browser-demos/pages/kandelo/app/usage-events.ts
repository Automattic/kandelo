/**
 * Where the Kandelo app reports anonymous usage counts.
 *
 * apps/usage-stats/README.md documents every event and the privacy rules;
 * apps/usage-stats/catalog.json is the authoritative list. This module turns
 * real app and host state into catalogued values. It never forwards guest
 * content: callers pass state the app already holds (a status, a phase, a
 * built-in product ID), and anything a visitor supplied becomes "custom".
 *
 * Everything here is a no-op unless the deployment configured a collector
 * and the visitor has not opted out (see lib/usage-stats.ts).
 */
import { bucket, usageStats, valueAllowed, viteEnv, type UsageEventName, type UsageProps } from "../../../lib/usage-stats";
import type { ActiveComputer, ComputerProgress, MountSource } from "../../../../../web-libs/kandelo-session/src/kernel-host";
import { LOCAL_VFS_IMAGE_REF, type ComputerLibrarySnapshot, type ComputerRetention, type StoredComputer } from "../../../../../web-libs/kandelo-session/src/computer-library";
import type { SessionState } from "../../../lib/network-session";
import type { ExchangeOfferItem, ExchangeOfferSource, ExchangeSession } from "../../../../../web-libs/kandelo-session/src/exchange-session";

export function countUsage(name: UsageEventName, props?: UsageProps): void {
  usageStats().count(name, props);
}

export function countUsageOnce(key: string, name: UsageEventName, props?: UsageProps): void {
  usageStats().once(key, name, props);
}

// ── Page load ───────────────────────────────────────────────────────────────

export type PageEntry = "direct" | "vfs_link" | "computer" | "descriptor_link" | "network_invite" | "activity_invite";

export interface PageLoadFacts {
  computer: boolean;
  vfsImage: boolean;
  /** A `#k1=` share or WebMCP launch link; the two are indistinguishable. */
  descriptorLink: boolean;
  /** The link carries a startup script or boot inputs. */
  descriptorScript: boolean;
  invitation: "none" | "network" | "activity";
}

/** Which kind of address opened the app, from the parsed URL alone. */
export function classifyEntry(facts: PageLoadFacts): PageEntry {
  if (facts.invitation === "activity") return "activity_invite";
  if (facts.invitation === "network") return "network_invite";
  if (facts.descriptorLink) return "descriptor_link";
  if (facts.computer) return "computer";
  if (facts.vfsImage) return "vfs_link";
  return "direct";
}

/** Browser engine family; the full user agent is never sent. */
export function engineOf(userAgent: string): "blink" | "webkit" | "gecko" | "other" {
  if (/\bFirefox\//.test(userAgent) && !/\bSeamonkey\//.test(userAgent)) return "gecko";
  // iOS browsers are WebKit whatever their brand; their UAs omit "Chrome/".
  // Headless Chromium reports "HeadlessChrome/".
  if (/(?:Chrome|Chromium|Edg)\//.test(userAgent)) return "blink";
  if (/\bAppleWebKit\//.test(userAgent)) return "webkit";
  return "other";
}

export function deviceOf(userAgent: string, maxTouchPoints: number): "mobile" | "desktop" {
  // iPadOS can identify as a Mac; touch support tells them apart.
  return /\b(?:Mobi|Android|iPhone|iPad|iPod)\b/.test(userAgent) || (/\bMacintosh\b/.test(userAgent) && maxTouchPoints > 1)
    ? "mobile" : "desktop";
}

/** Spaces are served under space.fast; spacefast.com is the service itself. */
const SPACEFAST_DOMAINS = ["space.fast", "spacefast.com"] as const;

/**
 * Known referring sites, each matched by hostname or any subdomain of one.
 * A blog's subdomain (jane.wordpress.com) reduces to its host's value, so a
 * person's name never leaves the browser. Every value must also be listed
 * for visit.referrer in apps/usage-stats/catalog.json.
 */
export const REFERRER_SITES: readonly (readonly [string, readonly string[]])[] = [
  ["github", ["github.com", "github.io", "githubusercontent.com"]],
  ["spacefast", SPACEFAST_DOMAINS],
  // Blog hosts.
  ["wordpress_com", ["wordpress.com", "wp.com"]],
  ["wordpress_org", ["wordpress.org"]],
  ["blogger", ["blogger.com", "blogspot.com"]],
  ["medium", ["medium.com"]],
  ["substack", ["substack.com"]],
  ["tumblr", ["tumblr.com"]],
  ["ghost", ["ghost.io"]],
  ["dev_to", ["dev.to"]],
  ["hashnode", ["hashnode.com", "hashnode.dev"]],
  // Link aggregators and social networks. Fediverse servers are too many to
  // list; the largest Mastodon servers are named and the rest count as other.
  ["hacker_news", ["news.ycombinator.com"]],
  ["lobsters", ["lobste.rs"]],
  ["reddit", ["reddit.com", "redd.it"]],
  ["x", ["x.com", "twitter.com", "t.co"]],
  ["bluesky", ["bsky.app", "bsky.social"]],
  ["mastodon", ["mastodon.social", "mastodon.online", "mstdn.social", "mas.to", "fosstodon.org", "hachyderm.io", "infosec.exchange", "techhub.social"]],
  ["threads", ["threads.net", "threads.com"]],
  ["facebook", ["facebook.com", "fb.com", "fb.me", "messenger.com"]],
  ["instagram", ["instagram.com"]],
  ["linkedin", ["linkedin.com", "lnkd.in"]],
  ["youtube", ["youtube.com", "youtu.be"]],
  ["tiktok", ["tiktok.com"]],
  ["discord", ["discord.com", "discordapp.com", "discord.gg"]],
  ["slack", ["slack.com"]],
  ["telegram", ["t.me", "telegram.me", "telegram.org"]],
  ["stack_overflow", ["stackoverflow.com", "stackexchange.com"]],
  ["ai_assistant", ["chatgpt.com", "chat.openai.com", "claude.ai", "perplexity.ai", "gemini.google.com", "copilot.microsoft.com", "chat.mistral.ai"]],
  ["search", ["bing.com", "duckduckgo.com", "search.brave.com", "ecosia.org", "kagi.com", "search.yahoo.com", "baidu.com", "yandex.com", "yandex.ru", "startpage.com", "qwant.com"]],
];

/** Google search on any country domain (google.com, google.co.uk, ...). */
const GOOGLE_SEARCH = /^google\.(?:com?\.)?[a-z]{2,3}$/;
/** Suffixes reserved for local networks. */
const LOCAL_SUFFIXES = [".local", ".localhost", ".internal", ".lan", ".home.arpa"];

/**
 * Reduce a referrer to a catalogued source. Only known sites are named;
 * every other public site is "other", so no hostname, path or query leaves
 * the browser. Intranet names and IP literals become "private-address".
 */
export function referrerSource(referrer: string, pageOrigin: string): string {
  if (!referrer) return "direct";
  let url: URL;
  try { url = new URL(referrer); } catch { return "unknown"; }
  if (url.protocol !== "http:" && url.protocol !== "https:") return "unknown";
  if (url.origin === pageOrigin) return "internal";
  const host = url.hostname.toLowerCase().replace(/^www\./, "").replace(/\.$/, "");
  if (host.startsWith("[")) return "private-address";
  const labels = host.split(".");
  if (labels.length < 2 || /^\d+$/.test(labels.at(-1)!) || LOCAL_SUFFIXES.some(suffix => host.endsWith(suffix))) {
    return "private-address";
  }
  for (const [value, domains] of REFERRER_SITES) {
    if (domains.some(domain => host === domain || host.endsWith(`.${domain}`))) return value;
  }
  return GOOGLE_SEARCH.test(host) ? "search" : "other";
}

/** Count this page load. Call once the URL has been parsed. */
export function recordPageLoad(facts: PageLoadFacts): void {
  const entry = classifyEntry(facts);
  const build = viteEnv(() => import.meta.env.VITE_KANDELO_BUILD_ID as string | undefined);
  countUsageOnce("visit", "visit", {
    entry,
    script: entry === "descriptor_link" ? (facts.descriptorScript ? "yes" : "no") : undefined,
    engine: engineOf(navigator.userAgent),
    device: deviceOf(navigator.userAgent, navigator.maxTouchPoints ?? 0),
    referrer: referrerSource(document.referrer, location.origin),
    build: build || undefined,
  });
  const yes = (value: boolean) => value ? "yes" : "no";
  countUsageOnce("capability", "capability", {
    cross_origin_isolated: yes(globalThis.crossOriginIsolated === true),
    opfs: yes(typeof navigator.storage?.getDirectory === "function"),
    webgpu: yes("gpu" in navigator),
    webgl2: yes(typeof WebGL2RenderingContext !== "undefined"),
    audioworklet: yes(typeof AudioWorkletNode !== "undefined"),
    // The WebMCP adapter reads document.modelContext; see webmcp/model-context.ts.
    webmcp: yes("modelContext" in document),
  });
  usageStats().onUnload(() => {
    countUsageOnce("page.end", "page.end", {
      visible: bucket("session", visibleMs()),
      computers_started: bucket("count", bootsStarted),
    });
  });
}

let visibleSince: number | null = typeof document !== "undefined" && document.visibilityState === "visible" ? performance.now() : null;
let visibleTotal = 0;
if (typeof document !== "undefined") {
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") visibleSince ??= performance.now();
    else if (visibleSince !== null) { visibleTotal += performance.now() - visibleSince; visibleSince = null; }
  });
}
function visibleMs(): number {
  return visibleTotal + (visibleSince === null ? 0 : performance.now() - visibleSince);
}

/**
 * The page is about to reload itself to become cross-origin isolated. Its
 * successor is the load that counts, so discard what this one queued.
 */
export function discardBeforeIsolationReload(): void {
  usageStats().discard();
}

export function recordIsolationReload(result: "recovered" | "failed"): void {
  countUsageOnce("coi_reload", "coi_reload", { result });
}

// ── Built-in templates ─────────────────────────────────────────────────────

/**
 * The template value for a built-in product, "custom" for an image this
 * deployment does not ship, or undefined before the image is known.
 */
export function templateValue(productId: string | null | undefined): string | undefined {
  if (productId === undefined) return undefined;
  if (productId === null) return "custom";
  return valueAllowed("pattern:id", productId) ? productId : "custom";
}

/**
 * Where a custom root image came from, never its address. GitHub covers
 * repositories, raw files, gists and Pages; Spacefast covers Spaces, which
 * are served under space.fast, and spacefast.com itself.
 */
export function customImageLocation(vfsUrl: string, pageOrigin: string): "same_origin" | "github" | "spacefast" | "other_https" | "local_file" | "other" {
  // An image imported from a file on the visitor's device has no URL.
  if (vfsUrl === LOCAL_VFS_IMAGE_REF) return "local_file";
  let url: URL;
  try { url = new URL(vfsUrl, pageOrigin); } catch { return "other"; }
  if (url.origin === pageOrigin) return "same_origin";
  const host = url.hostname.toLowerCase();
  if (host === "github.com" || host.endsWith(".github.com") || host === "raw.githubusercontent.com" ||
      host.endsWith(".githubusercontent.com") || host.endsWith(".github.io")) return "github";
  if (SPACEFAST_DOMAINS.some(domain => host === domain || host.endsWith(`.${domain}`))) return "spacefast";
  return url.protocol === "https:" ? "other_https" : "other";
}

// ── Computers and boots ─────────────────────────────────────────────────────

export type CreationSource = "page_load" | "library" | "import" | "webmcp";

type ComputerIntent =
  | { kind: "created"; source: CreationSource; retention: ComputerRetention; mounts: readonly MountSource[] }
  | { kind: "opened"; retention: ComputerRetention; idleMs: number };

let nextCreationSource: CreationSource | null = null;
let pendingIntent: ComputerIntent | null = null;
let currentTemplate: string | undefined;
let bootsStarted = 0;

/** The next library creation was requested by a WebMCP agent. */
export function markNextCreationSource(source: CreationSource): void {
  nextCreationSource = source;
}

/** A computer was just added to the library; it is counted once its image is known. */
export function noteComputerCreated(source: CreationSource, computer: Pick<StoredComputer, "retention" | "descriptor">): void {
  const resolved = nextCreationSource ?? source;
  nextCreationSource = null;
  pendingIntent = { kind: "created", source: resolved, retention: computer.retention, mounts: computer.descriptor.mounts.map(mount => mount.source) };
}

/** A computer already in the library is about to boot again. */
export function noteComputerOpened(computer: Pick<StoredComputer, "retention" | "lastOpenedAt">, now = Date.now()): void {
  pendingIntent = { kind: "opened", retention: computer.retention, idleMs: Math.max(0, now - computer.lastOpenedAt) };
}

/**
 * The boot has matched its image to a built-in product (or to none). This
 * is the first point where the template is known, so pending computer
 * events are counted here.
 */
export function noteBootImage(productId: string | null, vfsUrl: string): void {
  const template = templateValue(productId);
  currentTemplate = template;
  if (activeBoot) activeBoot.template = template;
  flushIntent(template, productId === null ? vfsUrl : null);
}

function flushIntent(template: string | undefined, customUrl: string | null): void {
  const intent = pendingIntent;
  pendingIntent = null;
  if (!intent) return;
  if (intent.kind === "opened") {
    countUsage("computer.opened", { template, retention: intent.retention, idle: bucket("age", intent.idleMs) });
    return;
  }
  countUsage("computer.created", { source: intent.source, template, retention: intent.retention });
  const root = template === undefined ? undefined : template === "custom" ? "custom" : "built_in";
  for (const kind of new Set(intent.mounts)) countUsage("computer.mount", { kind, root });
  if (customUrl !== null) countUsage("computer.custom_image", { location: customImageLocation(customUrl, location.origin) });
}

export function recordComputerKept(computer: StoredComputer, current: StoredComputer | null): void {
  countUsage("computer.kept", { template: computer.id === current?.id ? currentTemplate : undefined });
}

export function recordComputerDeleted(computer: StoredComputer, now = Date.now()): void {
  countUsage("computer.deleted", { retention: computer.retention, age: bucket("age", Math.max(0, now - computer.createdAt)) });
}

export function recordLibraryLoaded(snapshot: ComputerLibrarySnapshot): void {
  const saved = snapshot.computers.filter(computer => computer.retention === "saved").length;
  countUsageOnce("library.loaded", "library.loaded", {
    saved: bucket("count", saved),
    temporary: bucket("count", snapshot.computers.length - saved),
    storage_protected: snapshot.storageProtected ? "yes" : "no",
  });
}

/** The template of the computer currently booting or running, if known. */
export function currentComputerTemplate(): string | undefined {
  return currentTemplate;
}

type BootStage = "destroying" | "download" | "mount" | "decompress" | "kernel" | "init" | "startup_script" | "unknown";

interface ActiveBoot {
  startedAt: number;
  template?: string;
  stage?: BootStage;
  progress?: ComputerProgress;
  imageOperation?: "download" | "mount";
  imageBytes?: number;
}
let activeBoot: ActiveBoot | null = null;

/** A failure after the image loaded came from this boot stage. */
export function noteBootStage(stage: "init" | "startup_script"): void {
  if (activeBoot) activeBoot.stage = stage;
}

/** Which stage a failed boot reached, from the last progress it reported. */
export function failedStage(boot: Pick<ActiveBoot, "stage" | "progress">): BootStage {
  if (boot.stage) return boot.stage;
  const progress = boot.progress;
  if (!progress) return "unknown";
  if (progress.phase === "destroying") return "destroying";
  if (progress.status === "complete") return "kernel";
  if (progress.decompression && progress.decompression.status !== "complete") return "decompress";
  return progress.operation === "mount" ? "mount" : "download";
}

/**
 * Follow boots through the host's real status and progress: booting starts a
 * boot, running completes it and error fails it. A boot that starts after
 * another one finished is a switch to a different computer.
 */
export function trackBoots(host: ActiveComputer): () => void {
  let finishedBefore = false;
  const onStatus = (status: ReturnType<ActiveComputer["getStatus"]>) => {
    if (status === "booting") {
      if (activeBoot) return;
      activeBoot = { startedAt: performance.now() };
      bootsStarted++;
      if (finishedBefore) countUsage("computer.switched");
      return;
    }
    const boot = activeBoot;
    if (!boot || (status !== "running" && status !== "error")) return;
    activeBoot = null;
    finishedBefore = true;
    // An intent whose boot ended before the image was known still counts.
    flushIntent(boot.template, null);
    if (status === "running") {
      countUsage("boot.completed", {
        template: boot.template,
        duration: bucket("duration", performance.now() - boot.startedAt),
        image: boot.imageOperation === "mount" ? "opfs" : boot.imageOperation,
        image_size: boot.imageBytes === undefined ? undefined : bucket("bytes", boot.imageBytes),
      });
    } else {
      countUsage("boot.failed", { template: boot.template, stage: failedStage(boot) });
    }
  };
  const offStatus = host.subscribeStatus(onStatus);
  onStatus(host.getStatus());
  const offProgress = host.subscribeComputerProgress?.(progress => {
    // showBootError clears progress before reporting the error; keep the last.
    if (!activeBoot || !progress) return;
    activeBoot.progress = progress;
    // A new computer downloads its image and then mounts its saved
    // filesystem; only a boot with no download opened an existing one.
    if (progress.phase === "image" && progress.unit === "bytes") {
      if ((progress.operation ?? "download") === "download") {
        activeBoot.imageOperation = "download";
        activeBoot.imageBytes = progress.total ?? progress.completed;
      } else {
        activeBoot.imageOperation ??= "mount";
      }
    }
  });
  const offLazy = host.subscribeLazyDownloads?.(event => {
    if (event.status === "started") { lazyStarts.set(event.id, event.t); return; }
    if (event.status !== "complete" && event.status !== "error") return;
    const started = lazyStarts.get(event.id);
    lazyStarts.delete(event.id);
    countUsage("lazy_download", {
      kind: event.kind,
      result: event.status,
      size: bucket("bytes", event.totalBytes ?? event.loadedBytes),
      duration: started === undefined ? undefined : bucket("duration", event.t - started),
    });
  });
  const offAudio = host.subscribeAudioState?.(state => {
    if (state === "running") countUsageOnce("audio.started", "audio.started");
  });
  const offProcesses = host.subscribeProcessEvents?.(event => {
    if (event.kind !== "exit" || event.exitStatus === undefined) return;
    const signal = CRASH_SIGNALS.get(event.exitStatus - 128);
    if (signal) countUsage("process.crashed", { signal });
  });
  return () => { offStatus(); offProgress?.(); offLazy?.(); offAudio?.(); offProcesses?.(); };
}
const lazyStarts = new Map<string, number>();

/** The host reports a process ended by signal N as exit status 128+N. */
const CRASH_SIGNALS = new Map<number, string>([
  [4, "SIGILL"], [6, "SIGABRT"], [7, "SIGBUS"], [8, "SIGFPE"], [11, "SIGSEGV"], [31, "SIGSYS"],
]);

/**
 * An ID that a built-in computer ships (a service, an activity), or "custom"
 * when the running computer's image is not built in.
 */
export function builtInIdOrCustom(id: string): string {
  return currentTemplate !== undefined && currentTemplate !== "custom" && valueAllowed("pattern:id", id) ? id : "custom";
}

// ── Files ───────────────────────────────────────────────────────────────────

/** Offer files to the computer and count the batch once it settles. */
export function offerFiles(exchange: ExchangeSession, items: readonly ExchangeOfferItem[], source: ExchangeOfferSource): void {
  const bytes = items.reduce((total, item) => total + (item.source instanceof Blob ? item.source.size : 0), 0);
  void exchange.offer(items, source).then(key => {
    const settled = (batches: readonly { key: string; phase: string }[]) => {
      const batch = batches.find(candidate => candidate.key === key);
      // A batch the visitor dismissed before it settled is not counted.
      if (!batch) return true;
      if (batch.phase !== "done" && batch.phase !== "failed") return false;
      countUsage("files.sent", { source, items: bucket("count", items.length), size: bucket("bytes", bytes), outcome: batch.phase });
      return true;
    };
    if (settled(exchange.batches)) return;
    const off = exchange.subscribeBatches(batches => { if (settled(batches)) off(); });
  });
}

// ── Activities ──────────────────────────────────────────────────────────────

/**
 * Count a started activity. Its identity names a package offer
 * (`package/offer`), an image activity (`image/<id>`) or a terminal request
 * (`terminal-request/<command>`). Only built-in computers' identities are
 * reported; a terminal request's command never is.
 */
export function recordActivityLaunched(identity: string, procedure: { surface: string; display?: string }): void {
  const kind = identity.startsWith("terminal-request/") ? "terminal_request"
    : identity.startsWith("image/") ? "image" : "package";
  const builtIn = currentTemplate !== undefined && currentTemplate !== "custom";
  const activity = kind === "terminal_request" ? "terminal-request"
    : builtIn ? builtInIdOrCustom(identity) : "custom";
  countUsage("activity.launched", {
    activity, kind,
    surface: procedure.surface,
    display: procedure.surface === "display" ? procedure.display ?? "framebuffer" : undefined,
  });
}

// ── Network sessions ────────────────────────────────────────────────────────

/** Classify a failed join from the controller's own error text. */
export function joinFailure(state: Pick<SessionState, "error" | "roomClosed">): string {
  const error = state.error ?? "";
  if (state.roomClosed) return "not_found";
  if (/session is full/i.test(error)) return "full";
  if (/did not (?:connect|answer)|timed out/i.test(error)) return "timeout";
  if (/peer connection (?:failed|closed before connecting)|peer channel .+ failed/i.test(error)) return "ice_failed";
  if (/signalling|HTTP \d{3}|Failed to fetch|NetworkError/i.test(error)) return "signalling_error";
  return "other";
}

interface SessionSource {
  getState(): SessionState;
  subscribe(listener: (state: SessionState) => void): () => void;
}

/** Follow one network session controller's phases. */
export function trackNetworkSession(controller: SessionSource, engine = engineOf(navigator.userAgent)): () => void {
  let previous = controller.getState().phase;
  let hosting = false;
  let joinStartedAt = 0;
  let connectedAt = 0;
  let peak = 0;
  return controller.subscribe(state => {
    const phase = state.phase;
    if (phase === "connected") peak = Math.max(peak, state.snapshot?.members.length ?? 1);
    if (phase === previous) return;
    const was = previous;
    previous = phase;
    if (phase === "hosting") hosting = true;
    if (phase === "joining") {
      hosting = false;
      joinStartedAt = performance.now();
      countUsage("network.join_attempted");
    }
    if (phase === "connected") {
      connectedAt = performance.now();
      peak = Math.max(1, state.snapshot?.members.length ?? 1);
      if (was === "hosting") countUsage("network.session_created");
      if (was === "joining") countUsage("network.join_result", { result: "connected", engine, duration: bucket("duration", connectedAt - joinStartedAt) });
    }
    if (phase === "error" && was === "joining") {
      countUsage("network.join_result", { result: joinFailure(state), engine, duration: bucket("duration", performance.now() - joinStartedAt) });
    }
    if ((phase === "offline" || phase === "error") && was === "connected") {
      countUsage("network.session_ended", {
        role: hosting ? "host" : "member",
        length: bucket("session", performance.now() - connectedAt),
        peak_members: bucket("count", peak),
      });
    }
  });
}

// ── WebMCP ──────────────────────────────────────────────────────────────────

/** Count one tool call by its catalogued name; image tools are not named. */
export function recordWebMcpCall(registeredName: string, builtInPrefix: string, outcome: string): void {
  const tool = registeredName.startsWith(builtInPrefix) ? registeredName.slice(builtInPrefix.length) : "image_tool";
  countUsage("webmcp.tool_called", { tool, outcome });
}
