/**
 * The program policy (`crates/wasm-artifact`), asked through
 * `cargo xtask artifact-policy`, for tests that judge artifacts they build.
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { beforeAll } from "vitest";
import { prepareRuntimeMetadataXtask } from "../../../scripts/package-runtime-file";

const repoRoot = resolve(import.meta.dirname, "../../..");

// A fresh checkout has to build the tool, which takes minutes. Without this,
// that time counts against the test that asks first.
beforeAll(() => { prepareRuntimeMetadataXtask(repoRoot); }, 900_000);

export interface ArtifactPolicyOptions {
  expectedAbi?: number;
  /** In hexadecimal. */
  expectedAbiContractDigest?: string;
  requiredExports?: readonly string[];
  forbiddenExports?: readonly string[];
  requireForkInstrumentation?: boolean;
  forbidForkInstrumentation?: boolean;
}

interface Verdict { failures: string[]; abiMarkerMissing: boolean; complete: boolean }

function ask<Key extends keyof Verdict>(
  bytes: ArrayBuffer | Uint8Array, mode: "inspect" | "contract" | "complete", options: ArtifactPolicyOptions = {},
): Pick<Verdict, Key> {
  const directory = mkdtempSync(join(tmpdir(), "artifact-policy-"));
  try {
    const path = join(directory, "artifact.wasm");
    writeFileSync(path, bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes));
    return JSON.parse(execFileSync(
      prepareRuntimeMetadataXtask(repoRoot), ["artifact-policy", "--requests", "-"],
      { cwd: repoRoot, encoding: "utf8", input: JSON.stringify([{ path, mode, options }]) },
    ))[0];
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

export const inspectArtifact = (bytes: ArrayBuffer | Uint8Array, options?: ArtifactPolicyOptions) =>
  ask<"failures" | "abiMarkerMissing">(bytes, "inspect", options);
export const artifactPolicyFailures = (bytes: ArrayBuffer | Uint8Array, options?: ArtifactPolicyOptions): string[] =>
  inspectArtifact(bytes, options).failures;
export const hasCompleteForkInstrumentation = (bytes: ArrayBuffer | Uint8Array): boolean =>
  ask<"complete">(bytes, "complete").complete;
/** What is wrong with the fork runtime of an artifact, whatever else it is. */
export const forkContractFailures = (bytes: ArrayBuffer | Uint8Array): string[] =>
  ask<"failures">(bytes, "contract").failures;
