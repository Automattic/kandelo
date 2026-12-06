import { fileURLToPath } from "node:url";
import type { VfsImageFilesystem } from "../../../../host/src/vfs/vfs-image-filesystem";
import { loadManifestFiles } from "../../../../tools/mkrootfs/src/manifest-files.ts";
import { validateManifestEntries } from "../../../../tools/mkrootfs/src/validate.ts";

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
  /** Base-image placeholder paths this program replaces. The base rootfs
   *  installs posix-utils-lite stand-ins there; a composer that installs
   *  this program removes them first, so its own path or alias wins. */
  displaces: readonly string[];
}

export const SHELL_LAZY_URL_PREFIX = "kandelo-lazy:";

/** The package whose output provides `spec`'s file. */
export function shellLazySpecDependency(spec: VfsBinarySpec): string {
  return spec.dependency;
}

/** The base-image placeholder paths `spec`'s program replaces. */
export function shellLazySpecDisplaces(spec: VfsBinarySpec): readonly string[] {
  return spec.displaces;
}

/**
 * Remove the base-image placeholders a program replaces, so its own path and
 * aliases can claim them. Symlinking over an existing entry is a silent
 * no-op, which would leave the placeholder in place.
 */
export function displaceBasePlaceholders(fs: VfsImageFilesystem, paths: readonly string[]): void {
  for (const path of paths) {
    try {
      fs.lstat(path);
    } catch {
      continue;
    }
    fs.unlink(path);
  }
}

/** The lazy file's permission bits. */
export function shellLazySpecMode(spec: VfsBinarySpec): number {
  return spec.mode;
}

export function shellLazyPlaceholderUrl(spec: VfsBinarySpec): string {
  return spec.url;
}

function readFragment(name: string) {
  return loadManifestFiles([
    fileURLToPath(new URL(`../../manifests/shell/${name}.MANIFEST`, import.meta.url)),
  ]);
}

const fragments = ["programs", "llvm-programs", "dev-programs", "wasm-tools"].map(readFragment);
const archiveLinks = readFragment("archive-links");
validateManifestEntries([...fragments.flat(), ...archiveLinks]);

function readPrograms(entries: ReturnType<typeof readFragment>): VfsBinarySpec[] {
  const programs = new Map<string, VfsBinarySpec & { symlinks: string[] }>();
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
      displaces: entry.replaces ?? [],
    });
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
    for (const path of program.displaces) {
      if (path !== program.vfsPath && !program.symlinks.includes(path)) {
        throw new Error(`${program.vfsPath}: replaces= names a path the program does not install: ${path}`);
      }
    }
  }
  return [...programs.values()];
}

const [programs, llvmPrograms, devPrograms, wasmTools] = fragments.map(readPrograms);
export const LLVM_BINARY_TOOL_SPECS = llvmPrograms;
export const DEV_TOOL_BINARY_SPECS = devPrograms;
export const SHELL_LAZY_BINARY_SPECS = [...programs, ...llvmPrograms, ...devPrograms, ...wasmTools];
export const SHELL_ARCHIVE_SYMLINKS = archiveLinks.map(entry => {
  if (entry.kind !== "node" || entry.type !== "l" || !entry.package || !entry.target) {
    throw new Error(`${entry.source} line ${entry.lineNumber}: expected a package-owned symlink`);
  }
  return { dependency: entry.package, path: entry.path, target: entry.target };
});
