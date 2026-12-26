import type { RealtimeClockBinding } from "./time";
import { STATFS_FLAGS } from "../generated/abi";

/** POSIX statfs(2) flag for filesystems that ignore set-ID mode bits. */
export const ST_NOSUID = STATFS_FLAGS.ST_NOSUID;

export type VfsChangeKind = "modify" | "delete";

/**
 * A name in this filesystem changed. `modify` fires when a handle opened for
 * writing closes or a rename gives the name new content; `delete` fires when
 * a name is unlinked or renamed away. Writes through a memory mapping do not
 * pass through a handle and are not reported. Notifications are bounded hints
 * to re-read current state. An overflow reports a watched prefix as modified.
 */
export interface VfsChangeEvent {
  kind: VfsChangeKind;
  path: string;
  t: number;
}

export type VfsChangeListener = (event: VfsChangeEvent) => void;

export interface TimeProvider {
  readonly workerRealtimeClock?: RealtimeClockBinding;
  clockGettime(clockId: number): { sec: number; nsec: number };
}
