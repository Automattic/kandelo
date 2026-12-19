/**
 * Differential test: the Rust artifact policy (`crates/wasm-artifact`, through
 * `cargo xtask artifact-policy`) must report what the TypeScript policy in
 * `host/src/constants.ts` reports, for every artifact the TypeScript tests
 * judge.
 *
 * WHY: campaign F of the Rust port moves the fork-artifact contract into
 * Rust before the hosts switch to it. Until then both exist, and this test
 * keeps them from drifting. It records every call the imported test files make
 * to the TypeScript policy (through `vi.mock`), then replays the recorded
 * artifacts through the Rust policy and compares the results. Removal
 * condition: the hosts call the Rust policy and the TypeScript policy is
 * deleted (campaign F3).
 *
 * The built test programs under `examples/` join the corpus when they exist.
 * `KANDELO_ARTIFACT_POLICY_CORPUS` adds directories of built artifacts
 * (colon-separated), such as the shared program cache.
 */
import { describe, expect, it, vi } from "vitest";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { prepareRuntimeMetadataXtask } from "../../scripts/package-runtime-file";

type Mode = "inspect" | "contract" | "complete";

interface Recorded {
  /** The artifact, for one a test built in memory. */
  bytes?: Uint8Array;
  /** The artifact, for a built one read from disk. */
  path?: string;
  mode: Mode;
  options: Record<string, unknown>;
  failures?: string[];
  abiMarkerMissing?: boolean;
  complete?: boolean;
  threw?: string;
}

const recorded = vi.hoisted(() => [] as Recorded[]);

vi.mock("../src/constants", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/constants")>();
  const copy = (bytes: ArrayBuffer | Uint8Array) =>
    bytes instanceof Uint8Array ? bytes.slice() : new Uint8Array(bytes.slice(0));
  const wireOptions = (options: Record<string, unknown> = {}) => {
    const out: Record<string, unknown> = {};
    for (const [key, value] of Object.entries(options)) {
      if (value === undefined || value === null) continue;
      if (value instanceof Uint8Array) {
        out[key] = Buffer.from(value).toString("hex");
      } else if (value instanceof Set) {
        out[key] = [...value];
      } else {
        out[key] = value;
      }
    }
    return out;
  };
  function record<T>(
    bytes: ArrayBuffer | Uint8Array,
    mode: Mode,
    options: Record<string, unknown> | undefined,
    run: () => T,
    store: (entry: Recorded, result: T) => void,
  ): T {
    const entry: Recorded = { bytes: copy(bytes), mode, options: wireOptions(options) };
    recorded.push(entry);
    try {
      const result = run();
      store(entry, result);
      return result;
    } catch (error) {
      entry.threw = error instanceof Error ? error.message : String(error);
      throw error;
    }
  }
  return {
    ...actual,
    inspectWasmArtifactPolicy: (bytes: ArrayBuffer, options?: Record<string, unknown>) =>
      record(bytes, "inspect", options, () => actual.inspectWasmArtifactPolicy(bytes, options), (entry, result) => {
        entry.failures = result.failures;
        entry.abiMarkerMissing = result.abiMarkerMissing;
      }),
    describeWasmArtifactPolicyFailures: (bytes: ArrayBuffer, options?: Record<string, unknown>) =>
      record(bytes, "inspect", options, () => actual.inspectWasmArtifactPolicy(bytes, options), (entry, result) => {
        entry.failures = result.failures;
        entry.abiMarkerMissing = result.abiMarkerMissing;
      }).failures,
    describeWasmForkArtifactContractFailures: (bytes: ArrayBuffer) =>
      record(bytes, "contract", undefined, () => actual.describeWasmForkArtifactContractFailures(bytes), (entry, result) => {
        entry.failures = result;
      }),
    wasmHasCompleteForkInstrumentation: (bytes: ArrayBuffer) =>
      record(bytes, "complete", undefined, () => actual.wasmHasCompleteForkInstrumentation(bytes), (entry, result) => {
        entry.complete = result;
      }),
  };
});

// The corpus: these files' artifacts and options are recorded as they run.
import "./wasm-binary-parse.test";
import "./abi-contract-digest.test";
import "./fork-artifact-gc-types.test";
import "./fork-tables-extension.test";
import "./wasm-function-imports.test";
import "./wasm-stack-capture.test";
import { ABI_VERSION } from "../src/generated/abi";

const repoRoot = resolve(import.meta.dirname, "../..");
// A program cache holds gigabytes of artifacts; each is read and judged twice.
const CORPUS_TIMEOUT_MS = 30 * 60_000;

function* builtArtifacts(directory: string): Generator<string> {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) {
      yield* builtArtifacts(path);
    } else if (entry.isFile() && (entry.name.endsWith(".wasm") || entry.name.endsWith(".so"))) {
      yield path;
    }
  }
}

function corpusDirectories(): string[] {
  const extra = (process.env.KANDELO_ARTIFACT_POLICY_CORPUS ?? "")
    .split(":")
    .filter((directory) => directory.length > 0);
  return [join(repoRoot, "examples"), ...extra].filter(
    (directory) => existsSync(directory) && statSync(directory).isDirectory(),
  );
}

