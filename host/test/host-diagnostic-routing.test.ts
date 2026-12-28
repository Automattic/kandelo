import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { formatErrorSummary, formatHostErrorDiagnostic } from "../src/host-diagnostic";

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

  it("leaves stderr protocol messages to the shared start", () => {
    expect(source).not.toMatch(/type:\s*"stderr"/);
  });

  it("routes protocol failures as host diagnostics", () => {
    // Those of programs come from the shared program runtime.
    expect(source).toMatch(/reportHostDiagnostic\(\{\s*pid: 0,\s*source: "worker protocol",/);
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
    expect(source).toMatch(/\bfatal:\s*terminatePoisonedKernelWorker\b/);
    expect(source).toMatch(
      /post\(\{\s*type:\s*"kernel_fatal",\s*error:\s*detail\s*\}\)/,
    );
  });
});

it("reserves stderr protocol messages for the kernel's real onStderr bytes", () => {
  const start = readFileSync(join(repoRoot, "host/src/start-computer.ts"), "utf8");
  expect(start.match(/type:\s*"stderr"/g)).toHaveLength(1);
  expect(start).toMatch(/onStderr:[\s\S]{0,160}type:\s*"stderr"/);
  expect(start).toMatch(/\bonKernelFatal:\s*platform\.fatal\b/);
});

it("does not log an ordinary process exit from the process worker", () => {
  expect(processWorkerSource).not.toContain("_start() returned, exitCode=");
});
