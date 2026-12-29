// The types of files that the two hosts take and give. The kernel has the file
// systems.
export type {
  VfsDirEntrySnapshot,
  VfsPathStat,
} from "./vfs";
export type { ClosedLazyAsset, ClosedLazyAssetSource } from "./closed-lazy-assets";
export type {
  VfsChangeEvent,
  VfsChangeKind,
  VfsChangeListener,
} from "./types";
