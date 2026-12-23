/**
 * Diagnose why Kandelo could not install its service worker or store data
 * before boot, from evidence the page itself can observe.
 *
 * WHY TypeScript: every fact comes from page-only browser APIs (service
 * worker registrations, StorageManager, IndexedDB, fetch), which only
 * browser JavaScript can reach.
 *
 * A browser's registration rejection rarely names its cause. Firefox
 * reports "encountered an error during installation" both when the storage
 * group is full and when the script returns HTTP 404. So the diagnosis never
 * reads meaning into that text. It gathers independent facts (a real write
 * probe, the script's own response, the registration list, the secure
 * context) and states a cause only with the evidence that supports it.
 * `certainty` says whether a check confirmed the cause or only points to it.
 */

/** Bytes the write probe stores. It covers Kandelo's service worker script
 * (about 100 KiB) with room to spare, so a probe that passes means the
 * browser can still store the script. */
export const STORAGE_PROBE_BYTES = 1024 * 1024;
/** Own-usage fraction of the reported quota at which Kandelo warns. */
export const NEAR_QUOTA_FRACTION = 0.9;

const PROBE_DATABASE = "kandelo-storage-probe";
const PROBE_STORE = "probe";

export type BrowserEngine = "firefox" | "chromium" | "webkit" | "unknown";

export interface StorageEstimateFact {
  /** Bytes this origin uses, as the browser reports them. */
  usage: number;
  /** The limit the browser reports for this origin (Firefox: its group). */
  quota: number;
}

export type StorageWriteProbe =
  | { outcome: "stored"; bytes: number }
  | { outcome: "quota-exceeded"; bytes: number; error: string }
  | { outcome: "blocked"; error: string }
  | { outcome: "failed"; error: string }
  | { outcome: "unavailable" };

export type ServiceWorkerScriptProbe =
  | { outcome: "ok"; status: number; contentType: string }
  | { outcome: "http-error"; status: number }
  | { outcome: "not-javascript"; contentType: string }
  | { outcome: "network-error"; error: string };

export type FileSystemProbe =
  | { outcome: "ok" }
  | { outcome: "failed"; error: string }
  | { outcome: "unsupported" };

export interface ServiceWorkerRegistrationFact {
  scope: string;
  activeScript: string | null;
}

/** Everything the page observed, kept for the details view and bug reports. */
export interface BrowserSetupFacts {
  pageUrl: string;
  engine: BrowserEngine;
  secureContext: boolean;
  crossOriginIsolated: boolean;
  /** The page runs inside another page's frame. */
  framed: boolean;
  serviceWorkerApi: boolean;
  controllerScript: string | null;
  estimate: StorageEstimateFact | null;
  persisted: boolean | null;
  /** null when the probe was not run. */
  writeProbe: StorageWriteProbe | null;
  /** Whether the origin private file system, where computers live, opens. */
  fileSystem: FileSystemProbe;
  /** null when the script was not checked. */
  script: ServiceWorkerScriptProbe | null;
  /** null when registrations could not be listed. */
  registrations: ServiceWorkerRegistrationFact[] | null;
  expectedScriptUrl: string | null;
  expectedScopeUrl: string | null;
}

export type BrowserSetupCause =
  | "insecure-context"
  | "service-workers-unavailable"
  | "service-worker-script"
  | "storage-blocked"
  | "storage-full"
  | "storage-error"
  | "file-storage-unavailable"
  | "isolation-unavailable"
  | "service-worker-timeout"
  | "storage-nearly-full"
  | "unknown";

export type BrowserSetupAction =
  | "free-space"
  | "site-settings"
  | "alternate-address"
  | "reload";

export interface BrowserSetupDiagnosis {
  cause: BrowserSetupCause;
  /** confirmed: a check observed the cause directly. likely: the evidence
   * points to it, but the failure itself did not name it. unknown: no check
   * found a cause. */
  certainty: "confirmed" | "likely" | "unknown";
  title: string;
  explanation: string;
  /** Observed facts, in plain words, that support the cause. */
  evidence: string[];
  actions: BrowserSetupAction[];
  /** How this browser groups storage for this page's host. */
  grouping: StorageGrouping;
}

