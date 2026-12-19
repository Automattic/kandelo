import { ensureSourceExtract } from "./source-extract-helper";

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
