import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import { ensureSourceExtract } from "./source-extract-helper";
import { installProductManifest } from "./product-manifest";

export const WORDPRESS_CORE_GUEST_PATH = "/srv/www/html";
export const WORDPRESS_SQLITE_PLUGIN_GUEST_PATH =
  "/srv/www/html/wp-content/plugins/sqlite-database-integration";

type SourceExtract = typeof ensureSourceExtract;

/** Resolve WordPress core from its package.toml URL and SHA-256 contract. */
export function resolveWordPressCoreSource(
  repoRoot: string,
  resolve: SourceExtract = ensureSourceExtract,
  primarySource: string | undefined = process.env.WASM_POSIX_DEP_SOURCE_DIR,
): string {
  return primarySource ?? resolve("wordpress", repoRoot);
}

/** Resolve the separately declared SQLite plugin source used by WordPress. */
export function resolveWordPressSqlitePluginSource(
  repoRoot: string,
  resolve: SourceExtract = ensureSourceExtract,
  primarySource: string | undefined = process.env.WORDPRESS_SQLITE_SOURCE_DIR,
): string {
  return (
    primarySource ?? resolve("wordpress-sqlite-integration-source", repoRoot)
  );
}

/** Copy verified WordPress core without local setup or mutable database state. */
export function copyWordPressCoreSource(
  fs: VfsImageFilesystem,
  sourceDir: string,
): number {
  return installProductManifest(fs, "wordpress-source#core", {
    "wordpress-source": { root: sourceDir },
  });
}

/**
 * Materialize the verified plugin source at the path WordPress loads. This is
 * deliberately a second source-tree walk rather than following setup.sh's
 * host-only alias through the WordPress core tree.
 */
export function materializeWordPressSqlitePlugin(
  fs: VfsImageFilesystem,
  sourceDir: string,
): number {
  return installProductManifest(fs, "wordpress-source#sqlite", {
    "sqlite-source": { root: sourceDir },
  });
}