export interface StorageGrouping {
  engine: BrowserEngine;
  host: string;
  /** True when other ports (and schemes) of this host share one limit. */
  sharedAcrossPorts: boolean;
  explanation: string;
  /** Same page on another loopback hostname, which has separate storage. */
  alternateUrl: string | null;
}

export type SetupFailureStage = "service-worker" | "other";

/** Marks a failure raised while Kandelo registered its service worker. */
export class ServiceWorkerSetupError extends Error {
  constructor(cause: unknown) {
    super(cause instanceof Error ? cause.message : String(cause), { cause });
    this.name = "ServiceWorkerSetupError";
  }
}

/** Where Kandelo's own worker stood when setup stopped waiting for it. */
export type PendingServiceWorker = "installing" | "waiting" | "activating" | "not-controlling" | "missing";

/** Kandelo's service worker did not take control of the page in time. */
export class ServiceWorkerControlTimeoutError extends Error {
  readonly pending: PendingServiceWorker;
  constructor(message: string, pending: PendingServiceWorker) {
    super(message);
    this.name = "ServiceWorkerControlTimeoutError";
    this.pending = pending;
  }
}

/** The page stayed without cross-origin isolation after Kandelo's worker
 * took control and the page reloaded. */
export class CrossOriginIsolationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "CrossOriginIsolationError";
  }
}

export interface ErrorLink { name: string; message: string }

export interface SetupFailure {
  stage: SetupFailureStage;
  chain: ErrorLink[];
  /** Set when setup timed out waiting for Kandelo's worker. */
  pendingWorker?: PendingServiceWorker | null;
}

/** Stage, error chain and timeout state of a setup failure. */
export function describeSetupFailure(error: unknown): SetupFailure {
  let pendingWorker: PendingServiceWorker | null = null;
  let current: unknown = error;
  for (let depth = 0; depth < 8 && current; depth++) {
    if (current instanceof ServiceWorkerControlTimeoutError) { pendingWorker = current.pending; break; }
    current = (current as { cause?: unknown }).cause;
  }
  return { stage: setupFailureStage(error), chain: errorChain(error), pendingWorker };
}

/** The error and its causes, outermost first, as name/message pairs. */
export function errorChain(error: unknown): ErrorLink[] {
  const links: ErrorLink[] = [];
  const seen = new Set<unknown>();
  let current: unknown = error;
  while (current !== undefined && current !== null && !seen.has(current) && links.length < 8) {
    seen.add(current);
    if (typeof current === "object" && "message" in current) {
      const object = current as { name?: unknown; message?: unknown; cause?: unknown };
      links.push({ name: String(object.name ?? "Error"), message: String(object.message ?? "") });
      current = object.cause;
    } else {
      links.push({ name: "Error", message: String(current) });
      break;
    }
  }
  return links;
}

export function setupFailureStage(error: unknown): SetupFailureStage {
  let current: unknown = error;
  for (let depth = 0; depth < 8 && current; depth++) {
    if (current instanceof ServiceWorkerSetupError) return "service-worker";
    current = (current as { cause?: unknown }).cause;
  }
  return "other";
}

