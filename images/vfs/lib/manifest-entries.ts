// Manifest declarations, as Rust's image builder reads them.
//
// WHY TypeScript: build scripts and the browser demos' Vite config are
// TypeScript and need manifest data (which programs a stage installs, which
// directories a product makes writable). They ask `cargo xtask vfs-image
// entries --json`, the image builder's own parser, so a manifest cannot mean
// one thing to the builder and another to a script. Nothing here reads the
// grammar: this file runs the command and reshapes its JSON into the types
// below. Its remaining callers are the shell build's dependency reader and
// image audit, the browser demos' Vite config, and TypeScript tests and the
// fixture helpers that compose images in-process. Removal condition: those
// callers move to Rust.

import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

type NodeType = "d" | "f" | "l";
type ArchiveFileModePolicy = "fixed" | "preserve-executable" | "preserve";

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

/**
 * A lazy archive also carries the resolver path the builder indexes it from:
 * its `src=`, or its address without the `kandelo-lazy:` scheme.
 */
export type ResolvedManifestArchive = ManifestArchive & { artifact?: string };

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");

let preparedXtask: string | undefined;

/**
 * The xtask that answers. A package build runs its resolver's own executable
 * (`WASM_POSIX_XTASK_BIN`); a checkout builds this one once per process.
 */
function xtask(): string {
  const explicit = process.env.WASM_POSIX_XTASK_BIN;
  if (explicit) return explicit;
  if (preparedXtask === undefined) {
    const inDevShell = process.env.KANDELO_DEV_SHELL_TOOL_PATH !== undefined;
    const viaShell = (args: string[]) => inDevShell
      ? execFileSync(args[0]!, args.slice(1), { cwd: repoRoot, encoding: "utf8" })
      : execFileSync("bash", [join(repoRoot, "scripts", "dev-shell.sh"), ...args], { cwd: repoRoot, encoding: "utf8" });
    const host = viaShell(["rustc", "-vV"]).split("\n").find((line) => line.startsWith("host: "))?.slice(6).trim();
    if (!host) throw new Error("manifest-entries: rustc -vV did not report the host target");
    viaShell(["cargo", "build", "--quiet", "-p", "xtask", "--target", host]);
    preparedXtask = join(repoRoot, "target", host, "debug", "xtask");
    if (!existsSync(preparedXtask)) throw new Error(`manifest-entries: ${preparedXtask} was not built`);
  }
  return preparedXtask;
}

/** One declaration as `vfs-image entries --json` reports it. */
interface RustEntry {
  kind: "node" | "archive" | "lazy-archive" | "copy" | "remove" | "replace-archive";
  location: string;
  [field: string]: unknown;
}

const reports = new Map<string, unknown>();

function run(args: string[], fresh = false): unknown {
  const key = JSON.stringify(args);
  if (fresh || !reports.has(key)) {
    const stdout = execFileSync(xtask(), ["vfs-image", "entries", ...args, "--json"], {
      cwd: repoRoot, encoding: "utf8", maxBuffer: 256 * 1024 * 1024,
    });
    reports.set(key, JSON.parse(stdout));
  }
  return reports.get(key);
}

/** `path line 12` → its file and line, as the builder's errors cite them. */
function where(location: string): { source: string; lineNumber: number } {
  const at = location.lastIndexOf(" line ");
  return { source: location.slice(0, at), lineNumber: Number(location.slice(at + 6)) };
}

function shape(entry: RustEntry): ManifestEntry {
  const { source, lineNumber } = where(entry.location);
  const field = <T>(name: string) => entry[name] as T | undefined;
  if (entry.kind === "archive" || entry.kind === "lazy-archive") {
    const archive: ResolvedManifestArchive = {
      kind: entry.kind,
      url: field<string>("url")!,
      base: field<string>("base")!,
      fmodePolicy: field<ArchiveFileModePolicy>("fmodePolicy")!,
      uid: field<number>("uid")!,
      gid: field<number>("gid")!,
      lineNumber,
      source,
    };
    const optional = {
      fmode: field<number>("fmode"), dmode: field<number>("dmode"), package: field<string>("package"),
      id: field<string>("id"), replaces: field<string[]>("replaces"),
      replacesArchive: field<string>("replacesArchive"), src: field<string>("src"),
      member: field<string>("member"), format: field<"zip" | "zstd">("format"),
      artifact: field<string>("artifact"),
    };
    for (const [key, value] of Object.entries(optional)) {
      if (value !== undefined) (archive as unknown as Record<string, unknown>)[key] = value;
    }
    return archive;
  }
  if (entry.kind !== "node") {
    throw new Error(`${entry.location}: ${entry.kind} declarations apply only to Rust image overlays`);
  }
  const node: ManifestNode = {
    kind: "node",
    path: field<string>("path")!,
    type: field<NodeType>("type")!,
    mode: field<number>("mode")!,
    uid: field<number>("uid")!,
    gid: field<number>("gid")!,
    lineNumber,
    source,
  };
  const optional = {
    group: field<string>("group"), src: field<string>("src"), artifact: field<string>("artifact"),
    artifactSource: field<string>("artifactSrc"), treeExclude: field<string[]>("treeExclude"),
    requires: field<string[]>("requires"), package: field<string>("package"), id: field<string>("id"),
    replaces: field<string[]>("replaces"), materialize: field<"in-place">("materialize"),
    inherit: field<string>("inherit"), chmod: field<"always">("chmod"),
    archiveMember: field<string>("archiveMember"), lazyUrl: field<string>("lazyUrl"),
    lazySize: field<number>("lazySize"), lazyDigest: field<string>("lazySha256"),
    target: field<string>("target"),
  };
  for (const [key, value] of Object.entries(optional)) {
    if (value !== undefined) (node as unknown as Record<string, unknown>)[key] = value;
  }
  return node;
}

/**
 * The declarations of one manifest, or of one `# @section` of it. Rust has
 * checked syntax, duplicate paths and descent through non-directories.
 */
export function manifestEntries(
  path: string,
  section?: string,
  options: { fresh?: boolean } = {},
): ManifestEntry[] {
  const args = [resolve(path), ...(section === undefined ? [] : ["--section", section])];
  // `fresh` rereads a manifest a long-lived process (a dev server) watches.
  return ((run(args, options.fresh) as { entries: RustEntry[] }).entries).map(shape);
}

/** The manifest's stages in order, `# @include` stages resolved. */
export function manifestStages(path: string): { name: string; entries: ManifestEntry[] }[] {
  const report = run([resolve(path), "--section", "*"]) as { stages: { name: string; entries: RustEntry[] }[] };
  return report.stages.map((stage) => ({ name: stage.name, entries: stage.entries.map(shape) }));
}

/**
 * Several manifests or sections read as one set, as a build combines them:
 * Rust refuses a path any two of them declare. Each spec is `path` or
 * `path#section`.
 */
export function combinedManifestEntries(specs: readonly string[]): ManifestEntry[] {
  const resolved = specs.map((spec) => {
    const hash = spec.lastIndexOf("#");
    return hash < 0 ? resolve(spec) : `${resolve(spec.slice(0, hash))}${spec.slice(hash)}`;
  });
  return ((run(resolved) as { entries: RustEntry[] }).entries).map(shape);
}
