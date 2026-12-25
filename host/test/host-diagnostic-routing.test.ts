import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { formatErrorSummary, formatHostErrorDiagnostic } from "../src/host-diagnostic";
import {
  initializeBrowserCorsProxyForWorker,
} from "../src/browser-kernel-protocol";
import type {
  BrowserCorsProxyConfig,
} from "../src/networking/browser-cors-proxy";
import {
  createBrowserLazyFetcher,
} from "../src/vfs/browser-lazy-fetcher";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");

const entries = [
  ["Node", join(repoRoot, "host/src/node-kernel-worker-entry.ts")],
  ["browser", join(repoRoot, "host/src/browser-kernel-worker-entry.ts")],
] as const;
const processWorkerSource = readFileSync(
  join(repoRoot, "host/src/worker-main.ts"),
  "utf8",
);

describe("bounded host failure causes", () => {
  it("preserves the underlying allocation refusal before its stack", () => {
    const cause = new RangeError("Out of memory");
    const detail = formatHostErrorDiagnostic(new Error("kernel export failed", { cause }));
    expect(detail).toContain("kernel export failed\nCaused by: RangeError: Out of memory");
    expect(detail).toContain("RangeError: Out of memory\n    at ");
  });

  it("names a DOMException whose message is generic and whose stack is empty", () => {
    const failure = new DOMException(
      "The operation failed for an unknown transient reason (e.g. out of memory).", "UnknownError",
    );
    // WebKit gives OPFS DOMExceptions an empty stack; model that here.
    Object.defineProperty(failure, "stack", { value: "" });
    expect(formatHostErrorDiagnostic(failure)).toBe(
      "UnknownError: The operation failed for an unknown transient reason (e.g. out of memory).",
    );
  });

  it("summarizes the cause chain on one line without repeating a quoted cause", () => {
    const cause = new DOMException("The quota has been exceeded.", "QuotaExceededError");
    const quoted = new Error(`Writing a.json failed: ${formatErrorSummary(cause)}`, { cause });
    expect(formatErrorSummary(quoted)).toBe("Writing a.json failed: QuotaExceededError: The quota has been exceeded.");
    const unquoted = new Error("boot failed", { cause: new TypeError("bad input") });
    expect(formatErrorSummary(unquoted)).toBe("boot failed; caused by: TypeError: bad input");
    expect(formatErrorSummary("plain")).toBe("plain");
  });

  it("bounds deep or cyclic cause graphs", () => {
    const failure = new Error("x".repeat(10000));
    failure.cause = failure;
    expect(formatHostErrorDiagnostic(failure).length).toBeLessThanOrEqual(6144);
    expect(formatHostErrorDiagnostic(new Error("outer", { cause: undefined }))).toContain("Caused by: undefined");
  });

  it("does not invoke a cause accessor", () => {
    const failure = new Error("original failure");
    const getter = vi.fn(() => { throw new Error("must not run"); });
    Object.defineProperty(failure, "cause", { get: getter });
    expect(formatHostErrorDiagnostic(failure)).toContain("original failure");
    expect(getter).not.toHaveBeenCalled();
  });

  it("does not let an unreadable error prevent terminal containment", () => {
    const failure = new Error();
    Object.defineProperty(failure, "message", { get() { throw new Error("unreadable"); } });
    expect(formatHostErrorDiagnostic(failure)).toBe("host failure could not be formatted");
  });
});

