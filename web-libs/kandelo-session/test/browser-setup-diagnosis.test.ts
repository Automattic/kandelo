import { describe, expect, it } from "vitest";

import {
  STORAGE_PROBE_BYTES,
  CrossOriginIsolationError,
  ServiceWorkerControlTimeoutError,
  ServiceWorkerSetupError,
  describeSetupFailure,
  detectBrowserEngine,
  diagnoseBrowserSetup,
  errorChain,
  formatStorageBytes,
  setupFailureStage,
  storageGrouping,
  storagePreflightWarning,
  type BrowserSetupFacts,
} from "../src/browser-setup-diagnosis";

const SCRIPT = "http://127.0.0.1:5192/service-worker.js";
const SCOPE = "http://127.0.0.1:5192/";
const MiB = 1024 * 1024;

function facts(change: Partial<BrowserSetupFacts> = {}): BrowserSetupFacts {
  return {
    pageUrl: "http://127.0.0.1:5192/?computer=x",
    engine: "firefox",
    secureContext: true,
    crossOriginIsolated: false,
    framed: false,
    serviceWorkerApi: true,
    controllerScript: null,
    estimate: { usage: 0, quota: 10 * MiB },
    persisted: false,
    writeProbe: { outcome: "stored", bytes: STORAGE_PROBE_BYTES },
    fileSystem: { outcome: "ok" },
    script: { outcome: "ok", status: 200, contentType: "text/javascript" },
    registrations: [],
    expectedScriptUrl: SCRIPT,
    expectedScopeUrl: SCOPE,
    ...change,
  };
}

// The rejection Firefox gives for a full storage group and for HTTP 404.
const FIREFOX_INSTALL_ERROR = {
  name: "TypeError",
  message: `ServiceWorker script at ${SCRIPT} for scope ${SCOPE} encountered an error during installation.`,
};
const swFailure = { stage: "service-worker" as const, chain: [{ name: "ServiceWorkerSetupError", message: FIREFOX_INSTALL_ERROR.message }, FIREFOX_INSTALL_ERROR] };