export function detectBrowserEngine(userAgent: string): BrowserEngine {
  if (/\bFirefox\//.test(userAgent)) return "firefox";
  // Headless Chromium reports "HeadlessChrome/"; Chrome on iOS ("CriOS")
  // is WebKit and falls through to the WebKit check.
  if (/Chrom(?:e|ium)\/|\bEdg\//.test(userAgent)) return "chromium";
  if (/\bAppleWebKit\//.test(userAgent)) return "webkit";
  return "unknown";
}

export function formatStorageBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "unknown";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit++; }
  return `${value >= 100 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

function isLoopbackHost(hostname: string): boolean {
  return hostname === "localhost" || hostname === "[::1]" || /^127(?:\.\d{1,3}){3}$/.test(hostname);
}

/**
 * How the browser counts storage for `pageUrl`. Firefox's quota manager
 * groups origins by site: for an IP address that is every port and scheme of
 * the address; for a domain, its registrable domain. Chromium and WebKit
 * give each origin (scheme, host, port) its own quota.
 */
export function storageGrouping(pageUrl: string, engine: BrowserEngine): StorageGrouping {
  const url = new URL(pageUrl);
  const host = url.hostname;
  let alternate: URL | null = null;
  if (isLoopbackHost(host)) {
    alternate = new URL(url.href);
    alternate.hostname = host === "localhost" ? "127.0.0.1" : "localhost";
    alternate.search = "";
    alternate.hash = "";
  }
  if (engine === "firefox") {
    const ip = /^\d{1,3}(?:\.\d{1,3}){3}$/.test(host) || host.startsWith("[");
    return {
      engine, host, sharedAcrossPorts: true,
      explanation: ip
        ? `Firefox counts storage for every port of ${host} together, so another Kandelo server on ${host} (a different port) uses the same space as this one. A different hostname gets separate storage.`
        : `Firefox counts storage for all addresses of the same site together, including other ports and subdomains of ${host}. A different hostname gets separate storage.`,
      alternateUrl: alternate?.href ?? null,
    };
  }
  return {
    engine, host, sharedAcrossPorts: false,
    explanation: `This browser keeps separate storage for each address. ${url.origin} has its own space; other ports of ${host} do not use it.`,
    alternateUrl: alternate?.href ?? null,
  };
}

function nearQuota(estimate: StorageEstimateFact | null): boolean {
  return estimate !== null && estimate.quota > 0 && estimate.usage / estimate.quota >= NEAR_QUOTA_FRACTION;
}

function usageEvidence(facts: BrowserSetupFacts, grouping: StorageGrouping): string[] {
  const estimate = facts.estimate;
  if (estimate === null) return ["The browser did not report how much storage this address uses."];
  const lines = [`The browser reports that this address uses ${formatStorageBytes(estimate.usage)} of a ${formatStorageBytes(estimate.quota)} limit.`];
  if (grouping.sharedAcrossPorts) {
    lines.push(`In Firefox, that limit is shared with every address in the same group, but the usage figure counts only this address.`);
  }
  return lines;
}

function probeEvidence(probe: StorageWriteProbe | null): string | null {
  if (probe === null || probe.outcome === "unavailable") return null;
  switch (probe.outcome) {
    case "stored": return `A ${formatStorageBytes(probe.bytes)} test write succeeded.`;
    case "quota-exceeded": return `A ${formatStorageBytes(probe.bytes)} test write was refused: ${probe.error}.`;
    case "blocked": return `The browser refused to open storage for this address: ${probe.error}.`;
    case "failed": return `A test write failed: ${probe.error}.`;
  }
}

function quotaInChain(chain: ErrorLink[]): boolean {
  return chain.some(link => link.name === "QuotaExceededError" || /\bNS_ERROR_FILE_NO_DEVICE_SPACE\b/.test(link.message));
}

/**
 * Name the most specific cause the facts support. Returns null when the
 * failure was not a service-worker setup failure and no storage problem was
 * found, so ordinary platform errors keep their own report.
 */
export function diagnoseBrowserSetup(
  facts: BrowserSetupFacts,
  failure: SetupFailure,
): BrowserSetupDiagnosis | null {
  const grouping = storageGrouping(facts.pageUrl, facts.engine);
  const base = { grouping };
  const serviceWorkerStage = failure.stage === "service-worker";
  const probeLine = probeEvidence(facts.writeProbe);
  const evidence = (...lines: Array<string | null>) => lines.filter((line): line is string => line !== null);

  if (!facts.secureContext) {
    return { ...base, cause: "insecure-context", certainty: "confirmed",
      title: "This address is not secure enough for Kandelo",
      explanation: `Browsers offer service workers and shared memory only on HTTPS pages and on local addresses such as localhost or 127.0.0.1. ${new URL(facts.pageUrl).origin} is neither, so Kandelo cannot start here.`,
      evidence: ["The page is not a secure context (window.isSecureContext is false)."],
      actions: grouping.alternateUrl ? ["alternate-address"] : [] };
  }
  if (!facts.serviceWorkerApi) {
    return { ...base, cause: "service-workers-unavailable", certainty: "confirmed",
      title: "Service workers are turned off in this window",
      explanation: "Kandelo needs a service worker, and this window does not offer one. A private window, a browser setting, an enterprise policy or an extension can turn service workers off. Kandelo cannot tell which one did.",
      evidence: ["navigator.serviceWorker is missing on a secure page."],
      actions: ["site-settings", "reload"] };
  }
  const script = facts.script;
  if (serviceWorkerStage && script !== null && script.outcome !== "ok") {
    const detail = script.outcome === "http-error" ? `The server answered HTTP ${script.status}.`
      : script.outcome === "not-javascript" ? `The server sent it as ${script.contentType || "an unknown type"}, not JavaScript.`
      : `The request failed: ${script.error}.`;
    return { ...base, cause: "service-worker-script", certainty: "confirmed",
      title: "Kandelo could not load its service worker script",
      explanation: `The browser needs ${facts.expectedScriptUrl ?? "the service worker script"} to start Kandelo, and that file did not load. This is a problem with the server or the network, not with this browser's storage.`,
      evidence: [detail], actions: ["reload"] };
  }
  if (facts.writeProbe?.outcome === "blocked") {
    return { ...base, cause: "storage-blocked", certainty: "confirmed",
      title: "This browser blocks storage for this site",
      explanation: "Kandelo stores its service worker and your computers in site data, and the browser refused access to it. Cookie and site-data settings, or an extension, can block it for this site.",
      evidence: evidence(probeLine), actions: ["site-settings", "reload"] };
  }
  const quotaError = quotaInChain(failure.chain);
  if (facts.writeProbe?.outcome === "quota-exceeded" || quotaError) {
    const ownShare = facts.estimate !== null && facts.estimate.quota > 0 ? facts.estimate.usage / facts.estimate.quota : null;
    const elsewhere = grouping.sharedAcrossPorts && ownShare !== null && ownShare < NEAR_QUOTA_FRACTION;
    const lines = evidence(
      quotaError ? "The failure was a storage quota error." : null,
      probeLine,
      ...usageEvidence(facts, grouping),
      elsewhere ? "Most of the space is therefore used by other addresses in the same group, such as other ports on this host." : null,
    );
    return { ...base, cause: "storage-full", certainty: quotaError ? "confirmed" : "likely",
      title: serviceWorkerStage ? "Storage for this site is likely full" : "Storage for this site is full",
      explanation: serviceWorkerStage
        ? "The browser would not install Kandelo's service worker, and it also refuses to store new data for this site. A full storage limit stops a service worker from installing in Firefox, so this is the likely cause."
        : "The browser refuses to store new data for this site, so Kandelo cannot save what it needs.",
      evidence: lines,
      actions: ["free-space", "site-settings", ...(grouping.alternateUrl ? ["alternate-address" as const] : []), "reload"] };
  }
  if (facts.writeProbe?.outcome === "failed") {
    return { ...base, cause: "storage-error", certainty: "likely",
      title: "This site's storage is not working",
      explanation: "A small test write failed with an error that does not mean full or blocked storage. Damaged site data can do this, for example after a crash, or after a newer version of the browser used this profile. Kandelo cannot repair it. Clearing this site's data in the browser's settings removes the damaged data, and with it every computer saved at this address.",
      evidence: evidence(probeLine),
      actions: ["site-settings", ...(grouping.alternateUrl ? ["alternate-address" as const] : []), "reload"] };
  }
  if (facts.fileSystem.outcome !== "ok") {
    return { ...base, cause: "file-storage-unavailable", certainty: "confirmed",
      title: "This window cannot store Kandelo computers",
      explanation: "Kandelo keeps computers in the browser's origin private file system, and this window refuses to open it. WebKit's private browsing storage, which Safari uses for private windows, refuses it this way; Kandelo cannot tell whether this is a private window. Try a regular window.",
      evidence: [facts.fileSystem.outcome === "unsupported"
        ? "navigator.storage.getDirectory is missing."
        : `navigator.storage.getDirectory() failed: ${facts.fileSystem.error}.`],
      actions: ["reload"] };
  }
  if (serviceWorkerStage && failure.chain.some(link => link.name === "CrossOriginIsolationError")) {
    return { ...base, cause: "isolation-unavailable", certainty: "likely",
      title: "This browser did not turn on cross-origin isolation",
      explanation: facts.framed
        ? "Kandelo needs cross-origin isolation to share memory between its workers. This page runs inside another page's frame, and a framed page is isolated only when the page around it is isolated and allows it. Open Kandelo in its own tab."
        : "Kandelo needs cross-origin isolation to share memory between its workers. Kandelo sends the headers that turn it on, but the page is still not isolated after a reload. An extension, security software that changes web traffic, or a browser setting can prevent it. Kandelo cannot tell which one did.",
      evidence: evidence(
        "window.crossOriginIsolated is false after the reload Kandelo requested.",
        facts.controllerScript ? `${facts.controllerScript} controls the page.` : null,
        facts.framed ? "The page runs inside a frame." : null,
      ),
      actions: ["reload"] };
  }
  if (serviceWorkerStage && failure.pendingWorker && failure.pendingWorker !== "missing") {
    const state = failure.pendingWorker;
    const stillRunning = state !== "not-controlling";
    const phase = state === "waiting" ? "waiting to replace the previous version" : state;
    return { ...base, cause: "service-worker-timeout", certainty: "confirmed",
      title: stillRunning ? "Kandelo's service worker took too long to start" : "Kandelo's service worker did not take control of this page",
      explanation: stillRunning
        ? `The browser was still ${phase} Kandelo's service worker when Kandelo stopped waiting. A slow disk or a busy computer can delay it. Try again.`
        : "Kandelo's service worker is running, and Kandelo asked it to take control of this page, but it did not. Reload the page.",
      evidence: [stillRunning
        ? `The service worker was still ${phase} when Kandelo stopped waiting.`
        : "The service worker was active, but navigator.serviceWorker.controller was still empty."],
      actions: ["reload"] };
  }
  if (nearQuota(facts.estimate)) {
    return { ...base, cause: "storage-nearly-full", certainty: "likely",
      title: "Storage for this site is nearly full",
      explanation: "This site has almost used its storage limit. Kandelo could not finish setting up, and low space can cause that.",
      evidence: evidence(...usageEvidence(facts, grouping), probeLine),
      actions: ["free-space", "site-settings", "reload"] };
  }
  if (!serviceWorkerStage) return null;
  return { ...base, cause: "unknown", certainty: "unknown",
    title: "Kandelo could not set up its service worker",
    explanation: "Kandelo's checks, listed below, did not find the cause. The browser's own message is below them.",
    evidence: evidence(probeLine, ...usageEvidence(facts, grouping)),
    actions: ["reload", "site-settings"] };
}

