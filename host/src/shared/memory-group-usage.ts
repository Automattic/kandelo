import { MEMORY_GROUP_PROTOCOL } from '../generated/abi';
import { MEMORY_GROUP_PAGE_BYTES } from '../generated/program-extensions';
import { MemoryGroupProtocolFault, memoryGroupU32, type MemoryGroupSnapshot } from './memory-group-protocol';

// The kernel's own view, in its allocation granule: the storage snapshot's
// counters, plus the kgpu device's pinned frames
// (`kernel_device_pinned_frames`), collected in the same kernel entry. This
// adapter uses it internally; what an embedder reads is `MemoryGroupUsage`.
const ledgerBackingFields = [...MEMORY_GROUP_PROTOCOL.storage.snapshot_fields, 'devicePinnedFrames'] as const;

/** Independent scalar counters, never a Memory, mapping root or ownership token. */
export type MemoryGroupLedgerBacking = Readonly<Record<typeof ledgerBackingFields[number], number>>;
/** One group's counters as the kernel keeps them, in 64 KiB granules. */
export interface MemoryGroupLedgerUsage {
  readonly admission: MemoryGroupSnapshot;
  readonly backing: MemoryGroupLedgerBacking | null;
}

const ledgerAdmissionFields = [
  'group', 'maximumPages', 'maximumProcesses', 'maximumTasks', 'processes', 'tasks',
  'quarantinedTasks', 'backings', 'images',
] as const;

/** The kernel counts memory in granules and device pins in frames of one
 * granule. An embedder reads bytes: the granule is the engine's and never
 * part of the public record. */
type InBytes<Name extends string> =
  Name extends `${infer Stem}Pages` ? `${Stem}Bytes`
    : Name extends `${infer Stem}Frames` ? `${Stem}Bytes` : Name;
const inBytes = (name: string): string => name.replace(/(Pages|Frames)$/, 'Bytes');
const granuleCount = (name: string): boolean => /(Pages|Frames)$/.test(name);

/** What a group's members and quotas are, and its budget in bytes. */
export type MemoryGroupAdmissionUsage =
  Readonly<Record<InBytes<typeof ledgerAdmissionFields[number]>, number>> & { readonly accepting: boolean };
/** What a group's backing holds. Sizes are bytes; the rest are counts. */
export type MemoryGroupBackingUsage = Readonly<Record<InBytes<typeof ledgerBackingFields[number]>, number>>;
/** One live group's copied usage record. */
export interface MemoryGroupUsage {
  readonly admission: MemoryGroupAdmissionUsage;
  readonly backing: MemoryGroupBackingUsage | null;
}

const admissionFields = ledgerAdmissionFields.map(inBytes) as InBytes<typeof ledgerAdmissionFields[number]>[];
const backingFields = ledgerBackingFields.map(inBytes) as InBytes<typeof ledgerBackingFields[number]>[];

const fault = (): never => { throw new MemoryGroupProtocolFault('Invalid memory-group usage reply'); };
const object = (input: unknown): Record<string, unknown> =>
  input !== null && typeof input === 'object' ? input as Record<string, unknown> : fault();
const counters = <K extends string>(input: unknown, keys: readonly K[], u32: (key: K) => boolean): Readonly<Record<K, number>> => {
  const source = object(input);
  const result = {} as Record<K, number>;
  for (const key of keys) {
    const number = source[key];
    if (typeof number !== 'number' || !Number.isSafeInteger(number) || number < 0
        || (u32(key) && !memoryGroupU32(number))) fault();
    result[key] = number as number;
  }
  return Object.freeze(result);
};

/** Select scalar fields from the kernel's two snapshots, and check that
 * they describe one group consistently. */
