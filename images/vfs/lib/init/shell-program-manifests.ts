import { readShellManifestFragment, validateShellFragments } from "./shell-manifest-files.ts";

export interface VfsBinarySpec {
  id: string;
  resolverPath: string;
  vfsPath: string;
  symlinks: readonly string[];
  /** Permission bits for the lazy file; programs default to 0755. A
   *  package's runtime data file (not a program) declares 0644. */
  mode: number;
  url: string;
  /** The package whose build supplies the artifact. */
  dependency: string;
}

/** The package whose output provides `spec`'s file. */
export function shellLazySpecDependency(spec: VfsBinarySpec): string {
  return spec.dependency;
}

export function shellLazyPlaceholderUrl(spec: VfsBinarySpec): string {
  return spec.url;
}

const programSections = ["programs", "llvm-programs", "dev-programs", "wasm-tools"] as const;
const fragments = programSections.map(readShellManifestFragment);
validateShellFragments([...programSections, "archive-links"]);

function readPrograms(entries: ReturnType<typeof readShellManifestFragment>): VfsBinarySpec[] {
  const programs = new Map<string, VfsBinarySpec & { symlinks: string[] }>();
  // Base-image placeholder paths each program replaces (replaces=).
  const displaces = new Map<string, readonly string[]>();
  const ids = new Set<string>();
  for (const entry of entries) {
    if (entry.kind === "node" && entry.type === "l") continue;
    if (entry.kind !== "node" || entry.type !== "f" || !entry.package ||
        !entry.id || !entry.artifact || !entry.lazyUrl || entry.uid !== 0 || entry.gid !== 0) {
      throw new Error(`${entry.source} line ${entry.lineNumber}: expected a named package-owned lazy file`);
    }
    if (ids.has(entry.id)) throw new Error(`${entry.source}: duplicate id=${entry.id}`);
    ids.add(entry.id);
    programs.set(entry.path, {
      id: entry.id, dependency: entry.package, resolverPath: entry.artifact,
      url: entry.lazyUrl, vfsPath: entry.path, symlinks: [], mode: entry.mode,
    });
    displaces.set(entry.path, entry.replaces ?? []);
  }
  for (const entry of entries) {
    if (entry.kind !== "node" || entry.type !== "l") continue;
    const target = programs.get(entry.target!);
    if (!target || entry.package !== target.dependency || entry.uid !== 0 || entry.gid !== 0) {
      throw new Error(`${entry.source} line ${entry.lineNumber}: alias must name a program owned by the same package`);
    }
    target.symlinks.push(entry.path);
  }
  for (const program of programs.values()) {
    for (const path of displaces.get(program.vfsPath)!) {
      if (path !== program.vfsPath && !program.symlinks.includes(path)) {
        throw new Error(`${program.vfsPath}: replaces= names a path the program does not install: ${path}`);
      }
    }
  }
  return [...programs.values()];
}

const [programs, llvmPrograms, devPrograms, wasmTools] = fragments.map(readPrograms);
export const DEV_TOOL_BINARY_SPECS = devPrograms;
export const SHELL_LAZY_BINARY_SPECS = [...programs, ...llvmPrograms, ...devPrograms, ...wasmTools];