export interface StoragePreflightWarning {
  cause: "storage-full" | "storage-blocked" | "storage-nearly-full";
  /** The probe or the estimate observed the condition directly. */
  certainty: "confirmed";
  actions: BrowserSetupAction[];
  title: string;
  explanation: string;
  evidence: string[];
  grouping: StorageGrouping;
}

/** Warn before boot when storage refuses writes or is nearly full. */
export function storagePreflightWarning(facts: BrowserSetupFacts): StoragePreflightWarning | null {
  const grouping = storageGrouping(facts.pageUrl, facts.engine);
  const probeLine = probeEvidence(facts.writeProbe);
  const lines = (...extra: Array<string | null>) => extra.filter((line): line is string => line !== null);
  if (facts.writeProbe?.outcome === "blocked") {
    return { cause: "storage-blocked", certainty: "confirmed", actions: ["site-settings", "reload"], grouping, title: "This browser blocks storage for this site",
      explanation: "Kandelo cannot install its service worker or save computers while site data is blocked.",
      evidence: lines(probeLine) };
  }
  if (facts.writeProbe?.outcome === "quota-exceeded") {
    const ownShare = facts.estimate !== null && facts.estimate.quota > 0 ? facts.estimate.usage / facts.estimate.quota : null;
    const elsewhere = grouping.sharedAcrossPorts && ownShare !== null && ownShare < NEAR_QUOTA_FRACTION;
    return { cause: "storage-full", certainty: "confirmed",
      actions: ["free-space", "site-settings", ...(grouping.alternateUrl ? ["alternate-address" as const] : [])], grouping, title: "Storage for this site is full",
      explanation: "The browser refuses to store new data for this site. Kandelo may fail to install its service worker, and it cannot save computers, until space is freed.",
      evidence: lines(probeLine, ...usageEvidence(facts, grouping),
        elsewhere ? "Most of the space is therefore used by other addresses in the same group, such as other ports on this host." : null) };
  }
  if (nearQuota(facts.estimate)) {
    return { cause: "storage-nearly-full", certainty: "confirmed", actions: ["free-space", "site-settings"], grouping, title: "Storage for this site is nearly full",
      explanation: "Kandelo may be unable to save computers or downloads soon.",
      evidence: lines(...usageEvidence(facts, grouping)) };
  }
  return null;
}