describe("diagnoseBrowserSetup", () => {
  it("names a full Firefox group filled by another port as the likely cause", () => {
    const diagnosis = diagnoseBrowserSetup(facts({
      writeProbe: { outcome: "quota-exceeded", bytes: STORAGE_PROBE_BYTES, error: "QuotaExceededError: The current transaction exceeded its quota limitations." },
    }), swFailure)!;
    expect(diagnosis.cause).toBe("storage-full");
    expect(diagnosis.certainty).toBe("likely");
    expect(diagnosis.title).toBe("Storage for this site is likely full");
    expect(diagnosis.evidence.join("\n")).toContain("1.0 MiB test write was refused");
    expect(diagnosis.evidence.join("\n")).toContain("uses 0 B of a 10.0 MiB limit");
    expect(diagnosis.evidence.join("\n")).toContain("other addresses in the same group");
    expect(diagnosis.actions).toEqual(["free-space", "site-settings", "alternate-address", "reload"]);
    expect(diagnosis.grouping.sharedAcrossPorts).toBe(true);
    expect(diagnosis.grouping.alternateUrl).toBe("http://localhost:5192/");
  });

  it("does not blame other addresses when this address holds the space", () => {
    const diagnosis = diagnoseBrowserSetup(facts({
      estimate: { usage: 10 * MiB - 100, quota: 10 * MiB },
      writeProbe: { outcome: "quota-exceeded", bytes: STORAGE_PROBE_BYTES, error: "QuotaExceededError: x" },
    }), swFailure)!;
    expect(diagnosis.cause).toBe("storage-full");
    expect(diagnosis.evidence.join("\n")).not.toContain("other addresses");
  });

  it("confirms the cause when the failure itself is a quota error", () => {
    const diagnosis = diagnoseBrowserSetup(facts(), {
      stage: "other",
      chain: [{ name: "Error", message: "creating computer" }, { name: "QuotaExceededError", message: "Quota exceeded." }],
    })!;
    expect(diagnosis.cause).toBe("storage-full");
    expect(diagnosis.certainty).toBe("confirmed");
    expect(diagnosis.title).toBe("Storage for this site is full");
  });

  it("checks the script before blaming storage for the same Firefox message", () => {
    const diagnosis = diagnoseBrowserSetup(facts({
      script: { outcome: "http-error", status: 404 },
      writeProbe: { outcome: "quota-exceeded", bytes: STORAGE_PROBE_BYTES, error: "QuotaExceededError: x" },
    }), swFailure)!;
    expect(diagnosis.cause).toBe("service-worker-script");
    expect(diagnosis.certainty).toBe("confirmed");
    expect(diagnosis.evidence).toEqual(["The server answered HTTP 404."]);
  });

  it("reports a script served with a non-JavaScript type", () => {
    const diagnosis = diagnoseBrowserSetup(facts({ script: { outcome: "not-javascript", contentType: "text/html" } }), swFailure)!;
    expect(diagnosis.cause).toBe("service-worker-script");
    expect(diagnosis.evidence[0]).toContain("text/html");
  });

  it("reports an insecure address before anything else", () => {
    const diagnosis = diagnoseBrowserSetup(facts({ pageUrl: "http://192.168.1.20:5191/", secureContext: false, serviceWorkerApi: false }), swFailure)!;
    expect(diagnosis.cause).toBe("insecure-context");
    expect(diagnosis.actions).toEqual([]);
  });

  it("does not guess which setting turned service workers off", () => {
    const diagnosis = diagnoseBrowserSetup(facts({ serviceWorkerApi: false }), swFailure)!;
    expect(diagnosis.cause).toBe("service-workers-unavailable");
    expect(diagnosis.explanation).toContain("cannot tell which one");
  });

  it("reports blocked site data", () => {
    const diagnosis = diagnoseBrowserSetup(facts({ writeProbe: { outcome: "blocked", error: "SecurityError: IDBFactory.open: The operation is insecure" } }), swFailure)!;
    expect(diagnosis.cause).toBe("storage-blocked");
    expect(diagnosis.certainty).toBe("confirmed");
  });

  it("reports a window whose origin private file system will not open", () => {
    const diagnosis = diagnoseBrowserSetup(facts({
      fileSystem: { outcome: "failed", error: "UnknownError: The operation failed for an unknown transient reason (e.g. out of memory)." },
    }), { stage: "other", chain: [{ name: "Error", message: "Opening browser computer storage (navigator.storage.getDirectory) failed" }] })!;
    expect(diagnosis.cause).toBe("file-storage-unavailable");
    expect(diagnosis.certainty).toBe("confirmed");
    expect(diagnosis.explanation).toContain("cannot tell whether this is a private window");
  });

  it("calls nearly full storage likely, not confirmed", () => {
    const diagnosis = diagnoseBrowserSetup(facts({ estimate: { usage: 95 * MiB, quota: 100 * MiB } }), swFailure)!;
    expect(diagnosis.cause).toBe("storage-nearly-full");
    expect(diagnosis.certainty).toBe("likely");
  });

  it("admits when no check found the cause", () => {
    const diagnosis = diagnoseBrowserSetup(facts({ controllerScript: SCRIPT }), swFailure)!;
    expect(diagnosis.cause).toBe("unknown");
    expect(diagnosis.certainty).toBe("unknown");
    expect(diagnosis.explanation).not.toMatch(/can store data/);
  });

  it("reports storage that fails for a reason other than a full or blocked store", () => {
    const error = "UnknownError: The operation failed for reasons unrelated to the database itself";
    for (const failure of [swFailure, { stage: "other" as const, chain: [{ name: "Error", message: "open failed" }] }]) {
      const diagnosis = diagnoseBrowserSetup(facts({ writeProbe: { outcome: "failed", error } }), failure)!;
      expect(diagnosis.cause).toBe("storage-error");
      expect(diagnosis.certainty).toBe("likely");
      expect(diagnosis.evidence.join("\n")).toContain(error);
      expect(diagnosis.explanation).toContain("every computer saved at this address");
      expect(diagnosis.actions).toEqual(["site-settings", "alternate-address", "reload"]);
    }
  });

  it("names missing cross-origin isolation, and a frame when there is one", () => {
    const failure = describeSetupFailure(new ServiceWorkerSetupError(new CrossOriginIsolationError("not isolated")));
    const own = diagnoseBrowserSetup(facts({ controllerScript: SCRIPT }), failure)!;
    expect(own.cause).toBe("isolation-unavailable");
    expect(own.evidence).toContain(`${SCRIPT} controls the page.`);
    expect(own.explanation).toContain("Kandelo cannot tell which one did");
    const framed = diagnoseBrowserSetup(facts({ controllerScript: SCRIPT, framed: true }), failure)!;
    expect(framed.explanation).toContain("Open Kandelo in its own tab");
    expect(framed.evidence).toContain("The page runs inside a frame.");
  });

  it("says where Kandelo's worker stood when setup stopped waiting", () => {
    const timeout = (pending: "installing" | "not-controlling" | "missing") =>
      describeSetupFailure(new ServiceWorkerSetupError(new ServiceWorkerControlTimeoutError("timed out", pending)));
    const installing = diagnoseBrowserSetup(facts(), timeout("installing"))!;
    expect(installing.cause).toBe("service-worker-timeout");
    expect(installing.certainty).toBe("confirmed");
    expect(installing.evidence).toEqual(["The service worker was still installing when Kandelo stopped waiting."]);
    expect(diagnoseBrowserSetup(facts(), timeout("not-controlling"))!.title).toBe("Kandelo's service worker did not take control of this page");
    expect(diagnoseBrowserSetup(facts({ controllerScript: SCRIPT }), timeout("missing"))!.cause).toBe("unknown");
    // A full store explains a slow install better than the timeout does.
    expect(diagnoseBrowserSetup(facts({ writeProbe: { outcome: "quota-exceeded", bytes: STORAGE_PROBE_BYTES, error: "QuotaExceededError" } }), timeout("installing"))!.cause).toBe("storage-full");
  });

  it("leaves other setup failures to their own message", () => {
    expect(diagnoseBrowserSetup(facts(), { stage: "other", chain: [{ name: "Error", message: "ABI mismatch" }] })).toBeNull();
  });
});