describe.each(entries)("%s kernel-worker diagnostic routing", (_name, path) => {
  const source = readFileSync(path, "utf8");

  it("reserves stderr protocol messages for the kernel's real onStderr bytes", () => {
    const stderrPosts = source.match(/type:\s*"stderr"/g) ?? [];
    expect(stderrPosts).toHaveLength(1);
    expect(source).toMatch(/onStderr:[\s\S]{0,160}type:\s*"stderr"/);
  });

  it("routes lifecycle, protocol, exec, main Worker and thread failures as host diagnostics", () => {
    for (const diagnosticSource of [
      "worker protocol",
      "exec post-commit transition",
    ]) {
      expect(source).toContain(`source: "${diagnosticSource}"`);
    }
    expect(source).toContain("reportHostDiagnostic({");
    // The Workers' failures come from the shared listeners.
    expect(source).toMatch(/programWorkerEvents<ProcessInfo>\(\{[\s\S]*?reportDiagnostic: reportHostDiagnostic,/);
    expect(source).toMatch(/new ThreadWorkers<ProcessInfo>\(\{[\s\S]*?reportDiagnostic: reportHostDiagnostic,/);
  });

  it("does not classify an ordinary nonzero process exit as a host failure", () => {
    expect(source).not.toContain("nonzero process exit");
    expect(source).not.toContain("reportedNonzeroProcessExits");
    expect(source).not.toContain("-> forcing exit");
  });

  it("wires a poisoned shared kernel instance to definitive worker teardown", () => {
    expect(source).toMatch(
      /\bfunction\s+terminatePoisonedKernelWorker\s*\(\s*error:\s*Error\s*\)/,
    );
    expect(source).toMatch(
      /\bonKernelFatal:\s*terminatePoisonedKernelWorker\b/,
    );
    expect(source).toMatch(
      /post\(\{\s*type:\s*"kernel_fatal",\s*error:\s*detail\s*\}\)/,
    );
  });
});

it("does not log an ordinary process exit from the process worker", () => {
  expect(processWorkerSource).not.toContain("_start() returned, exitCode=");
});

it("binds one validated worker-owned proxy config to networking and lazy VFS", async () => {
  const fetchImpl = vi.fn(async () => new Response("artifact"));
  let lazyConfig: BrowserCorsProxyConfig | undefined;
  type CapturedTlsOptions = {
    corsProxy?: BrowserCorsProxyConfig;
    onCorsProxyDiagnostic?: (message: string) => void;
  };
  let tlsOptions: CapturedTlsOptions | undefined;
  const reports: Array<{
    diagnostic: { pid: number; source: string; message: string };
    level: "warn";
  }> = [];
  const sourceAllowedNames = ["Accept", "content-type", "Accept"];
  const sourceConfig = {
    url: "https://proxy.example/?",
    allowedRequestHeaderNames: sourceAllowedNames,
    allowAnonymousGetHeaderOmission: true,
  };

  const bindings = initializeBrowserCorsProxyForWorker(sourceConfig, {
    useLazyFetcher: true,
    createLazyFetcher: (config: BrowserCorsProxyConfig) => {
      lazyConfig = config;
      return createBrowserLazyFetcher(config, {
        fetchImpl,
        runtimeUrl: "https://demo.example/worker.js",
      });
    },
    createTlsBackend: (options: CapturedTlsOptions) => {
      tlsOptions = options;
      return { kind: "tls backend" };
    },
    reportHostDiagnostic: (
      diagnostic: { pid: number; source: string; message: string },
      level: "warn",
    ) => reports.push({ diagnostic, level }),
  });
  sourceConfig.url = "https://mutated.example/?";
  sourceAllowedNames.splice(0, sourceAllowedNames.length, "x-mutated");

  const workerCorsProxy = bindings.corsProxy!;
  expect(workerCorsProxy).toEqual({
    url: "https://proxy.example/?",
    allowedRequestHeaderNames: ["Accept", "content-type", "Accept"],
    allowAnonymousGetHeaderOmission: true,
  });
  expect(Object.isFrozen(workerCorsProxy)).toBe(true);
  expect(Object.isFrozen(workerCorsProxy.allowedRequestHeaderNames)).toBe(
    true,
  );
  expect(lazyConfig).toBe(workerCorsProxy);
  expect(tlsOptions?.corsProxy).toBe(workerCorsProxy);

  await bindings.lazyFetcher!("https://releases.example/artifact.tar.gz");
  expect(fetchImpl).toHaveBeenCalledWith(
    "https://proxy.example/?https://releases.example/artifact.tar.gz",
    // An external proxy gets no browser credentials and only the
    // application's origin as Referer (docs/browser-support.md).
    { credentials: "omit", referrerPolicy: "strict-origin", headers: new Headers() },
  );

  tlsOptions?.onCorsProxyDiagnostic?.("omitted x-unsupported");
  expect(reports).toEqual([{
    diagnostic: {
      pid: 0,
      source: "browser CORS proxy",
      message: "omitted x-unsupported",
    },
    level: "warn",
  }]);
});

it("rejects malformed worker-side proxy data before binding consumers", () => {
  const createLazyFetcher = vi.fn();
  const createTlsBackend = vi.fn();

  expect(() => initializeBrowserCorsProxyForWorker({
    url: "file:///tmp/not-a-proxy",
    allowedRequestHeaderNames: ["accept"],
    allowAnonymousGetHeaderOmission: true,
  }, {
    useLazyFetcher: true,
    createLazyFetcher,
    createTlsBackend,
    reportHostDiagnostic: vi.fn(),
  })).toThrow("browser CORS proxy URL must be an HTTP(S) URL");
  expect(createLazyFetcher).not.toHaveBeenCalled();
  expect(createTlsBackend).not.toHaveBeenCalled();
});
