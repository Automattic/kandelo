import { statSync } from "node:fs";
import { tryResolveBinary } from "../host/src/binary-resolver";
import { browserRootfsCandidates } from "../host/src/browser-rootfs-candidates";

export const browserRootfsRequest = "programs/wasm32/rootfs.kandelo-disk";

/** Prefer the package image and keep legacy checkout layouts usable. */
export function resolveDefaultBrowserRootfs(repoRoot: string): string | null {
  return tryResolveBinary(browserRootfsRequest)
    ?? browserRootfsCandidates(repoRoot).find((file) =>
      statSync(file, { throwIfNoEntry: false })?.isFile()
    )
    ?? null;
}
