// This barrel does not re-export a filesystem implementation. The kernel owns
// `/` and the scratch mounts, so the TypeScript filesystem it once exported
// (`MemoryFileSystem`, `resolveMountSetIdCapability`, the materialization-plan
// verbs and their types) is deleted; nothing outside this file imported those
// names through the barrel when they were removed.
export type { HostFileOffset } from "../../../src/types";
export type {
  VfsDirEntrySnapshot,
  VfsPathStat,
} from "../../../src/vfs/vfs";
export { HostDirectories } from "./host-directories";
export type { HostMount } from "./host-directories";
export type { ClosedLazyAsset, ClosedLazyAssetSource } from "../../../src/vfs/closed-lazy-assets";
export { OpfsOverlayStorageFile } from "../../../src/vfs/overlay-storage";
export type { PersistentOverlayStorage } from "../../../src/vfs/overlay-storage";
export { NodeTimeProvider, BrowserTimeProvider } from "../../../src/vfs/time";
export { ST_NOSUID } from "../../../src/vfs/types";
export type {
  TimeProvider,
  VfsChangeEvent,
  VfsChangeKind,
  VfsChangeListener,
} from "../../../src/vfs/types";
export type { PathconfValue } from "../../../src/types";
