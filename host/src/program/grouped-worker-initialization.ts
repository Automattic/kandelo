import * as G from '../generated/program-extensions';
import { GroupedWorkerRuntime } from './grouped-worker-runtime';
import { MemoryGroupProtocolFault, memoryGroupU32 } from '../shared/memory-group-protocol';
import { decodeStoppedGroupedWorkerIdentity, type GroupReplicaMemoryExpectation } from './process-memory-descriptor';
import type { MemoryGroupTaskReceipt } from '../shared/memory-group-protocol';
import type { CentralizedWorkerInitMessage, CentralizedThreadInitMessage } from './worker-protocol';

type Expectation = Omit<GroupReplicaMemoryExpectation, 'assertLive'>;
type Init = CentralizedWorkerInitMessage | CentralizedThreadInitMessage;

function fail(message: string): never { throw new MemoryGroupProtocolFault(message); }
function own(value: unknown, keys?: readonly string[]): Record<string, unknown> {
  if (!value || typeof value !== 'object' || ![Object.prototype, null].includes(Object.getPrototypeOf(value))) {
    return fail('Worker initialization requires plain owned records');
  }
  const fields = Object.getOwnPropertyDescriptors(value);
  if (Object.getOwnPropertySymbols(value).length || Object.values(fields).some(field => !Object.hasOwn(field, 'value'))
      || (keys && (Object.keys(fields).length !== keys.length || keys.some(key => !Object.hasOwn(fields, key))))) {
    return fail('Unexpected Worker initialization fields or accessors');
  }
  return Object.fromEntries(Object.entries(fields).map(([key, field]) => [key, field.value]));
}
function expectation(value: unknown): Expectation {
  const data = own(value, ['receipt', 'root', 'replica', 'scratch', 'maximumPhysicalPages', 'maximumVirtualPages', 'scratchBytes']);
  const receipt = own(data.receipt, ['group', 'pid', 'tid', 'serial', 'generation']);
  if (!memoryGroupU32(receipt.group as number, receipt.pid as number, receipt.tid as number)
      || !(receipt.group as number) || (receipt.group as number) > 0x7fffffff
      || (receipt.pid as number) <= 1 || (receipt.tid as number) <= 1
      || typeof receipt.serial !== 'bigint' || receipt.serial <= 0n || receipt.serial > 0xffffffffffffffffn
      || typeof receipt.generation !== 'bigint' || receipt.generation < 0n || receipt.generation > 0xffffffffffffffffn
      || !memoryGroupU32(data.root as number, data.replica as number, data.scratch as number,
        data.maximumPhysicalPages as number, data.maximumVirtualPages as number, data.scratchBytes as number)
      || (data.root as number) < G.MEMORY_GROUP_PAGE_BYTES || (data.root as number) % G.MEMORY_GROUP_PAGE_BYTES
      || (data.replica as number) < G.MEMORY_GROUP_PAGE_BYTES || (data.replica as number) % G.MEMORY_GROUP_PAGE_BYTES
      || data.scratch !== (data.replica as number) + G.MEMORY_GROUP_REPLICA_BYTES
      || (data.maximumPhysicalPages as number) < 2 || (data.maximumPhysicalPages as number) > G.MEMORY_GROUP_MAXIMUM_PAGES
      || (data.maximumVirtualPages as number) < 1 || (data.maximumVirtualPages as number) > 65536
      || (data.scratchBytes as number) < G.MEMORY_GROUP_PAGE_BYTES || (data.scratchBytes as number) % G.MEMORY_GROUP_PAGE_BYTES) {
    return fail('Invalid memory-free Worker admission expectation');
  }
  return Object.freeze({ ...data, receipt: Object.freeze(receipt) }) as unknown as Expectation;
}
type ReceivedInitialization =
  | { init: Init; grouped?: GroupedWorkerRuntime; stopped?: undefined }
  | { init?: undefined; grouped?: undefined; stopped: MemoryGroupTaskReceipt };

/** What a Worker entry of Node or a browser runs, from the first message it
 * got. In a memory group that message also says where the program's pages are.
 */
export function openWorkerInitialization(first: unknown): ReceivedInitialization {
  const kind = first && typeof first === 'object' ? Object.getOwnPropertyDescriptor(first, 'type')?.value : undefined;
  if (kind !== 'centralized_init' && kind !== 'centralized_thread_init') return { init: first as Init };
  const { grouped: launch, ...init } = first as Init;
  if (launch === undefined) return { init: first as Init };
  const expected = expectation(launch.expectation), { programBytes: bytes, programModule: module } = init;
  if (init.memory !== undefined || init.pid !== expected.receipt.pid
      || (init.type === 'centralized_thread_init' ? init.tid : init.pid) !== expected.receipt.tid) {
    return fail('A Worker disagrees with its place in its memory group');
  }
  return enter(init, launch.envelope, expected, bytes instanceof SharedArrayBuffer && module ? { bytes, module } : undefined);
}

/** Find the pages of this Worker's program. */
function enter(
  init: object, envelope: unknown, expected: Expectation,
  program: ConstructorParameters<typeof GroupedWorkerRuntime>[2],
): ReceivedInitialization {
  try {
    const grouped = new GroupedWorkerRuntime(envelope, { ...expected, assertLive: () => {} }, program);
    return { init: { ...init, memory: grouped.memory } as Init, grouped };
  } catch (error) {
    // The program can be told to leave before this realm decodes what it got.
    // Keep every identity/layout check; only a genuine RUN=0 launch may finish
    // without constructing a guest instance or an address space.
    try {
      return { stopped: decodeStoppedGroupedWorkerIdentity(envelope, { ...expected, assertLive: () => {} }) };
    } catch { throw error; }
  }
}
