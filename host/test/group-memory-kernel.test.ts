import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';
import { WasmPosixKernel, getWasmPosixKernelRuntimeAccess } from '../src/kernel';
import { createKernelEntryScopedInstance, type KernelVoidIngressScope } from '../src/kernel-entry-gate';
import { allocateKernelScratchRegion } from '../src/kernel-scratch';
import { ABI_SYSCALLS, HOST_INTERCEPTED_SYSCALLS, MEMORY_GROUP_PROTOCOL as P, ERRNO, THREAD_SLOT_LAUNCH_RECORD_BYTES } from '../src/generated/abi';
import { decodeMemoryGroupReceipt, encodeMemoryGroupReceipt, encodeGroupMemoryLayout, type MemoryGroupTaskReceipt } from '../src/memory-group-protocol';
import { resolveBinary } from '../src/binary-resolver';
import { VirtualPlatformIO } from '../src/vfs/vfs';
import { NodeTimeProvider } from '../src/vfs/time';
import { FixedTreeBackend } from './support/fixed-tree-backend';
import { MEMORY_GROUP_CONTROL, MEMORY_GROUP_REPLICA_REQUEST, MEMORY_GROUP_REPLICA_ACK, MEMORY_GROUP_ROOT_HEADER_BYTES, MEMORY_GROUP_WAIT_HEADER } from '../src/generated/program-extensions';
import { CH_STATUS, CH_SYSCALL, CH_REQUEST_FLAGS, CH_RETURN, CHANNEL_STATUS_PENDING, CHANNEL_STATUS_COMPLETE } from '../src/generated/abi';
import { GroupMemoryTransport, GroupMemoryStorageRefusal, type GroupCompletionRequest } from '../src/group-memory-transport';
import { encodeMemoryGroupCreate } from '../src/memory-group-launch';

