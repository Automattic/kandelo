import { resolve } from "node:path";

/** Legacy Vite rootfs alias order. SourceOnly uses its projection instead. */
export function browserRootfsCandidates(repoRoot: string): string[] {
  return [
    "host/wasm/rootfs.kandelo-disk",
    "local-binaries/rootfs.kandelo-disk",
    "binaries/rootfs.kandelo-disk",
    "local-binaries/programs/wasm32/rootfs.kandelo-disk",
    "binaries/programs/wasm32/rootfs.kandelo-disk",
  ].map((path) => resolve(repoRoot, path));
}
