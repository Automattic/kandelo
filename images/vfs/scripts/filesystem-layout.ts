import type { FilesystemLayoutScope, VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";

/**
 * Throw when an image breaks the Kandelo filesystem layout
 * (docs/filesystem-layout.md).
 *
 * The rule is Rust: `layout_violations` in
 * `crates/runtime-core/src/image_policy.rs`, which the image module runs over
 * this tree and `xtask vfs-image check-layout` runs over finished image files.
 * This function only turns its answer into an exception for TypeScript
 * callers. It reads names and metadata only, never deferred file data.
 */
export function assertKandeloFilesystemLayout(
  fs: VfsImageFilesystem,
  scope: FilesystemLayoutScope = "product",
): void {
  if (!fs.layoutViolations) {
    throw new Error("This image filesystem cannot audit the Kandelo filesystem layout");
  }
  const failures = fs.layoutViolations(scope);
  if (failures.length) throw new Error(`Invalid Kandelo image layout:\n${failures.join("\n")}`);
}
