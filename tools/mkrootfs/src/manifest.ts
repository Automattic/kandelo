// The shape of parsed manifest declarations, for TypeScript image composers.
//
// The grammar is Rust's: `cargo xtask vfs-image entries --json` parses and
// validates a manifest, and images/vfs/lib/manifest-entries.ts reshapes its
// output into these types. This file only names the shapes, plus the one
// matching rule composers apply while expanding staged trees. It is removed
// when the composers move to Rust.

export type NodeType = "d" | "f" | "l";
export type ArchiveFileModePolicy = "fixed" | "preserve-executable" | "preserve";

export interface ManifestNode {
  kind: "node";
  path: string;
  type: NodeType;
  mode: number;
  uid: number;
  gid: number;
  group?: string;
  /** 1-indexed line number in the source manifest; used for downstream error reporting. */
  lineNumber: number;
  source?: string;
  src?: string;
  artifact?: string;
  artifactSource?: string;
  treeExclude?: string[];
  requires?: string[];
  package?: string;
  id?: string;
  replaces?: string[];
  materialize?: "in-place";
  inherit?: string;
  chmod?: "always";
  archiveMember?: string;
  lazyUrl?: string;
  lazySize?: number;
  /**
   * The SHA-256 the fetched bytes must hash to, as 64 lowercase hex
   * characters. Optional: a manifest written before the field existed carries
   * none, and such a file is fetched with its length as the only check — which
   * is what every lazy binary had until the image format gained somewhere to
   * put a digest.
   */
  lazyDigest?: string;
  target?: string;
}

export interface ManifestArchive {
  kind: "archive" | "lazy-archive";
  url: string;
  base: string;
  fmode?: number;
  fmodePolicy: ArchiveFileModePolicy;
  package?: string;
  id?: string;
  replaces?: string[];
  replacesArchive?: string;
  src?: string;
  /** The file a `format=zstd` archive decompresses to, relative to `base`. */
  member?: string;
  format?: "zip" | "zstd";
  dmode?: number;
  uid: number;
  gid: number;
  /** 1-indexed line number in the source manifest; used for downstream error reporting. */
  lineNumber: number;
  source?: string;
}

export type ManifestEntry = ManifestNode | ManifestArchive;

/** Match a path below the staged tree's root before opening the entry. */
export function matchesTreeExclusion(relative: string, pattern: string): boolean {
  if (pattern.startsWith("*")) return relative.endsWith(pattern.slice(1));
  if (pattern.endsWith("/")) return relative.startsWith(pattern);
  return relative === pattern;
}
