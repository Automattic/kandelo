import { lstatSync, readdirSync, readlinkSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import { manifestEntries, type ManifestNode } from "../lib/manifest-entries";
import { installManifestNodes } from "./install-manifest-nodes";
import { loadTrackedDemoConfig } from "./tracked-demo-config";
import { KANDELO_DEMO_CONFIG_PATH } from "../../../web-libs/kandelo-session/src/demo-config";

// WHY TypeScript: binds a product fragment's artifacts into an in-process
// image the way `cargo xtask vfs-image build --artifact` does, for TypeScript
// tests and the fixture helpers they call (dinit-image-helpers.ts,
// mariadb-image-helpers.ts, populateWordPressFirstBootSecrets). No image
// build calls it; WordPress staging (stage-wordpress-build.ts) only imports
// constants from a module that also imports this one. Removal condition:
// those tests build their fixtures with the Rust builder.

const repository = fileURLToPath(new URL("../../..", import.meta.url));

interface ProductTree {
  root: string;
  exclude?: (relativePath: string) => boolean;
  preserveMode?: boolean;
  preserveExecutable?: boolean;
  preserveSymlinks?: boolean;
  dereferenceSymlinks?: boolean;
  /** A versioned directory determined by the artifact, such as Clang headers. */
  mountSubdirectory?: string;
  sort?: boolean;
}

type ProductArtifact = Uint8Array | string | ProductTree;

export function readProductManifest(fragment: string) {
  const [name, section] = fragment.split("#");
  const path = fileURLToPath(new URL(`../manifests/products/${name}.kandelo-manifest`, import.meta.url));
  // Rust parses and validates the fragment as the image builder does.
  return manifestEntries(path, section);
}

/**
 * Bind the exact inputs supplied by the recipe. The fragment owns the guest
 * paths, modes, owners and installation order. Index staged trees first so
 * their members participate in the same collision checks as explicit nodes.
 */
export function installProductManifest(
  fs: VfsImageFilesystem,
  fragment: string,
  artifacts: Readonly<Record<string, ProductArtifact>> = {},
): number {
  const entries = readProductManifest(fragment);
  const nodes: ManifestNode[] = [];
  const boundFiles = new Map<string, Uint8Array>();
  const treeDirectories = new Set<string>();
  let treeFileCount = 0;

  for (const entry of entries) {
    if (entry.kind !== "node") {
      throw new Error(`${fragment}: expected product overlay nodes`);
    }
    if (!entry.artifact) {
      if (entry.path === KANDELO_DEMO_CONFIG_PATH && entry.src) {
        loadTrackedDemoConfig(entry.src, repository);
      }
      if (entry.type === "d" && treeDirectories.has(entry.path)) {
        if (entry.mode !== 0o755 || entry.uid || entry.gid) {
          throw new Error(`${fragment}: directory metadata overlaps staged tree at ${entry.path}`);
        }
        continue;
      }
      nodes.push(entry);
      if (entry.type === "d") treeDirectories.add(entry.path);
      continue;
    }
    const artifact = Object.hasOwn(artifacts, entry.artifact) ? artifacts[entry.artifact] : undefined;
    if (artifact === undefined) {
      throw new Error(`${fragment}: missing artifact ${entry.artifact} from ${entry.package}`);
    }
    const tree = typeof artifact === "string" || artifact instanceof Uint8Array ? undefined : artifact;
    if (entry.type === "d") {
      if (!tree) throw new Error(`${entry.artifact} must be a staged directory tree`);
      const root = join(tree.root, entry.artifactSource ?? "");
      if (!lstatSync(root).isDirectory()) throw new Error(`Not a staged directory: ${root}`);
      const subdirectory = tree.mountSubdirectory;
      if (subdirectory !== undefined && !/^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(subdirectory)) {
        throw new Error(`Invalid mounted subdirectory: ${subdirectory}`);
      }
      const mount = subdirectory ? { ...entry, path: `${entry.path}/${subdirectory}` } : entry;
      nodes.push(mount);
      treeDirectories.add(mount.path);
      treeFileCount += indexTree(mount, tree, root, "", nodes, treeDirectories);
    } else if (typeof artifact === "string" && !entry.artifactSource) {
      nodes.push({ ...entry, src: artifact, artifact: undefined });
    } else if (tree && entry.artifactSource) {
      nodes.push({ ...entry, src: join(tree.root, entry.artifactSource), artifact: undefined });
    } else if (artifact instanceof Uint8Array && !entry.artifactSource) {
      nodes.push({ ...entry, artifact: entry.path });
      boundFiles.set(entry.path, artifact);
    } else {
      throw new Error(`${entry.artifact}: expected a file or artifact_src= in a staged tree`);
    }
  }

  installManifestNodes(fs, nodes, undefined, key => {
    const bytes = boundFiles.get(key);
    if (!bytes) throw new Error(`${fragment}: unbound file ${key}`);
    return bytes;
  });
  return treeFileCount;
}

function indexTree(
  entry: ManifestNode,
  tree: ProductTree,
  sourceRoot: string,
  parent: string,
  nodes: ManifestNode[],
  treeDirectories: Set<string>,
): number {
  let count = 0;
  const names = readdirSync(join(sourceRoot, parent));
  if (tree.sort) names.sort();
  for (const name of names) {
    const rel = parent ? `${parent}/${name}` : name;
    if (tree.exclude?.(rel) || entry.treeExclude?.some(pattern => matchesTreeExclusion(rel, pattern))) continue;
    const src = join(sourceRoot, rel);
    const path = `${entry.path}/${rel}`;
    const stat = tree.dereferenceSymlinks ? statSync(src) : lstatSync(src);
    const node = { ...entry, path, artifact: undefined, artifactSource: undefined, treeExclude: undefined };
    if (stat.isDirectory()) {
      if (!treeDirectories.has(path)) {
        nodes.push({ ...node, type: "d", mode: tree.preserveMode ? stat.mode & 0o7777 : 0o755 });
        treeDirectories.add(path);
      }
      count += indexTree(entry, tree, sourceRoot, rel, nodes, treeDirectories);
    } else if (stat.isFile()) {
      const mode = tree.preserveMode ? stat.mode & 0o7777
        : tree.preserveExecutable && (stat.mode & 0o111) ? 0o755 : 0o644;
      nodes.push({ ...node, type: "f", src, mode });
      count++;
    } else if (stat.isSymbolicLink() && tree.preserveSymlinks) {
      nodes.push({ ...node, type: "l", target: readlinkSync(src), mode: 0o777 });
      count++;
    } else if (stat.isSymbolicLink()) {
      throw new Error(`VFS image source symlink requires preserveSymlinks or an explicit exclude: ${src}`);
    } else {
      throw new Error(`Unsupported image source entry: ${src}`);
    }
  }
  return count;
}

/** Match a path below the staged tree's root before opening the entry. */
function matchesTreeExclusion(relative: string, pattern: string): boolean {
  if (pattern.startsWith("*")) return relative.endsWith(pattern.slice(1));
  if (pattern.endsWith("/")) return relative.startsWith(pattern);
  return relative === pattern;
}
