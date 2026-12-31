import { tryResolveBinary } from "../host/src/shared/binary-resolver";

export const browserRootfsRequest = "programs/wasm32/rootfs.kandelo-disk";

/** The package's image, or one a script put at the root of a tree. */
export function resolveDefaultBrowserRootfs(): string | null {
  return tryResolveBinary(browserRootfsRequest) ?? tryResolveBinary("rootfs.kandelo-disk");
}