/** `Name: message` without trailing sentence punctuation, so evidence
 * lines can end the sentence themselves. */
function describe(error: unknown): string {
  let text = String(error);
  if (error && typeof error === "object" && "name" in error) {
    const { name, message } = error as { name: unknown; message?: unknown };
    text = message ? `${String(name)}: ${String(message)}` : String(name);
  }
  return text.trim().replace(/[.\s]+$/, "");
}

function request<T>(operation: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    operation.onsuccess = () => resolve(operation.result);
    operation.onerror = () => reject(operation.error);
  });
}

function randomBytes(length: number): Uint8Array {
  // Browsers compress IndexedDB values, so the probe must be incompressible
  // to occupy its stated size. getRandomValues fills at most 64 KiB a call.
  const bytes = new Uint8Array(length);
  for (let offset = 0; offset < length; offset += 65536) {
    crypto.getRandomValues(bytes.subarray(offset, Math.min(length, offset + 65536)));
  }
  return bytes;
}

/**
 * Try to store `bytes` incompressible bytes and remove them again.
 *
 * WHY IndexedDB: with a full Firefox storage group, IndexedDB reports
 * QuotaExceededError, while OPFS reports UnknownError ("Could not create
 * actor") and Cache Storage reports NS_ERROR_FILE_NO_DEVICE_SPACE (observed
 * in Firefox 162). Chromium and WebKit report QuotaExceededError too.
 */
