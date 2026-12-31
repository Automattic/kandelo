import { expect, it } from 'vitest';
import {
  memoryGroupUsageInBytes, validateMemoryGroupLedgerUsage, validateMemoryGroupUsage, validateMemoryGroupUsageList,
} from '../src/shared/memory-group-usage';

const PAGE = 65536;

/** The kernel's own counters: memory in granules, device pins in frames. */
const ledger = () => ({
  admission: { group: 1, maximumPages: 2048, maximumProcesses: 4, maximumTasks: 8,
    accepting: true, processes: 1, tasks: 1, quarantinedTasks: 0, backings: 1, images: 1 },
  backing: { group: 1, images: 1, replicas: 1, exposedReplicas: 1, quarantinedReplicas: 0,
    allocatedPages: 20, pendingWaitDrains: 0, nativeObservers: 0, mappingStagingBytes: 0,
    retainedMappingReferences: 0, sharedObjects: 1, sharedPages: 2, sharedImageReferences: 1,
    maximumPages: 2048, highWaterPages: 20, physicalExtentPages: 32,
    pausedImages: 0, unacknowledgedReplicas: 0, waitQueueLock: 0, waitQueueNodes: 0, pendingCompletions: 0,
    devicePinnedFrames: 3 },
});

/** The public record: every size in bytes. */
const reply = () => ({
  admission: { group: 1, maximumBytes: 2048 * PAGE, maximumProcesses: 4, maximumTasks: 8,
    accepting: true, processes: 1, tasks: 1, quarantinedTasks: 0, backings: 1, images: 1 },
  backing: { group: 1, images: 1, replicas: 1, exposedReplicas: 1, quarantinedReplicas: 0,
    allocatedBytes: 20 * PAGE, pendingWaitDrains: 0, nativeObservers: 0, mappingStagingBytes: 0,
    retainedMappingReferences: 0, sharedObjects: 1, sharedBytes: 2 * PAGE, sharedImageReferences: 1,
    maximumBytes: 2048 * PAGE, highWaterBytes: 20 * PAGE, physicalExtentBytes: 32 * PAGE,
    pausedImages: 0, unacknowledgedReplicas: 0, waitQueueLock: 0, waitQueueNodes: 0, pendingCompletions: 0,
    devicePinnedBytes: 3 * PAGE },
});

it('states every size of the kernel\'s counters in bytes and leaves the counts alone', () => {
  const usage = memoryGroupUsageInBytes(validateMemoryGroupLedgerUsage(ledger()));
  expect(usage).toEqual(reply());
  // No field of the public record is a page or frame count.
  const names = [...Object.keys(usage.admission), ...Object.keys(usage.backing!)];
  expect(names.filter(name => /Pages$|Frames$/.test(name))).toEqual([]);
  expect(memoryGroupUsageInBytes(validateMemoryGroupLedgerUsage({ ...ledger(), backing: null })))
    .toEqual({ admission: reply().admission, backing: null });
});

it('copies and freezes scalar inspection without retaining extra payloads', () => {
  const source = { admission: { ...reply().admission, extra: new Uint8Array(16) },
    backing: { ...reply().backing, extra: new Uint8Array(new SharedArrayBuffer(16)) }, extra: new Uint8Array(16) };
  const view = validateMemoryGroupUsage(source);
  source.admission.tasks = 7;
  source.backing.sharedBytes = 18 * PAGE;
  expect(view.admission.tasks).toBe(1);
  expect(view.backing!.sharedBytes).toBe(2 * PAGE);
  expect(Object.keys(view)).toEqual(['admission', 'backing']);
  expect(view.admission).not.toHaveProperty('extra');
  expect(view.backing).not.toHaveProperty('extra');
  expect(Object.isFrozen(view) && Object.isFrozen(view.admission) && Object.isFrozen(view.backing)).toBe(true);
});