it('uses the real Rust kernel for storage preparation, exposure and exact pinned retirement', async () => {
  const io = new VirtualPlatformIO([{ mountPoint: '/', backend: new FixedTreeBackend({ '/': { mode: 0o040755, ino: 1 } }) }], new NodeTimeProvider());
  const kernel = new WasmPosixKernel({ maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true }, io);
  await kernel.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))));
  const access = getWasmPosixKernelRuntimeAccess(kernel);
  const instance = access.instance()!;
  const scratch = allocateKernelScratchRegion(access.memory()!, instance.exports.kernel_alloc_scratch as (size: number) => number,
    4096, 4, 'real kernel group storage test', instance);
  function enter<T>(work: (scope: KernelVoidIngressScope) => T): T {
    let result: T;
    access.gate.runImmediateVoidIngress('real kernel storage operation', scope => { result = work(scope); return undefined; });
    return result!;
  }
  function scalar(name: string, ...args: (number | bigint)[]): number {
    return enter(scope => {
      const fn = createKernelEntryScopedInstance(instance, scope).exports[name];
      if (typeof fn !== 'function') throw Error(`Missing kernel export ${name}`);
      return Number(fn(...args));
    });
  }
  function task(receipt: MemoryGroupTaskReceipt, action: number): number {
    return enter(scope => scratch.withLease(lease => {
      lease.copyFrom(encodeMemoryGroupReceipt(receipt));
      return lease.invokeKernelExportScoped(scope, 'kernel_memory_group_task_action', [lease.exportPointer(0, P.receipt_bytes), P.receipt_bytes, action]);
    }));
  }
  function storage(receipt: MemoryGroupTaskReceipt, action: number, token = 0n, argument = 0): { status: number; bytes: Uint8Array; value: bigint } {
    return enter(scope => scratch.withLease(lease => {
      lease.copyFrom(encodeMemoryGroupReceipt(receipt));
      const status = lease.invokeKernelExportScoped(scope, 'kernel_memory_group_storage_action', [
        lease.exportPointer(0, P.receipt_bytes), P.receipt_bytes, action, token, argument,
        lease.exportPointer(32, P.storage.reply_bytes), P.storage.reply_bytes,
      ]);
      const bytes = status < 0 ? new Uint8Array(P.storage.reply_bytes) : lease.copyOut(32, P.storage.reply_bytes);
      return { status, bytes, value: new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getBigUint64(P.storage.reply_fields.value, true) };
    }));
  }
  try {
    // The kernel creates each group for the process that asks, as it does
    // for a root the host launches, and ends it by its own lifetime rule.
    // One group fills this machine, so the second can exist only once the
    // first has ended and returned its reservation.
    const record = encodeMemoryGroupCreate({ memoryBytes: 32 * 65536, maximumProcesses: 8, maximumTasks: 16 })!;
    const createGroup = (creator: number) => enter(scope => scratch.withLease(lease => {
      lease.copyFrom(record);
      return lease.invokeKernelExportScoped(scope, 'kernel_memory_group_launch_create',
        [creator, lease.exportPointer(0, record.length), record.length]);
    }));
    /** Run the kernel's deferred work, the lifetime pass among it, and list the groups left. */
    const liveGroups = () => {
      scalar('kernel_background_step');
      const groups: number[] = [];
      for (let next = scalar('kernel_memory_group_next', 0); next !== 0; next = scalar('kernel_memory_group_next', next)) groups.push(next);
      return groups;
    };
    expect(scalar('kernel_memory_group_configure_machine', BigInt(32 * 65536), 1, 0)).toBe(0);
    const pid = scalar('kernel_create_process'); expect(pid).toBeGreaterThan(1);
    const group = createGroup(pid); expect(group).toBeGreaterThan(0);
    expect(scalar('kernel_memory_group_storage_ensure', group)).toBe(1);
    expect(scalar('kernel_memory_group_storage_ensure', group)).toBe(0);
    expect(scalar('kernel_memory_group_prepare_process', group, pid, 0, 0)).toBe(0);
    const receipt = enter(scope => scratch.withLease(lease => {
      expect(lease.invokeKernelExportScoped(scope, 'kernel_memory_group_task_receipt', [pid, pid, lease.exportPointer(0, P.receipt_bytes), P.receipt_bytes])).toBe(P.receipt_bytes);
      return decodeMemoryGroupReceipt(lease.copyOut(0, P.receipt_bytes), { group, pid, tid: pid, generation: 0n });
    }));
    const retire = (command: number, identity = receipt, argument = 0) => enter(scope => scratch.withLease(lease => {
      lease.copyFrom(encodeMemoryGroupReceipt(identity));
      const status = lease.invokeKernelExportScoped(scope, 'kernel_group_retirement_control', [
        lease.exportPointer(0, P.receipt_bytes), P.receipt_bytes, command, argument,
        lease.exportPointer(32, P.driver.reply_bytes), P.driver.reply_bytes,
      ]);
      const bytes = status < 0 ? new Uint8Array(P.driver.reply_bytes) : lease.copyOut(32, status);
      const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
      return { status, effect: view.getUint32(P.driver.reply_fields.effect, true),
        flags: view.getUint32(P.driver.reply_fields.flags, true),
        value: Number(view.getBigInt64(P.driver.reply_fields.value, true)),
        parent: view.getUint32(P.driver.reply_fields.length, true),
        pin: view.getBigUint64(P.driver.reply_fields.waitToken, true),
        resource: view.getBigUint64(P.driver.reply_fields.storage + P.storage.reply_fields.resource, true),
        root: view.getUint32(P.driver.reply_fields.storage + P.storage.reply_fields.root, true) };
    }));
    const prepared = enter(scope => scratch.withLease(lease => {
      lease.copyFrom(encodeMemoryGroupReceipt(receipt));
      expect(lease.invokeKernelExportScoped(scope, 'kernel_memory_group_storage_prepare', [
        lease.exportPointer(0, P.receipt_bytes), P.receipt_bytes, 3, 32, 65536,
        lease.exportPointer(32, P.storage.reply_bytes), P.storage.reply_bytes,
      ])).toBe(P.storage.reply_bytes);
      return lease.copyOut(32, P.storage.reply_bytes);
    }));
    const view = new DataView(prepared.buffer, prepared.byteOffset, prepared.byteLength), f = P.storage.reply_fields;
    const resource = view.getBigUint64(f.resource, true), root = view.getUint32(f.root, true), replica = view.getUint32(f.replica, true);
    const memory = access.groupMemory(resource);
    expect(Atomics.load(new Uint32Array(memory.buffer), root / 4)).toBe(3);
    expect(view.getUint32(f.maximumPhysicalPages, true)).toBe(32);
    // A group with a member is not ended, and its backing stays.
    expect(liveGroups()).toEqual([group]);
    expect(access.groupMemory(resource)).toBe(memory);
    const lock = new Int32Array(memory.buffer, MEMORY_GROUP_CONTROL, 1);
    expect(Atomics.compareExchange(lock, 0, 0, 1)).toBe(0);
    try {
      expect(task(receipt, P.task_actions.cancelUnconstructed)).toBe(-ERRNO.EAGAIN);
      expect(storage(receipt, P.storage.actions.describe).status).toBe(P.storage.reply_bytes);
    } finally { Atomics.store(lock, 0, 0); Atomics.notify(lock, 0); }
    // There is no host-callable physical-only cancellation path anymore.
    expect(storage(receipt, 3).status).toBe(-ERRNO.EINVAL);
    expect(task(receipt, P.task_actions.start)).toBe(0);
    expect(storage(receipt, P.storage.actions.publish).status).toBe(P.storage.reply_bytes);
    expect(retire(P.retirement_control.commands.bindReferences).status).toBe(P.driver.reply_bytes);
    expect(retire(P.retirement_control.commands.bindReferences).status).toBe(-ERRNO.EBUSY);
    expect(retire(P.retirement_control.commands.beginReferences).status).toBe(-ERRNO.EBUSY);
    expect(retire(P.retirement_control.commands.referencesDetached).status).toBe(-ERRNO.EBUSY);
    // Drive the real ProcessTable continuation without a second host VM model.
    // This fixture explicitly acknowledges its sole, non-executing replica.
    enter(scope => scratch.withLease(lease => {
      const layout = encodeGroupMemoryLayout(receipt, { initialPages: 3, maximumPages: 32, channel: 65536, mode: 'fresh',
        brkBase: 196608, mmapBase: 196608, brkLimit: 32 * 65536, controlBase: 0, controlEnd: 196608 });
      lease.copyFrom(layout);
      expect(lease.invokeKernelExportScoped(scope, 'kernel_group_memory_layout_install',
        [lease.exportPointer(0, layout.length), layout.length])).toBe(0);
    }));
    // Exercise the actual production marshaller and compiled ProcessTable
    // owner. No TypeScript publication/park/retirement model participates.
    const transport = new GroupMemoryTransport(group, {
      memory: token => access.groupMemory(token),
      settleNative: () => { throw Error('Completion observation must settle through its Rust call owner'); },
    }, scratch, instance);
    const completion = (command: number, request: GroupCompletionRequest = {}, identity = receipt) => {
      // Expected Rust refusals are result values at the ingress boundary.
      // An uncaught callback exception correctly poisons the real kernel gate.
      const result = enter(scope => {
        try { return transport.completion(identity, command, { scope, instance }, request); }
        catch (error) {
          if (error instanceof GroupMemoryStorageRefusal) return error;
          throw error;
        }
      });
      if (result instanceof GroupMemoryStorageRefusal) throw result;
      return result;
    };
    const cp = P.completion;
    const completionWord = (address: number): Int32Array => {
      const pte = Atomics.load(new Uint32Array(memory.buffer), (root + MEMORY_GROUP_ROOT_HEADER_BYTES + Math.floor(address / 65536) * 4) / 4);
      return new Int32Array(memory.buffer, (pte & 0xffff0000) + address % 65536, 1);
    };
    const mailbox = 65536;
    const pending = () => {
      Atomics.store(completionWord(mailbox + CH_SYSCALL), 0, ABI_SYSCALLS.Read);
      Atomics.store(completionWord(mailbox + CH_REQUEST_FLAGS), 0, 0);
      Atomics.store(completionWord(mailbox + CH_STATUS), 0, CHANNEL_STATUS_PENDING);
    };
    const completionHolds = () => enter(scope => {
      const snapshot = transport.trySnapshot({ scope, instance });
      if (snapshot === 'busy') throw Error('Unexpected busy completion inspection');
      return snapshot.pendingCompletions;
    });
    expect(() => completion(cp.commands.bind, { channel: mailbox + 4 })).toThrow(GroupMemoryStorageRefusal);
    expect(completion(cp.commands.bind, { channel: mailbox }).effect).toBe(cp.effects.acknowledged);
    pending();
    const captured = completion(cp.commands.capture);
    expect(captured.effect).toBe(cp.effects.captured);
    expect(captured.token).toBeGreaterThan(0n);
    expect(completionHolds()).toBe(1);
    expect(() => completion(cp.commands.capture)).toThrow(GroupMemoryStorageRefusal);
    expect(() => completion(cp.commands.complete, { token: captured.token, value: 1n })).toThrow(GroupMemoryStorageRefusal);
    expect(completion(cp.commands.dispatch, { token: captured.token }).effect).toBe(cp.effects.dispatch);
    const fullValue = 0x1234567800000042n;
    const published = completion(cp.commands.complete, { token: captured.token, value: fullValue });
    expect(published.effect).toBe(cp.effects.published);
    expect(published.value).toBe(fullValue);
    expect(published.flags & cp.flags.relisten).toBe(cp.flags.relisten);
    const low = Atomics.load(completionWord(mailbox + CH_RETURN), 0) >>> 0;
    const high = Atomics.load(completionWord(mailbox + CH_RETURN + 4), 0) >>> 0;
    expect(BigInt(high) << 32n | BigInt(low)).toBe(fullValue);
    expect(Atomics.load(completionWord(mailbox + CH_STATUS), 0)).toBe(CHANNEL_STATUS_COMPLETE);
    expect(completionHolds()).toBe(1);
    expect(completion(cp.commands.ack, { token: captured.token }).effect).toBe(cp.effects.acknowledged);
    expect(completionHolds()).toBe(0);
    expect(() => completion(cp.commands.poll, { token: captured.token })).toThrow(GroupMemoryStorageRefusal);

    pending();
    Atomics.store(completionWord(mailbox + CH_SYSCALL), 0, ABI_SYSCALLS.Getpid);
    const executed = completion(cp.commands.captureExecute);
    expect(executed.effect).toBe(cp.effects.dispatch);
    expect(executed.flags & cp.flags.executed).toBe(cp.flags.executed);
    expect(executed.value).toBe(BigInt(receipt.pid));
    expect(completionHolds()).toBe(1);
    expect(completion(cp.commands.complete, { token: executed.token, value: executed.value }).effect)
      .toBe(cp.effects.published);
    completion(cp.commands.ack, { token: executed.token });
    expect(completionHolds()).toBe(0);

    pending();
    Atomics.store(completionWord(mailbox + CH_REQUEST_FLAGS), 0, 0x80000000);
    const invalid = completion(cp.commands.captureDispatch);
    expect(invalid.effect).toBe(cp.effects.captured);
    expect(invalid.flags & cp.flags.automatic).toBe(cp.flags.automatic);
    const invalidReply = completion(cp.commands.poll, { token: invalid.token });
    expect(invalidReply.effect).toBe(cp.effects.published);
    expect(invalidReply.errno).toBe(ERRNO.EINVAL);
    completion(cp.commands.ack, { token: invalid.token });
    pending();
    const cancelledCompletion = completion(cp.commands.captureExecute);
    expect(cancelledCompletion.effect).toBe(cp.effects.dispatch);
    expect(cancelledCompletion.flags & cp.flags.executed).toBe(0);
    expect(cancelledCompletion.token).toBeGreaterThan(captured.token);
    expect(cancelledCompletion.syscall).toBe(captured.syscall);
    expect(completionHolds()).toBe(1);
    // The queue address below is the canonical generated WAIT_HEADER, not the
    // allocator lock. It must remain locked until after DETACH selects cancel.
    const waitHeader = new Int32Array(memory.buffer, MEMORY_GROUP_WAIT_HEADER, 1);
    Atomics.store(waitHeader, 0, 1);
    let observed = false;
    try {
      const waiting = completion(cp.commands.complete, { token: cancelledCompletion.token, value: -0x1234567800000042n });
      expect(waiting.effect).toBe(cp.effects.observe);
      expect(waiting.receipt).toEqual(receipt);
      expect(waiting.resource).toBe(resource);
      expect(waiting.observation).toBeGreaterThan(0n);
      const observation = transport.completionObservation(waiting, () => { observed = true; });
      const wait = observation.arm(waiting.expected, waiting.delay);
      expect(wait.async).toBe(true);
      expect(completion(cp.commands.detach).effect).toBe(cp.effects.acknowledged);
      expect(completion(cp.commands.poll, { token: cancelledCompletion.token }).effect).toBe(cp.effects.cancelObservation);
      expect(() => completion(cp.commands.ack, { token: cancelledCompletion.token })).toThrow(GroupMemoryStorageRefusal);
      expect(() => completion(cp.commands.observed, { token: cancelledCompletion.token, observation: waiting.observation + 1n })).toThrow(GroupMemoryStorageRefusal);
      expect(completionHolds()).toBe(1);
      observation.wake();
      if (wait.async) await wait.value;
      expect(observed).toBe(true);
      const discarded = completion(cp.commands.observed, { token: cancelledCompletion.token, observation: waiting.observation });
      expect(discarded.effect).toBe(cp.effects.discarded);
      expect(Atomics.load(completionWord(mailbox + CH_STATUS), 0)).toBe(CHANNEL_STATUS_PENDING);
      expect(completionHolds()).toBe(1);
      expect(completion(cp.commands.ack, { token: cancelledCompletion.token }).effect).toBe(cp.effects.acknowledged);
      expect(completionHolds()).toBe(0);
    } finally {
      Atomics.store(waitHeader, 0, 0);
      Atomics.notify(waitHeader, 0);
    }
    // Leave an idle binding behind deliberately. Actual physical retirement,
    // including the normal raw release boundary, must prune it without a host
    // DETACH callback; otherwise old task metadata accumulates across images.
    expect(completion(cp.commands.bind, { channel: mailbox }).effect).toBe(cp.effects.acknowledged);
    const driver = (command: number, token = 0n, syscall = ABI_SYSCALLS.Mmap, args: readonly bigint[] = [], argument = 0,
      identity = receipt, requestKind: number = P.driver.kinds.mapping) => enter(scope => scratch.withLease(lease => {
      const WIRE_PAYLOAD = P.driver.payload_bytes;
      const protocol = P.driver, wire = new Uint8Array(protocol.request_bytes), request = new DataView(wire.buffer);
      request.setUint32(protocol.request_fields.kind, requestKind, true);
      request.setUint32(protocol.request_fields.syscall, syscall, true);
      args.forEach((value, at) => request.setBigUint64(protocol.request_fields.args + at * 8, value, true));
      const begin = command === protocol.commands.begin, length = begin ? wire.length : 0, output = 416;
      lease.copyFrom(encodeMemoryGroupReceipt(identity)); if (begin) lease.copyFrom(wire, 32);
      const status = lease.invokeKernelExportScoped(scope, 'kernel_group_operation', [
        lease.exportPointer(0, 32), 32, command, token, argument,
        lease.exportPointer(32, length), length, lease.exportPointer(output, protocol.reply_bytes), protocol.reply_bytes,
      ]);
      const bytes = status === protocol.reply_bytes ? lease.copyOut(output, status) : new Uint8Array(protocol.reply_bytes);
      const view = new DataView(bytes.buffer), fields = protocol.reply_fields;
      return { status, effect: view.getUint32(fields.effect, true), errno: view.getUint32(fields.errno, true),
        token: view.getBigUint64(fields.operation, true), pin: view.getBigUint64(fields.waitToken, true),
        value: Number(view.getBigInt64(fields.value, true)), payload: bytes.slice(fields.payload, fields.payload + WIRE_PAYLOAD) };
    }));
    const finish = (initial: ReturnType<typeof driver>) => {
      let result = initial;
      for (let turn = 0; turn < 8 && result.effect !== P.driver.effects.complete; turn++) {
        expect(result.status).toBe(P.driver.reply_bytes);
        if (result.effect === P.driver.effects.native) {
          expect(result.pin).toBeGreaterThan(0n);
          // No engine observer was armed: report its actual unarmed release.
          expect(storage(receipt, P.storage.actions.settleNative, result.pin).status).toBe(P.storage.reply_bytes);
          const request = Atomics.load(new Int32Array(memory.buffer, replica + MEMORY_GROUP_REPLICA_REQUEST, 1), 0);
          Atomics.store(new Int32Array(memory.buffer, replica + MEMORY_GROUP_REPLICA_ACK, 1), 0, request);
        }
        result = driver(P.driver.commands.poll, initial.token);
      }
      expect(result.effect).toBe(P.driver.effects.complete);
      expect(driver(P.driver.commands.ack, result.token).status).toBe(0);
      expect(driver(P.driver.commands.poll, result.token).status).toBe(-ERRNO.ESRCH);
      return result;
    };
    // The canonical clone entry owns identity and the parent-TID transaction
    // before preparation. This fixture constructs no native Worker and reports
    // only the real release of its unarmed progress observation.
    const virtualWord = (address: number) => {
      const pte = Atomics.load(new Uint32Array(memory.buffer), (root + MEMORY_GROUP_ROOT_HEADER_BYTES + Math.floor(address / 65536) * 4) / 4);
      return new Uint32Array(memory.buffer, (pte & 0xffff0000) + address % 65536, 1);
    };
    Atomics.store(virtualWord(0x4000), 0, 0x1234);
    Atomics.store(virtualWord(0x4004), 0, 0x5678);
    // Ordinary/direct clone cannot allocate a grouped task outside its owner.
    const refused = enter(scope => scratch.withLease(lease => lease.invokeKernelExportScoped(scope, 'kernel_thread_create',
      [pid, pid, 0n, lease.exportPointer(0, THREAD_SLOT_LAUNCH_RECORD_BYTES), THREAD_SLOT_LAUNCH_RECORD_BYTES])));
    expect(refused).toBe(-ERRNO.EOPNOTSUPP);
    expect(Atomics.load(virtualWord(0x4000), 0)).toBe(0x1234);
    const cloneArgs = [0x390100n, 0x17000n, 0x4000n, 0x13000n, 0x4004n, 0n];
    const clone = driver(P.driver.commands.begin, 0n, ABI_SYSCALLS.Clone, cloneArgs, 0, receipt, P.driver.kinds.clone);
    expect(clone.status).toBe(P.driver.reply_bytes);
    const cloneOffset = P.driver.thread_receipt_offset;
    const cloneBytes = clone.payload.slice(cloneOffset, cloneOffset + P.receipt_bytes);
    const cloneTid = new DataView(cloneBytes.buffer, cloneBytes.byteOffset, cloneBytes.byteLength).getUint32(P.receipt_fields.tid, true);
    const cloneTask = decodeMemoryGroupReceipt(cloneBytes, { group, pid, tid: cloneTid, generation: receipt.generation });
    expect(cloneTask.tid).toBeGreaterThan(pid);
    expect(Atomics.load(virtualWord(0x4000), 0)).toBe(cloneTask.tid);
    expect(scalar('kernel_validate_task', pid, cloneTask.tid)).toBe(0);
    expect(task(cloneTask, P.task_actions.start)).toBe(-ERRNO.EBUSY);
    expect(driver(P.driver.commands.ack, clone.token).status).toBe(-ERRNO.EBUSY);
    if (clone.effect === P.driver.effects.native) {
      expect(storage(receipt, P.storage.actions.settleNative, clone.pin).status).toBe(P.storage.reply_bytes);
    }
    // The actual Wasm export performs its kernel-owned thread-exit effect;
    // failed construction must not run the guest clear_child_tid side effect.
    const cloneFailure = driver(P.driver.commands.cancel, clone.token, ABI_SYSCALLS.Clone, [], ERRNO.EIO);
    expect(cloneFailure.status).toBe(P.driver.reply_bytes);
    expect(cloneFailure.effect).toBe(P.driver.effects.complete);
    expect(cloneFailure.errno).toBe(ERRNO.EIO);
    expect(Atomics.load(virtualWord(0x4000), 0)).toBe(0x1234);
    expect(Atomics.load(virtualWord(0x4004), 0)).toBe(0x5678);
    expect(scalar('kernel_validate_task', pid, cloneTask.tid)).toBe(-ERRNO.ESRCH);
    expect(task(cloneTask, P.task_actions.start)).toBe(-ERRNO.ESRCH);
    expect(driver(P.driver.commands.ack, clone.token).status).toBe(0);
    const mapping = driver(P.driver.commands.begin, 0n, ABI_SYSCALLS.Mmap, [0n, 65536n, 3n, 0x22n]);
    expect(driver(P.driver.commands.ack, mapping.token).status).toBe(-ERRNO.EBUSY);
    expect(driver(P.driver.commands.poll, mapping.token, ABI_SYSCALLS.Mmap, [], 0,
      { ...receipt, tid: receipt.tid + 1 }).status).toBe(-ERRNO.ESRCH);
    const mapped = finish(mapping); expect(mapped.errno).toBe(0); expect(mapped.value).toBeGreaterThanOrEqual(196608);
    const unmapped = finish(driver(P.driver.commands.begin, 0n, ABI_SYSCALLS.Munmap, [BigInt(mapped.value), 65536n]));
    expect(unmapped.errno).toBe(0);
    const cancelled = driver(P.driver.commands.begin, 0n, ABI_SYSCALLS.Mmap, [0n, 65536n, 3n, 0x22n]);
    expect(cancelled.effect).toBe(P.driver.effects.native);
    const refusal = driver(P.driver.commands.cancel, cancelled.token, ABI_SYSCALLS.Mmap, [], ERRNO.EINTR);
    expect(refusal.effect).toBe(P.driver.effects.complete); expect(refusal.errno).toBe(ERRNO.EINTR);
    expect(driver(P.driver.commands.ack, cancelled.token).status).toBe(0);
    expect(storage(receipt, P.storage.actions.settleNative, cancelled.pin).status).toBe(P.storage.reply_bytes);
    expect(storage(receipt, P.storage.actions.settleNative, cancelled.pin).status).toBe(-ERRNO.ESRCH);
    // A fork cannot consume its allocation or report a host launch before
    // the barrier. Once handed off, the callback must settle before exact
    // transport detach can release the child.
    // Seed the real linked-continuation anchor geometry in this nonexecuting
    // storage fixture; the SDK probes validate actual frame replay.
    const parentPte = Atomics.load(new Uint32Array(memory.buffer), (root + 64) / 4);
    Atomics.store(new Uint32Array(memory.buffer), ((parentPte & 0xffff0000) + 4096) / 4, 65536 + 32);
    let fork = driver(P.driver.commands.begin, 0n, HOST_INTERCEPTED_SYSCALLS.SYS_FORK, [], 0, receipt, P.driver.kinds.fork);
    expect(fork.effect).toBe(P.driver.effects.native);
    expect(driver(P.driver.commands.forkLaunched, fork.token).status).toBe(-ERRNO.EIO);
    expect(storage(receipt, P.storage.actions.settleNative, fork.pin).status).toBe(P.storage.reply_bytes);
    Atomics.store(new Int32Array(memory.buffer, replica + MEMORY_GROUP_REPLICA_ACK, 1), 0,
      Atomics.load(new Int32Array(memory.buffer, replica + MEMORY_GROUP_REPLICA_REQUEST, 1), 0));
    fork = driver(P.driver.commands.poll, fork.token);
    expect(fork.effect).toBe(P.driver.effects.forkLaunch);
    const childPid = new DataView(fork.payload.buffer, fork.payload.byteOffset, fork.payload.byteLength).getUint32(P.receipt_fields.pid, true);
    expect(childPid).toBeGreaterThan(pid);
    expect(scalar('kernel_get_process_state', childPid)).toBeGreaterThanOrEqual(0);
    const cancellation = driver(P.driver.commands.cancel, fork.token, ABI_SYSCALLS.Mmap, [], ERRNO.ENOMEM);
    expect(cancellation.effect).toBe(P.driver.effects.forkLaunch);
    expect(driver(P.driver.commands.ack, fork.token).status).toBe(-ERRNO.EBUSY);
    // This fixture has no Worker to enter the native driver. Settle the
    // callback with its setup refusal and retain the original cancellation.
    const rollback = driver(P.driver.commands.forkSetupFailed, fork.token);
    expect(rollback.effect).toBe(P.driver.effects.forkRemoveTransport);
    expect(scalar('kernel_get_process_state', childPid)).toBeGreaterThanOrEqual(0);
    expect(driver(P.driver.commands.ack, fork.token).status).toBe(-ERRNO.EBUSY);
    expect(driver(P.driver.commands.forkDetached, fork.token, ABI_SYSCALLS.Mmap, [], 0,
      { ...receipt, tid: receipt.tid + 1 }).status).toBe(-ERRNO.ESRCH);
    const removed = driver(P.driver.commands.forkDetached, fork.token);
    expect(removed.effect).toBe(P.driver.effects.complete); expect(removed.errno).toBe(ERRNO.ENOMEM);
    expect(scalar('kernel_get_process_state', childPid)).toBe(-ERRNO.ESRCH);
    expect(driver(P.driver.commands.ack, fork.token).status).toBe(0);
    const first = storage(receipt, P.storage.actions.beginImageOperation).value;
    const middle = storage(receipt, P.storage.actions.beginImageOperation).value;
    const last = storage(receipt, P.storage.actions.beginImageOperation).value;
    expect(first).toBeGreaterThan(0n);
    expect(storage(receipt, P.storage.actions.imageOperationReady, first).value).toBe(1n);
    expect(storage(receipt, P.storage.actions.finishImageOperation, middle).status).toBe(P.storage.reply_bytes);
    expect(storage(receipt, P.storage.actions.imageOperationReady, last).value).toBe(0n);
    expect(storage(receipt, P.storage.actions.beginImagePause).status).toBe(-ERRNO.EBUSY);
    expect(storage(receipt, P.storage.actions.beginImagePause, last).status).toBe(-ERRNO.EAGAIN);
    expect(storage(receipt, P.storage.actions.finishImageOperation, first).status).toBe(P.storage.reply_bytes);
    expect(storage(receipt, P.storage.actions.imageOperationReady, last).value).toBe(1n);
    expect(storage(receipt, P.storage.actions.finishImageOperation, first).status).toBe(-ERRNO.ESRCH);
    expect(task(receipt, P.task_actions.cancelUnconstructed)).toBe(-ERRNO.EBUSY);
    const pin = storage(receipt, P.storage.actions.pinNative, 0n, replica + 8); expect(pin.value).toBeGreaterThan(0n);
    expect(storage(receipt, P.storage.actions.stopImage).status).toBe(P.storage.reply_bytes);
    expect(storage(receipt, P.storage.actions.noteQuiescent).status).toBe(P.storage.reply_bytes);
    expect(storage(receipt, P.storage.actions.revokeSource).status).toBe(P.storage.reply_bytes);
    expect(storage(receipt, P.storage.actions.releaseStoppedImage).status).toBe(-ERRNO.EAGAIN);
    expect(storage(receipt, P.storage.actions.settleNative, pin.value).status).toBe(P.storage.reply_bytes);
    expect(storage(receipt, P.storage.actions.settleNative, pin.value).status).toBe(-ERRNO.ESRCH);
    expect(storage(receipt, P.storage.actions.releaseStoppedImage).status).toBe(-ERRNO.EAGAIN);
    expect(storage(receipt, P.storage.actions.finishImageOperation, last).status).toBe(P.storage.reply_bytes);
    // Native process state remains live: stopped physical backings alone do
    // not authorize discarding this process. Report the actual no-Worker fact.
    const commands = P.retirement_control.commands;
    expect(retire(commands.beginImage).status).toBe(-ERRNO.EBUSY);
    expect(retire(commands.noteWorkerAbsence).status).toBe(P.driver.reply_bytes);
    expect(storage(receipt, P.storage.actions.describe).status).toBe(-ERRNO.EIO);
    const admittedRetirement = retire(commands.beginImage);
    // The logical execution is still owned; Rust waits rather than releasing.
    expect(admittedRetirement.effect).toBe(P.driver.effects.native);
    expect(admittedRetirement.pin).toBeGreaterThan(0n);
    expect(admittedRetirement.resource).toBe(resource);
    expect(admittedRetirement.root).toBe(0);
    expect(retire(commands.ack).status).toBe(-ERRNO.EBUSY);
    expect(storage(receipt, P.storage.actions.releaseStoppedImage).status).toBe(-ERRNO.EAGAIN);
    expect(task(receipt, P.task_actions.beginRetirement)).toBe(0);
    expect(task(receipt, P.task_actions.retireQuiescent)).toBe(0);
    expect(storage(receipt, P.storage.actions.settleNative, admittedRetirement.pin).status).toBe(P.storage.reply_bytes);
    expect(retire(commands.poll).effect).toBe(P.retirement_control.detach_platform);
    // A stopped execution is not native containment. Rust selects the exact
    // platform operation before granting reference disposal, even here where
    // this fixture never constructs a Worker.
    expect(retire(commands.workerContained).status).toBe(-ERRNO.EBUSY);
    expect(retire(commands.platformDetached).effect).toBe(P.retirement_control.contain_worker);
    expect(retire(commands.workerContained, { ...receipt, serial: receipt.serial + 1n }).status).toBe(-ERRNO.ESRCH);
    expect(retire(commands.workerContained, receipt, P.retirement_control.worker_joined).status).toBe(-ERRNO.EINVAL);
    expect(storage(receipt, P.storage.actions.releaseStoppedImage).status).toBe(-ERRNO.EAGAIN);
    expect(retire(commands.workerContained).effect).toBe(P.driver.effects.complete);
    expect(retire(commands.workerContained).status).toBe(-ERRNO.EBUSY);
    expect(retire(commands.poll).effect).toBe(P.retirement_control.detach_references);
    expect(retire(commands.platformDetached).status).toBe(-ERRNO.EBUSY);
    expect(retire(commands.referencesDetached, { ...receipt, serial: receipt.serial + 1n }).status).toBe(-ERRNO.ESRCH);
    expect(retire(commands.beginReferences).effect).toBe(P.retirement_control.detach_platform);
    expect(retire(commands.referencesDetached).effect).toBe(P.driver.effects.complete);
    expect(retire(commands.referencesDetached).status).toBe(-ERRNO.EBUSY);
    expect(retire(commands.ack).status).toBe(-ERRNO.EBUSY);
    expect(retire(commands.poll, { ...receipt, generation: 1n }).status).toBe(-ERRNO.ESRCH);
    // Even with all execution and native pins gone, the controller still
    // requires actual host detachment. The low-level release cannot bypass it.
    expect(storage(receipt, P.storage.actions.releaseStoppedImage).status).toBe(-ERRNO.EAGAIN);
    expect(storage(receipt, P.storage.actions.status).status).toBe(P.storage.reply_bytes);
    expect(retire(commands.poll).effect).toBe(P.driver.effects.complete);
    expect(storage(receipt, P.storage.actions.status).status).toBe(-ERRNO.ESRCH);
    expect(() => completion(cp.commands.detach)).toThrow(GroupMemoryStorageRefusal);
    expect(retire(commands.ack).status).toBe(P.driver.reply_bytes);
    expect(retire(commands.ack).status).toBe(-ERRNO.ESRCH);
    // Its only member's image retired, so the kernel ended the group: the
    // backing is dropped and the reservation returned.
    expect(liveGroups()).toEqual([]);
    expect(() => access.groupMemory(resource)).toThrow();
    expect(scalar('kernel_remove_process', pid)).toBe(0);

    // A stop continuation owns its exit event independently of the native
    // process. A real parent may reap before the host can publish onExit.
    const nextPid = scalar('kernel_create_process');
    const nextGroup = createGroup(nextPid);
    expect(nextGroup).toBeGreaterThan(group);
    expect(scalar('kernel_memory_group_storage_ensure', nextGroup)).toBe(1);
    expect(scalar('kernel_memory_group_prepare_process', nextGroup, nextPid, 0, 0)).toBe(0);
    const nextReceipt = enter(scope => scratch.withLease(lease => {
      expect(lease.invokeKernelExportScoped(scope, 'kernel_memory_group_task_receipt',
        [nextPid, nextPid, lease.exportPointer(0, P.receipt_bytes), P.receipt_bytes])).toBe(P.receipt_bytes);
      return decodeMemoryGroupReceipt(lease.copyOut(0, P.receipt_bytes), { group: nextGroup, pid: nextPid, tid: nextPid, generation: 0n });
    }));
    const nextPrepared = enter(scope => scratch.withLease(lease => {
      lease.copyFrom(encodeMemoryGroupReceipt(nextReceipt));
      expect(lease.invokeKernelExportScoped(scope, 'kernel_memory_group_storage_prepare', [
        lease.exportPointer(0, P.receipt_bytes), P.receipt_bytes, 3, 32, 65536,
        lease.exportPointer(32, P.storage.reply_bytes), P.storage.reply_bytes,
      ])).toBe(P.storage.reply_bytes);
      return lease.copyOut(32, P.storage.reply_bytes);
    }));
    const nextView = new DataView(nextPrepared.buffer, nextPrepared.byteOffset, nextPrepared.byteLength);
    const nextMemory = access.groupMemory(nextView.getBigUint64(f.resource, true));
    const nextRoot = nextView.getUint32(f.root, true);
    expect(task(nextReceipt, P.task_actions.start)).toBe(0);
    expect(storage(nextReceipt, P.storage.actions.publish).status).toBe(P.storage.reply_bytes);
    enter(scope => scratch.withLease(lease => {
      const layout = encodeGroupMemoryLayout(nextReceipt, { initialPages: 3, maximumPages: 32, channel: mailbox, mode: 'fresh',
        brkBase: 196608, mmapBase: 196608, brkLimit: 32 * 65536, controlBase: 0, controlEnd: 196608 });
      lease.copyFrom(layout);
      expect(lease.invokeKernelExportScoped(scope, 'kernel_group_memory_layout_install',
        [lease.exportPointer(0, layout.length), layout.length])).toBe(0);
    }));
    const nextTransport = new GroupMemoryTransport(nextGroup, {
      memory: token => access.groupMemory(token),
      settleNative: () => { throw Error('Completion observation must settle through its Rust call owner'); },
    }, scratch, instance);
    const nextCompletion = (command: number, request: GroupCompletionRequest = {}) =>
      enter(scope => nextTransport.completion(nextReceipt, command, { scope, instance }, request));
    const nextStatusWord = (() => {
      const address = mailbox + CH_STATUS;
      const pte = Atomics.load(new Uint32Array(nextMemory.buffer),
        (nextRoot + MEMORY_GROUP_ROOT_HEADER_BYTES + Math.floor(address / 65536) * 4) / 4);
      return new Int32Array(nextMemory.buffer, (pte & 0xffff0000) + address % 65536, 1);
    })();
    expect(nextCompletion(cp.commands.bind, { channel: mailbox }).effect).toBe(cp.effects.acknowledged);
    expect(retire(commands.beginStop, nextReceipt).status).toBe(-ERRNO.EBUSY);
    const parent = scalar('kernel_get_parent_pid', nextPid);
    expect(scalar('kernel_set_current_tid', nextPid, nextPid)).toBe(0);
    // A Worker can publish a request and park just as its process is killed.
    // Parked, it counts as quiescent, so the stop below can finish before the
    // host's already-scheduled dispatch of that request runs.
    Atomics.store(nextStatusWord, 0, CHANNEL_STATUS_PENDING);
    expect(scalar('kernel_commit_process_exit', 37)).toBe(37);
    expect(retire(commands.beginStop, nextReceipt, nextPid + 10000).status).toBe(-ERRNO.ESRCH);
    expect(retire(commands.beginStop, nextReceipt).effect).toBe(P.retirement_control.wait_workers);
    expect(retire(commands.workersStopped, nextReceipt).status).toBe(-ERRNO.EBUSY);
    expect(retire(commands.ackStop, nextReceipt).status).toBe(-ERRNO.EBUSY);
    expect(storage(nextReceipt, P.storage.actions.noteQuiescent).status).toBe(P.storage.reply_bytes);
    expect(task(nextReceipt, P.task_actions.beginRetirement)).toBe(0);
    expect(task(nextReceipt, P.task_actions.retireQuiescent)).toBe(0);
    expect(scalar('kernel_reap_process', nextPid)).toBe(0);
    expect(scalar('kernel_get_process_state', nextPid)).toBe(-ERRNO.ESRCH);
    const stopped = retire(commands.workersStopped, nextReceipt);
    expect(stopped.effect).toBe(P.driver.effects.complete);
    expect(stopped.flags & P.retirement_control.publish_exit).toBe(P.retirement_control.publish_exit);
    expect(stopped.value).toBe(37); expect(stopped.parent).toBe(parent);
    expect(retire(commands.beginImage, nextReceipt).status).toBe(-ERRNO.EBUSY);
    expect(retire(commands.ackStop, nextReceipt).status).toBe(P.driver.reply_bytes);
    expect(retire(commands.ackStop, nextReceipt).status).toBe(-ERRNO.ESRCH);
    // That late dispatch finds the image stopped. Rust answers it as TERMINAL
    // answers a stopped image: nothing to capture, and the channel is left
    // alone for the Worker's retirement. Before, it refused with ESRCH and the
    // host stopped the whole kernel.
    for (const command of [cp.commands.capture, cp.commands.captureDispatch, cp.commands.captureExecute]) {
      const late = nextCompletion(command);
      expect(late.effect).toBe(cp.effects.acknowledged);
      expect(late.token).toBe(0n);
    }
    expect(Atomics.load(nextStatusWord, 0)).toBe(CHANNEL_STATUS_PENDING);
    expect(retire(commands.beginImage, nextReceipt).effect).toBe(P.retirement_control.detach_platform);
    expect(retire(commands.platformDetached, nextReceipt).effect).toBe(P.driver.effects.complete);
    expect(retire(commands.ack, nextReceipt).status).toBe(P.driver.reply_bytes);
    expect(liveGroups()).toEqual([]);
  } finally { scratch.revoke(); }
}, 30_000);
