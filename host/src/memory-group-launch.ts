import {
  MEMGROUP_CREATE_BYTES,
  MEMGROUP_COPY_ON_WRITE,
  MEMGROUP_CREATE_FIELDS,
  MEMGROUP_GPU,
  MEMGROUP_JOIN_EXISTING,
  MEMGROUP_NAME_MAX,
} from './generated/abi';

/**
 * The machine's memory-group budget. The embedder provisions this the way a
 * virtual machine is given its RAM size; the kernel creates every group and
 * charges it against the total.
 */
export interface MemoryGroupMachineOptions {
  /** Bytes all groups together may reserve. */
  readonly totalBytes: number;
  /** Most groups that may exist at once. */
  readonly maximumGroups: number;
}

/** What a creator chooses for a group. Fixed for the group's life. */
export interface MemoryGroupAttributes {
  /** Memory budget in bytes. The kernel rounds it up to its granule and
   * reserves all of it; a request that does not fit fails. */
  readonly memoryBytes: number;
  /** Optional name other launches join by. */
  readonly name?: string;
  /** Most member processes at once. Omitted: no quota of its own. */
  readonly maximumProcesses?: number;
  /** Most member tasks at once. Omitted: no quota of its own. */
  readonly maximumTasks?: number;
  /** The machine's GPU device serves this group. At most one group. */
  readonly gpu?: boolean;
  /** `fork` shares private pages until one side writes them, instead of
   * copying them. Default false: fork copies, as it does outside a group. */
  readonly copyOnWrite?: boolean;
  /** Permission bits, `0o700` style. Default `0o700`: same owner only. */
  readonly mode?: number;
}

/**
 * Which memory group a root that the host launches starts in. A machine's
 * first process has no guest parent to run `kandelo-memgroup` for it, so the
 * host relays the request: the kernel creates the group with the root's own
 * credentials, or checks that those credentials may join the named one, and
 * then decides membership as it does for any exec. This carries no policy
 * and is never read from image metadata or a URL.
 */
export type MemoryGroupLaunch =
  /** Create a group. With `joinExisting`, which needs `create.name`, join
   * the live group of that name instead when there is one; the kernel makes
   * that one decision, so several launches can each ask without a race. */
  | { readonly create: MemoryGroupAttributes; readonly joinExisting?: boolean }
  | { readonly name: string };

const u32 = (value: unknown): value is number =>
  typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 && value <= 0xffff_ffff;

/** UTF-8 bytes of a group name, or null when it cannot be one. The kernel
 * validates the alphabet; this bounds what the host stages. */
export function encodeMemoryGroupName(name: unknown): Uint8Array | null {
  if (typeof name !== 'string' || name.length === 0) return null;
  const bytes = new TextEncoder().encode(name);
  return bytes.byteLength <= MEMGROUP_NAME_MAX && !bytes.includes(0) ? bytes : null;
}

/** The `MemgroupCreate` record for `attributes`, or null when a field cannot
 * be represented. The kernel validates every value. */
export function encodeMemoryGroupCreate(attributes: MemoryGroupAttributes, joinExisting = false): Uint8Array | null {
  const { memoryBytes, name, maximumProcesses = 0, maximumTasks = 0, gpu = false, copyOnWrite = false,
    mode = 0o700 } = attributes;
  if (typeof memoryBytes !== 'number' || !Number.isSafeInteger(memoryBytes) || memoryBytes <= 0
      || !u32(maximumProcesses) || !u32(maximumTasks) || !u32(mode) || typeof gpu !== 'boolean'
      || typeof copyOnWrite !== 'boolean' || typeof joinExisting !== 'boolean') return null;
  const encodedName = name === undefined ? new Uint8Array(0) : encodeMemoryGroupName(name);
  if (encodedName === null || (joinExisting && name === undefined)) return null;
  const record = new Uint8Array(MEMGROUP_CREATE_BYTES);
  const view = new DataView(record.buffer);
  view.setBigUint64(MEMGROUP_CREATE_FIELDS.memoryBytes, BigInt(memoryBytes), true);
  view.setUint32(MEMGROUP_CREATE_FIELDS.maximumProcesses, maximumProcesses, true);
  view.setUint32(MEMGROUP_CREATE_FIELDS.maximumTasks, maximumTasks, true);
  view.setUint32(MEMGROUP_CREATE_FIELDS.flags,
    (gpu ? MEMGROUP_GPU : 0) | (copyOnWrite ? MEMGROUP_COPY_ON_WRITE : 0), true);
  view.setUint32(MEMGROUP_CREATE_FIELDS.mode, mode, true);
  view.setUint32(MEMGROUP_CREATE_FIELDS.options, joinExisting ? MEMGROUP_JOIN_EXISTING : 0, true);
  record.set(encodedName, MEMGROUP_CREATE_FIELDS.name);
  return record;
}

/** Whether a structured-cloned value has the shape of a launch request. */
export function isMemoryGroupLaunch(value: unknown): value is MemoryGroupLaunch {
  if (typeof value !== 'object' || value === null) return false;
  const launch = value as { create?: unknown; name?: unknown; joinExisting?: unknown };
  if (launch.create !== undefined) {
    return launch.name === undefined && typeof launch.create === 'object' && launch.create !== null
      && (launch.joinExisting === undefined || typeof launch.joinExisting === 'boolean')
      && encodeMemoryGroupCreate(launch.create as MemoryGroupAttributes, launch.joinExisting === true) !== null;
  }
  return launch.joinExisting === undefined && encodeMemoryGroupName(launch.name) !== null;
}
