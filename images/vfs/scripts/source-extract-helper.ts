/**
 * The extracted upstream source tree of a registry package.
 *
 * `cargo xtask package-source` fetches the archive pinned by the package's
 * `[source]` block, verifies it, and extracts it once into the shared build
 * source cache. See tools/xtask/src/package_source.rs.
 *
 * WHY TypeScript: the Node test harnesses and benchmarks that read upstream
 * test suites (PHPT, mysql-test) and the remaining TypeScript image staging
 * need the path in-process. Removal condition: those callers move to Rust or
 * invoke the xtask command directly.
 */
import { execFileSync } from "node:child_process";
import { prepareRuntimeMetadataXtask } from "../../../scripts/package-runtime-file";

/**
 * Return the source tree for `packages/registry/<packageName>`. A
 * `legacyLocalPath` that exists (the tree a local package build leaves, such
 * as `packages/registry/php/php-src`) is returned as-is.
 */
export function ensureSourceExtract(
  packageName: string,
  repoRoot: string,
  legacyLocalPath?: string,
): string {
  const args = ["package-source", packageName];
  if (legacyLocalPath !== undefined) args.push("--prefer", legacyLocalPath);
  const output = execFileSync(prepareRuntimeMetadataXtask(repoRoot), args, {
    cwd: repoRoot,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "inherit"],
  });
  const tree = output.trim();
  if (tree.length === 0 || tree.includes("\n")) {
    throw new Error(`xtask package-source ${packageName} printed no single path`);
  }
  return tree;
}
