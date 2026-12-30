import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, posix, resolve } from "node:path";
import { MEMORY_GROUP_MODULE } from "../../src/generated/program-extensions";
import { sharedMemoryProgramPath } from "../../src/program/shared-memory-program";
import { ensureDirRecursive, writeVfsBinary } from "../../../images/vfs/lib/image-helpers";
import type { VfsImageFilesystem } from "../../../images/vfs/lib/vfs-image-filesystem";

const repoRoot = resolve(import.meta.dirname, "../../..");
const groupedFixtures = new Map<string, Uint8Array>();

/** Whether `bytes` is a library to load with dlopen. */
function isSideModule(bytes: Uint8Array): boolean {
  const module = new WebAssembly.Module(Uint8Array.from(bytes));
  return WebAssembly.Module.customSections(module, "dylink.0").length !== 0;
}

/** Whether the SDK tool already translated `bytes`, as in a frozen program. */
function isGrouped(bytes: Uint8Array): boolean {
  const module = new WebAssembly.Module(Uint8Array.from(bytes));
  return WebAssembly.Module.imports(module).some(({ module }) => module === MEMORY_GROUP_MODULE);
}

/** Translate a fixture with the SDK tool used for packaged memory-group variants. */
export function groupedFixture(ordinary: Uint8Array): Uint8Array {
  if (isGrouped(ordinary)) return ordinary;
  const digest = createHash("sha256").update(ordinary).digest("hex");
  const cached = groupedFixtures.get(digest);
  if (cached) return cached;
  const scratch = join(repoRoot, ".scratch");
  mkdirSync(scratch, { recursive: true });
  const dir = mkdtempSync(join(scratch, "grouped-test-fixture-"));
  try {
    const input = join(dir, "program.wasm");
    const output = join(dir, "program.grouped.wasm");
    writeFileSync(input, ordinary);
    execFileSync(join(repoRoot, "sdk/bin/wasm32-kandelo-shared-memory"), [
      ...(isSideModule(ordinary) ? ["--side-module"] : []), input, "-o", output,
    ], { stdio: "pipe" });
    const grouped = new Uint8Array(readFileSync(output));
    groupedFixtures.set(digest, grouped);
    return grouped;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

export function writeGroupedFixtureVariant(image: VfsImageFilesystem, ordinary: Uint8Array, grouped: Uint8Array): void {
  const variant = sharedMemoryProgramPath(createHash("sha256").update(ordinary).digest("hex"));
  ensureDirRecursive(image, posix.dirname(variant));
  writeVfsBinary(image, variant, grouped);
}