/** Messages that quote the reader's own parse error compare on their prefix. */
function comparable(failures: readonly string[]): string[] {
  const prefixes = [
    "cannot validate ABI 43 fork-artifact contract: ",
    "cannot validate required program extensions: ",
  ];
  return failures.map((failure) =>
    prefixes.find((prefix) => failure.startsWith(prefix)) ?? failure
  );
}

describe("Rust artifact policy parity", () => {
  it("records the TypeScript verdicts on built artifacts", async () => {
    // The unrecorded functions: built artifacts are recorded by path, so a
    // large corpus is never held in memory.
    const actual = await vi.importActual<typeof import("../src/constants")>("../src/constants");
    for (const directory of corpusDirectories()) {
      for (const path of builtArtifacts(directory)) {
        const bytes = new Uint8Array(readFileSync(path));
        if (bytes.length < 8 || bytes[0] !== 0 || bytes[1] !== 0x61) continue;
        const options = { expectedAbi: ABI_VERSION };
        let inspection;
        try {
          inspection = actual.inspectWasmArtifactPolicy(bytes.buffer, options);
        } catch (error) {
          recorded.push({ path, mode: "inspect", options, threw: String(error) });
          continue;
        }
        recorded.push({
          path,
          mode: "inspect",
          options,
          failures: inspection.failures,
          abiMarkerMissing: inspection.abiMarkerMissing,
        });
        recorded.push({
          path,
          mode: "contract",
          options: {},
          failures: actual.describeWasmForkArtifactContractFailures(bytes.buffer),
        });
        recorded.push({
          path,
          mode: "complete",
          options: {},
          complete: actual.wasmHasCompleteForkInstrumentation(bytes.buffer),
        });
      }
    }
  }, CORPUS_TIMEOUT_MS);

  it("reports the same failures as the TypeScript policy for every recorded artifact", () => {
    const cases = recorded.filter((entry) => entry.threw === undefined || entry.mode === "inspect");
    expect(cases.length).toBeGreaterThan(50);

    const directory = mkdtempSync(join(tmpdir(), "kandelo-artifact-parity-"));
    try {
      const paths = new Map<string, string>();
      const requests = cases.map((entry) => {
        if (entry.bytes === undefined) {
          return { path: entry.path!, mode: entry.mode, options: entry.options };
        }
        const digest = createHash("sha256").update(entry.bytes).digest("hex");
        let path = paths.get(digest);
        if (path === undefined) {
          path = join(directory, `${digest}.wasm`);
          writeFileSync(path, entry.bytes);
          paths.set(digest, path);
        }
        return { path, mode: entry.mode, options: entry.options };
      });
      const requestFile = join(directory, "requests.json");
      writeFileSync(requestFile, JSON.stringify(requests));
      const output = execFileSync(
        prepareRuntimeMetadataXtask(repoRoot),
        ["artifact-policy", "--requests", requestFile],
        { cwd: repoRoot, encoding: "utf8", maxBuffer: 256 * 1024 * 1024 },
      );
      const results = JSON.parse(output) as Array<{
        failures?: string[];
        abiMarkerMissing?: boolean;
        complete?: boolean;
      }>;
      expect(results).toHaveLength(cases.length);

      const mismatches: string[] = [];
      cases.forEach((entry, index) => {
        const rust = results[index]!;
        const label = `${requests[index]!.path} ${entry.mode} ${JSON.stringify(entry.options)}`;
        if (entry.threw !== undefined) {
          // TypeScript threw on a malformed module; Rust must refuse it.
          if ((rust.failures ?? []).length === 0) {
            mismatches.push(`${label}: TypeScript threw "${entry.threw}", Rust accepted it`);
          }
          return;
        }
        if (entry.mode === "complete") {
          if (rust.complete !== entry.complete) {
            mismatches.push(`${label}: complete ${entry.complete} vs Rust ${rust.complete}`);
          }
          return;
        }
        const ts = JSON.stringify(comparable(entry.failures ?? []));
        const rs = JSON.stringify(comparable(rust.failures ?? []));
        if (ts !== rs) {
          mismatches.push(`${label}:\n  TypeScript ${ts}\n  Rust       ${rs}`);
        }
        if (entry.mode === "inspect" && rust.abiMarkerMissing !== entry.abiMarkerMissing) {
          mismatches.push(
            `${label}: abiMarkerMissing ${entry.abiMarkerMissing} vs Rust ${rust.abiMarkerMissing}`,
          );
        }
      });
      const built = new Set(cases.flatMap((entry) => entry.path === undefined ? [] : [entry.path]));
      console.log(
        `artifact policy parity: ${cases.length} verdicts, ${paths.size} test-built and ${built.size} built artifacts`,
      );
      expect(mismatches, mismatches.slice(0, 20).join("\n")).toEqual([]);
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  }, CORPUS_TIMEOUT_MS);
});