describe("storagePreflightWarning", () => {
  it("warns before boot when the write probe is refused", () => {
    const warning = storagePreflightWarning(facts({ writeProbe: { outcome: "quota-exceeded", bytes: STORAGE_PROBE_BYTES, error: "QuotaExceededError: x" } }))!;
    expect(warning.cause).toBe("storage-full");
    expect(warning.actions).toContain("free-space");
  });

  it("warns when this address nearly fills its quota", () => {
    expect(storagePreflightWarning(facts({ estimate: { usage: 91, quota: 100 } }))?.cause).toBe("storage-nearly-full");
  });

  it("stays quiet when storage is healthy or the probe did not run", () => {
    expect(storagePreflightWarning(facts())).toBeNull();
    expect(storagePreflightWarning(facts({ writeProbe: null }))).toBeNull();
  });
});

describe("storageGrouping", () => {
  it("explains Firefox's per-host grouping for an IP address", () => {
    const grouping = storageGrouping("http://127.0.0.1:5191/", "firefox");
    expect(grouping.sharedAcrossPorts).toBe(true);
    expect(grouping.explanation).toContain("every port of 127.0.0.1");
    expect(grouping.alternateUrl).toBe("http://localhost:5191/");
  });

  it("offers 127.0.0.1 from localhost and nothing for a public host", () => {
    expect(storageGrouping("http://localhost:5192/a/?x=1#y", "firefox").alternateUrl).toBe("http://127.0.0.1:5192/a/");
    expect(storageGrouping("https://kandelo.example/", "firefox").alternateUrl).toBeNull();
  });

  it("describes per-origin storage in Chromium and WebKit", () => {
    for (const engine of ["chromium", "webkit"] as const) {
      const grouping = storageGrouping("http://127.0.0.1:5191/", engine);
      expect(grouping.sharedAcrossPorts).toBe(false);
      expect(grouping.explanation).toContain("http://127.0.0.1:5191 has its own space");
    }
  });
});

describe("failure helpers", () => {
  it("marks service-worker failures through their cause chain", () => {
    const original = new TypeError(FIREFOX_INSTALL_ERROR.message);
    const marked = new Error("outer", { cause: new ServiceWorkerSetupError(original) });
    expect(setupFailureStage(marked)).toBe("service-worker");
    expect(setupFailureStage(original)).toBe("other");
    expect(errorChain(marked).map(link => link.name)).toEqual(["Error", "ServiceWorkerSetupError", "TypeError"]);
  });

  it("formats sizes and recognizes engines", () => {
    expect(formatStorageBytes(0)).toBe("0 B");
    expect(formatStorageBytes(10 * MiB)).toBe("10.0 MiB");
    expect(formatStorageBytes(1536 * MiB)).toBe("1.5 GiB");
    expect(detectBrowserEngine("Mozilla/5.0 (Macintosh) Gecko/20100101 Firefox/162.0")).toBe("firefox");
    expect(detectBrowserEngine("Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko) Chrome/160.0 Safari/537.36")).toBe("chromium");
    expect(detectBrowserEngine("Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/160.0 Safari/537.36")).toBe("chromium");
    expect(detectBrowserEngine("Mozilla/5.0 (iPhone) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/160.0 Mobile/15E148 Safari/604.1")).toBe("webkit");
    expect(detectBrowserEngine("Mozilla/5.0 AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Safari/605.1.15")).toBe("webkit");
  });
});