it('preserves byte counts beyond one u32 address space', () => {
  const source = reply(); source.backing.mappingStagingBytes = 2 ** 33;
  expect(validateMemoryGroupUsage(source).backing!.mappingStagingBytes).toBe(2 ** 33);
  // The largest budget a group can have is 4 GiB, which is not a u32.
  const large = reply();
  large.admission.maximumBytes = large.backing.maximumBytes = 65536 * PAGE;
  expect(validateMemoryGroupUsage(large).admission.maximumBytes).toBe(2 ** 32);
});

it('carries the memory device pins hold beside the storage counters', () => {
  expect(validateMemoryGroupUsage(reply()).backing!.devicePinnedBytes).toBe(3 * PAGE);
  const { devicePinnedBytes: _, ...withoutPins } = reply().backing;
  expect(() => validateMemoryGroupUsage({ admission: reply().admission, backing: withoutPins }))
    .toThrow('Invalid memory-group usage reply');
});

it('reports a group that has no backing yet, and lists every live group', () => {
  const source = { admission: reply().admission, backing: null };
  expect(validateMemoryGroupUsage(source)).toEqual(source);
  const second = { admission: { ...reply().admission, group: 2 }, backing: null };
  expect(validateMemoryGroupUsageList([reply(), second])).toEqual([reply(), second]);
  expect(validateMemoryGroupUsageList([])).toEqual([]);
  // A list has no absent entry, and a single record is not a list.
  expect(() => validateMemoryGroupUsageList([null])).toThrow('Invalid memory-group usage reply');
  expect(() => validateMemoryGroupUsageList(reply())).toThrow('Invalid memory-group usage reply');
});

it.each([
  (r: ReturnType<typeof reply>) => { r.backing.group = 2; },
  (r: ReturnType<typeof reply>) => { r.admission.tasks = 9; },
  (r: ReturnType<typeof reply>) => { r.admission.maximumTasks = 3; },
  (r: ReturnType<typeof reply>) => { r.admission.maximumBytes += 1; },
  (r: ReturnType<typeof reply>) => { r.admission.maximumBytes = r.backing.maximumBytes = 65537 * PAGE; },
  (r: ReturnType<typeof reply>) => { r.admission.maximumProcesses = 2 ** 32; },
  (r: ReturnType<typeof reply>) => { r.backing.physicalExtentBytes = 2049 * PAGE; },
  (r: ReturnType<typeof reply>) => { r.backing.allocatedBytes = 33 * PAGE; },
  (r: ReturnType<typeof reply>) => { r.backing.sharedBytes = 21 * PAGE; },
  (r: ReturnType<typeof reply>) => { r.backing.nativeObservers = Number.NaN; },
  (r: ReturnType<typeof reply>) => { r.backing.mappingStagingBytes = -1; },
  (r: ReturnType<typeof reply>) => { r.backing.mappingStagingBytes = Number.MAX_SAFE_INTEGER + 1; },
  (r: ReturnType<typeof reply>) => { (r.admission as any).accepting = 1; },
])('refuses inconsistent or malformed usage', mutate => {
  const source = reply(); mutate(source);
  expect(() => validateMemoryGroupUsage(source)).toThrow('Invalid memory-group usage reply');
});

it.each([
  (r: ReturnType<typeof ledger>) => { r.backing.group = 2; },
  (r: ReturnType<typeof ledger>) => { r.admission.maximumPages = 65537; r.backing.maximumPages = 65537; },
  (r: ReturnType<typeof ledger>) => { r.backing.physicalExtentPages = 2049; },
  (r: ReturnType<typeof ledger>) => { r.backing.allocatedPages = 33; },
  (r: ReturnType<typeof ledger>) => { r.backing.sharedPages = 21; },
])('refuses inconsistent kernel counters before converting them', mutate => {
  const source = ledger(); mutate(source);
  expect(() => validateMemoryGroupLedgerUsage(source)).toThrow('Invalid memory-group usage reply');
});

it.each([undefined, null, {}, { admission: {} }, { admission: reply().admission }])('refuses incomplete replies', source => {
  expect(() => validateMemoryGroupUsage(source)).toThrow('Invalid memory-group usage reply');
  expect(() => validateMemoryGroupLedgerUsage(source)).toThrow('Invalid memory-group usage reply');
});