export function validateMemoryGroupLedgerUsage(value: unknown): MemoryGroupLedgerUsage {
  const reply = object(value), raw = object(reply.admission);
  const counts = counters(raw, ledgerAdmissionFields, () => true);
  if (typeof raw.accepting !== 'boolean' || !counts.group || counts.group > 0x7fff_ffff
      || !counts.maximumPages || counts.maximumPages > 65536 || !counts.maximumProcesses
      || counts.maximumTasks < counts.maximumProcesses || counts.processes > counts.maximumProcesses
      || counts.tasks > counts.maximumTasks || counts.quarantinedTasks > counts.tasks) fault();
  const admission = Object.freeze({ ...counts, accepting: raw.accepting as boolean });
  // Host staging and reference totals aggregate across images; they are not
  // kernel u32 words and may exceed one address space's byte count.
  const backing = reply.backing === null ? null : counters(reply.backing, ledgerBackingFields, () => false);
  if (backing && (backing.group !== admission.group || backing.maximumPages !== admission.maximumPages
      || backing.allocatedPages > backing.physicalExtentPages
      || backing.physicalExtentPages > backing.maximumPages || backing.highWaterPages > backing.physicalExtentPages
      || backing.sharedPages > backing.allocatedPages || backing.exposedReplicas > backing.replicas
      || backing.pausedImages > backing.images || backing.unacknowledgedReplicas > backing.replicas
      || backing.quarantinedReplicas > backing.replicas)) fault();
  return Object.freeze({ admission, backing });
}

/** The public record for the kernel's counters: every granule count becomes
 * bytes. Counts of processes, tasks, images and the like are unchanged. */
export function memoryGroupUsageInBytes(ledger: MemoryGroupLedgerUsage): MemoryGroupUsage {
  const convert = (source: object): Record<string, number | boolean> =>
    Object.fromEntries(Object.entries(source as Record<string, number | boolean>).map(([name, value]) =>
      [inBytes(name), typeof value === 'number' && granuleCount(name) ? value * MEMORY_GROUP_PAGE_BYTES : value]));
  return validateMemoryGroupUsage({
    admission: convert(ledger.admission),
    backing: ledger.backing === null ? null : convert(ledger.backing),
  });
}

/** One record per live group, in the kernel's id order. */
export function validateMemoryGroupUsageList(value: unknown): readonly MemoryGroupUsage[] {
  if (!Array.isArray(value)) throw new MemoryGroupProtocolFault('Invalid memory-group usage reply');
  return Object.freeze(value.map(validateMemoryGroupUsage));
}

/** Select the public scalars before worker RPC, and validate them again on
 * receipt. A byte count can exceed 32 bits; a count of things cannot. */
export function validateMemoryGroupUsage(value: unknown): MemoryGroupUsage {
  const reply = object(value), raw = object(reply.admission);
  const counts = counters(raw, admissionFields, key => !key.endsWith('Bytes'));
  const maximumBytes = 65536 * MEMORY_GROUP_PAGE_BYTES;
  if (typeof raw.accepting !== 'boolean' || !counts.group || counts.group > 0x7fff_ffff
      || !counts.maximumBytes || counts.maximumBytes > maximumBytes || counts.maximumBytes % MEMORY_GROUP_PAGE_BYTES
      || !counts.maximumProcesses
      || counts.maximumTasks < counts.maximumProcesses || counts.processes > counts.maximumProcesses
      || counts.tasks > counts.maximumTasks || counts.quarantinedTasks > counts.tasks) fault();
  const admission = Object.freeze({ ...counts, accepting: raw.accepting as boolean });
  const backing = reply.backing === null ? null : counters(reply.backing, backingFields, () => false);
  if (backing && (backing.group !== admission.group || backing.maximumBytes !== admission.maximumBytes
      || backing.allocatedBytes > backing.physicalExtentBytes
      || backing.physicalExtentBytes > backing.maximumBytes || backing.highWaterBytes > backing.physicalExtentBytes
      || backing.sharedBytes > backing.allocatedBytes || backing.exposedReplicas > backing.replicas
      || backing.pausedImages > backing.images || backing.unacknowledgedReplicas > backing.replicas
      || backing.quarantinedReplicas > backing.replicas)) fault();
  return Object.freeze({ admission, backing });
}