export async function probeStorageWrite(bytes = STORAGE_PROBE_BYTES): Promise<StorageWriteProbe> {
  if (typeof indexedDB === "undefined") return { outcome: "unavailable" };
  let database: IDBDatabase;
  try {
    const open = indexedDB.open(PROBE_DATABASE, 1);
    open.onupgradeneeded = () => { open.result.createObjectStore(PROBE_STORE); };
    database = await request(open);
  } catch (error) {
    const name = (error as { name?: unknown } | null)?.name;
    if (name === "SecurityError") return { outcome: "blocked", error: describe(error) };
    if (name === "QuotaExceededError") return { outcome: "quota-exceeded", bytes, error: describe(error) };
    return { outcome: "failed", error: describe(error) };
  }
  const key = crypto.randomUUID();
  const transact = (write: (store: IDBObjectStore) => void) => new Promise<void>((resolve, reject) => {
    const transaction = database.transaction(PROBE_STORE, "readwrite");
    write(transaction.objectStore(PROBE_STORE));
    transaction.oncomplete = () => resolve();
    transaction.onerror = transaction.onabort = () => reject(transaction.error);
  });
  try {
    await transact(store => { store.put(randomBytes(bytes), key); });
    return { outcome: "stored", bytes };
  } catch (error) {
    const name = (error as { name?: unknown } | null)?.name;
    if (name === "QuotaExceededError") return { outcome: "quota-exceeded", bytes, error: describe(error) };
    return { outcome: "failed", error: describe(error) };
  } finally {
    await transact(store => { store.delete(key); }).catch(() => {});
    database.close();
  }
}

const JAVASCRIPT_TYPE = /^(?:text|application)\/(?:javascript|ecmascript|x-javascript|x-ecmascript)\s*(?:;|$)/i;

