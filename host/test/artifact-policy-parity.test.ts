/**
 * Differential test: the fork-artifact contract in Rust
 * (`crates/wasm-artifact`, through `cargo xtask artifact-policy`) must report
 * what the copy in `host/src/constants.ts` reports, for every artifact the
 * TypeScript tests judge.
 *
 * WHY: Rust judges programs, and the TypeScript dynamic linker still judges
 * libraries. This test keeps the two from drifting. It records every artifact
 * the imported test files judge (through `vi.mock`), then compares both
 * answers. Removal condition: the dynamic linker asks the Rust reader and the
 * TypeScript copy is deleted.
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

type Bytes = ArrayBuffer | Uint8Array;

const recorded = vi.hoisted(() => new Set<Uint8Array>());
const record = vi.hoisted(() => <Rest extends unknown[], T>(judge: (bytes: Bytes, ...rest: Rest) => T) =>
  (bytes: Bytes, ...rest: Rest): T => {
    recorded.add(new Uint8Array(bytes as ArrayBuffer).slice());
    return judge(bytes, ...rest);
  });

vi.mock("../src/constants", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/constants")>();
  return {
    ...actual,
    describeWasmForkArtifactContractFailures: record(actual.describeWasmForkArtifactContractFailures as (bytes: Bytes) => string[]),
  };
});
vi.mock("./support/artifact-policy", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./support/artifact-policy")>();
  return {
    inspectArtifact: record(actual.inspectArtifact),
    artifactPolicyFailures: record(actual.artifactPolicyFailures),
    hasCompleteForkInstrumentation: record(actual.hasCompleteForkInstrumentation),
  };
});

// The corpus: these files' artifacts are recorded as they run.
import "./wasm-binary-parse.test";
import "./fork-artifact-gc-types.test";
import "./fork-tables-extension.test";
import "./wasm-function-imports.test";
import "./wasm-stack-capture.test";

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
  const prefix = "cannot validate ABI 43 fork-artifact contract: ";
  return failures.map((failure) => failure.startsWith(prefix) ? prefix : failure);
}

describe("Rust fork-artifact contract parity", () => {
  it("reports the same failures as the TypeScript contract for every recorded artifact", async () => {
    const { describeWasmForkArtifactContractFailures } =
      await vi.importActual<typeof import("../src/constants")>("../src/constants");
    const directory = mkdtempSync(join(tmpdir(), "kandelo-artifact-parity-"));
    try {
      const paths = new Set<string>();
      for (const bytes of recorded) {
        const path = join(directory, `${createHash("sha256").update(bytes).digest("hex")}.wasm`);
        writeFileSync(path, bytes);
        paths.add(path);
      }
      const testBuilt = paths.size;
      expect(testBuilt).toBeGreaterThan(50);
      for (const corpus of corpusDirectories()) {
        for (const path of builtArtifacts(corpus)) {
          if (readFileSync(path).subarray(0, 4).equals(Buffer.from("\0asm"))) paths.add(path);
        }
      }
      const cases = [...paths];
      const results = JSON.parse(execFileSync(
        prepareRuntimeMetadataXtask(repoRoot),
        ["artifact-policy", "--requests", "-"],
        {
          cwd: repoRoot, encoding: "utf8", maxBuffer: 256 * 1024 * 1024,
          input: JSON.stringify(cases.map((path) => ({ path, mode: "contract" }))),
        },
      )) as Array<{ failures: string[] }>;
      expect(results).toHaveLength(cases.length);

      const mismatches = cases.flatMap((path, index) => {
        const ts = JSON.stringify(comparable(
          describeWasmForkArtifactContractFailures(Uint8Array.from(readFileSync(path)).buffer)));
        const rs = JSON.stringify(comparable(results[index]!.failures));
        return ts === rs ? [] : [`${path}:\n  TypeScript ${ts}\n  Rust       ${rs}`];
      });
      console.log(`fork contract parity: ${testBuilt} test-built and ${cases.length - testBuilt} built artifacts`);
      expect(mismatches, mismatches.slice(0, 20).join("\n")).toEqual([]);
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  }, CORPUS_TIMEOUT_MS);
});