export async function probeServiceWorkerScript(scriptUrl: string): Promise<ServiceWorkerScriptProbe> {
  let response: Response;
  try { response = await fetch(scriptUrl, { cache: "no-store", credentials: "same-origin" }); }
  catch (error) { return { outcome: "network-error", error: describe(error) }; }
  await response.body?.cancel().catch(() => {});
  if (!response.ok) return { outcome: "http-error", status: response.status };
  const contentType = response.headers.get("content-type") ?? "";
  if (!JAVASCRIPT_TYPE.test(contentType)) return { outcome: "not-javascript", contentType };
  return { outcome: "ok", status: response.status, contentType };
}

export interface CollectSetupFactsOptions {
  /** Absolute service worker script URL, when the failure involves it. */
  serviceWorkerUrl?: string;
  serviceWorkerScopeUrl?: string;
  /** Run the write probe (default true). */
  probeWrite?: boolean;
}

/** Gather the facts `diagnoseBrowserSetup` and the preflight read. */
export async function collectBrowserSetupFacts(options: CollectSetupFactsOptions = {}): Promise<BrowserSetupFacts> {
  const serviceWorkerApi = "serviceWorker" in navigator;
  let estimate: StorageEstimateFact | null = null;
  try {
    const result = await navigator.storage?.estimate?.();
    if (result && typeof result.usage === "number" && typeof result.quota === "number") {
      estimate = { usage: result.usage, quota: result.quota };
    }
  } catch { estimate = null; }
  let persisted: boolean | null = null;
  try { persisted = (await navigator.storage?.persisted?.()) ?? null; } catch { persisted = null; }
  let fileSystem: FileSystemProbe = { outcome: "unsupported" };
  if (typeof navigator.storage?.getDirectory === "function") {
    try { await navigator.storage.getDirectory(); fileSystem = { outcome: "ok" }; }
    catch (error) { fileSystem = { outcome: "failed", error: describe(error) }; }
  }
  let registrations: ServiceWorkerRegistrationFact[] | null = null;
  if (serviceWorkerApi) {
    try {
      registrations = (await navigator.serviceWorker.getRegistrations()).map(registration => ({
        scope: registration.scope,
        activeScript: registration.active?.scriptURL ?? null,
      }));
    } catch { registrations = null; }
  }
  return {
    pageUrl: location.href,
    engine: detectBrowserEngine(navigator.userAgent),
    secureContext: window.isSecureContext,
    crossOriginIsolated: window.crossOriginIsolated,
    framed: window.self !== window.top,
    serviceWorkerApi,
    controllerScript: serviceWorkerApi ? navigator.serviceWorker.controller?.scriptURL ?? null : null,
    estimate,
    persisted,
    writeProbe: options.probeWrite === false ? null : await probeStorageWrite(),
    fileSystem,
    script: options.serviceWorkerUrl && serviceWorkerApi ? await probeServiceWorkerScript(options.serviceWorkerUrl) : null,
    registrations,
    expectedScriptUrl: options.serviceWorkerUrl ?? null,
    expectedScopeUrl: options.serviceWorkerScopeUrl ?? null,
  };
}

/** Plain-text report of the facts, for the details view and bug reports. */
export function formatBrowserSetupFacts(facts: BrowserSetupFacts): string {
  const lines = [
    `page: ${facts.pageUrl}`,
    `engine: ${facts.engine}`,
    `secure context: ${facts.secureContext}`,
    `cross-origin isolated: ${facts.crossOriginIsolated}`,
    `framed: ${facts.framed}`,
    `service worker API: ${facts.serviceWorkerApi}`,
    `controller: ${facts.controllerScript ?? "none"}`,
    `storage estimate: ${facts.estimate ? `${facts.estimate.usage} of ${facts.estimate.quota} bytes` : "unavailable"}`,
    `persisted: ${facts.persisted ?? "unknown"}`,
    `write probe: ${facts.writeProbe === null ? "not run" : JSON.stringify(facts.writeProbe)}`,
    `file system: ${JSON.stringify(facts.fileSystem)}`,
    `script: ${facts.script === null ? "not checked" : JSON.stringify(facts.script)}`,
    `registrations: ${facts.registrations === null ? "unavailable" : JSON.stringify(facts.registrations)}`,
  ];
  return lines.join("\n");
}
