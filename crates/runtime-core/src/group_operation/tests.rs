use super::*;
use crate::{
    group_layout::Layout,
    grouped_exec::tests::{grouped, Fixture as ProcessFixture},
    memory_group::{ImageLayout, MemoryGroupLimits},
};
use wasm_posix_shared::{group_storage::Action, memory_group::TaskAction, retirement_control as R};
use W::{command as C, effect as E};
struct Fixture<H> {
    process: ProcessFixture,
    host: H,
    parent: ReceiptRecord,
    child: ReceiptRecord,
    resource: u64,
}
fn fixture() -> Fixture<impl HostIO> {
    let mut process = ProcessFixture::new();
    let table = &mut process.table;
    table.memory_groups().configure(2048, 1).unwrap();
    let group = table
        .memory_groups()
        .create(MemoryGroupLimits {
            maximum_pages: 2048,
            maximum_processes: 4,
            maximum_tasks: 8,
        })
        .unwrap();
    let mut host = crate::group_test_host::storage_host();
    table
        .memory_groups()
        .create_storage(group, 1, &mut host)
        .unwrap();
    table.join_memory_group_for_test(group, process.pid);
    let parent = table
        .prepare_process_memory_group(group, process.pid)
        .unwrap();
    let layout = Layout::artifact(&grouped(3), 2048).unwrap();
    let descriptor = table
        .memory_groups()
        .prepare_storage_image(
            parent,
            ImageLayout {
                initial_pages: layout.0[0] as u32,
                maximum_pages: 2048,
                scratch_bytes: 65536,
            },
            &mut host,
        )
        .unwrap();
    table
        .memory_group_task_action(parent.record(), TaskAction::Start)
        .unwrap();
    table.memory_groups().publish_storage(parent).unwrap();
    crate::group_place::install_for_test(&layout, table.get_mut(process.pid).unwrap());
    // A real caller is blocked in its mailbox while the kernel copies it.
    // Seed both channel pages so the operation tests catch stale requests.
    for address in [
        layout.0[4] as u32,
        layout.0[4] as u32 + wasm_posix_shared::channel::MIN_CHANNEL_SIZE as u32 - 4,
    ] {
        let entry = host
            .group_memory_atomic_load(
                descriptor.resource,
                descriptor.root
                    + wasm_posix_shared::program_extensions::memory_group_v3::ROOT_HEADER_BYTES
                    + address / 65536 * 4,
            )
            .unwrap();
        host.group_memory_atomic_store(
            descriptor.resource,
            (entry & 0xffff0000) + address % 65536,
            0xa5a5a5a5,
        )
        .unwrap();
    }
    let anchor = layout.0[4] as u32 - wasm_posix_shared::process_memory::FORK_SAVE_BUFFER_SIZE;
    let entry = host
        .group_memory_atomic_load(
            descriptor.resource,
            descriptor.root
                + wasm_posix_shared::program_extensions::memory_group_v3::ROOT_HEADER_BYTES
                + anchor / 65536 * 4,
        )
        .unwrap();
    host.group_memory_atomic_store(
        descriptor.resource,
        (entry & 0xffff0000) + anchor % 65536,
        65536 + 32,
    )
    .unwrap();
    let mut input = [0; W::REQUEST_BYTES];
    input[..4].copy_from_slice(&kind::FORK.to_le_bytes());
    input[4..8]
        .copy_from_slice(&wasm_posix_shared::abi::host_intercepted::SYS_FORK.to_le_bytes());
    let first = table
        .begin_group_operation(parent.record(), &input, &mut host)
        .unwrap();
    let epoch = host
        .group_memory_atomic_load(
            descriptor.resource,
            descriptor.replica
                + wasm_posix_shared::program_extensions::memory_group_v3::REPLICA_REQUEST,
        )
        .unwrap();
    host.group_memory_atomic_store(
        descriptor.resource,
        descriptor.replica
            + wasm_posix_shared::program_extensions::memory_group_v3::REPLICA_ACK,
        epoch,
    )
    .unwrap();
    // This native fixture observes the barrier ACK synchronously. Settle
    // the exact retry observation before polling, just as the platform
    // dispatcher does after its native wait completes. Leaving this pin
    // behind must prevent later image reclamation.
    if first.effect == E::WAIT_NATIVE {
        table.memory_groups().storage_action(parent.record(), Action::SettleNative,
            first.wait_token, 0, &mut host).unwrap();
    }
    let table = &mut process.table;
    let (mut wait, mut child) = (None, 0);
    let mut reply = table.poll_group_operation(parent.record(), first.operation, None, &mut host).unwrap();
    while reply.effect != E::COMPLETE {
        let launch = |fork: ForkLaunch| {
            (child, wait) = (fork.child, Some(fork));
            Ok(77)
        };
        reply = table
            .drive_group_fork(parent.record(), first.operation, &mut host, launch, |_| panic!("the fork failed"))
            .unwrap();
    }
    assert_eq!((reply.errno, reply.value), (0, 77), "the caller waits for the launch");
    assert_eq!(wait.unwrap().continuation, 65536 + 32);
    table.acknowledge_group_operation(parent.record(), first.operation).unwrap();
    let child = table.open_group_place(child, &mut host).unwrap().receipt;
    Fixture { process, host, parent: parent.record(), child, resource: descriptor.resource }
}
fn clone_fixture() -> Fixture<impl HostIO> {
    let mut f = fixture();
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    for (address, value) in [
        (channel + wasm_posix_shared::channel::DATA_OFFSET as u32, 37),
        (
            channel + wasm_posix_shared::channel::DATA_OFFSET as u32 + 4,
            91,
        ),
        (0x12000, 0x1234),
        (0x12004, 0x5678),
    ] {
        clone_word(&mut f, address, Some(value));
    }
    f
}

fn clone_word<H: HostIO>(f: &mut Fixture<H>, address: u32, write: Option<u32>) -> u32 {
    let (store, admission) = f
        .process
        .table
        .memory_groups()
        .storage_owner(f.parent)
        .unwrap();
    let mut memory = HostMemory {
        resource: store.resource(),
        host: &mut f.host,
    };
    if let Some(value) = write {
        store
            .write_execution_word(&mut memory, admission, address, value)
            .unwrap();
    }
    store.execution_word(&memory, admission, address).unwrap()
}

fn completion_capture<H: HostIO>(f: &mut Fixture<H>, syscall: u32, flags: u32)
    -> crate::group_completion::Captured {
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    f.process.table.bind_group_completion_channel(f.parent, channel).unwrap();
    for (offset, value) in [(wasm_posix_shared::channel::STATUS_OFFSET, wasm_posix_shared::ChannelStatus::Pending as u32),
        (wasm_posix_shared::channel::SYSCALL_OFFSET, syscall),
        (wasm_posix_shared::channel::REQUEST_FLAGS_OFFSET, flags)] {
        clone_word(f, channel + offset as u32, Some(value));
    }
    let call = f.process.table.capture_group_channel_request(f.parent, &mut f.host).unwrap();
    if !call.automatic && f.process.table.get(f.parent.pid).unwrap().state == crate::process::ProcessState::Running {
        assert!(matches!(f.process.table.dispatch_group_channel_request(f.parent, call.token, &mut f.host).unwrap(), crate::group_completion::Effect::Dispatch));
    }
    call
}
#[test]
fn grouped_completion_growth_waits_for_kernel_permission_and_allocates_once() {
    use crate::group_completion::Effect as F;
    use wasm_posix_shared::{channel as CH, program_extensions::memory_group_v3 as G};
    let mut f = clone_fixture();
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    f.process.table.bind_group_completion_channel(f.parent, channel).unwrap();
    let (store, admission) = f.process.table.memory_groups().storage_owner(f.parent).unwrap();
    let descriptor = store.descriptor(admission).unwrap();
    let old = f.host.group_memory_atomic_load(f.resource, descriptor.root).unwrap();
    for (offset, value) in [(CH::STATUS_OFFSET, wasm_posix_shared::ChannelStatus::Pending as u32),
        (CH::SYSCALL_OFFSET, wasm_posix_shared::extension_requests::MEMORY_GROUP_GROW_V1),
        (CH::REQUEST_FLAGS_OFFSET, 0), (CH::ARGS_OFFSET, 2), (CH::ARGS_OFFSET + 4, 0)] {
        clone_word(&mut f, channel + offset as u32, Some(value));
    }
    let call = f.process.table.capture_group_channel_request(f.parent, &mut f.host).unwrap();
    f.process.table.get_mut(f.parent.pid).unwrap().state = crate::process::ProcessState::Stopped;
    assert!(matches!(f.process.table.dispatch_group_channel_request(f.parent, call.token, &mut f.host).unwrap(), F::WaitStopped));
    assert_eq!(f.host.group_memory_atomic_load(f.resource, descriptor.root).unwrap(), old);
    f.process.table.get_mut(f.parent.pid).unwrap().state = crate::process::ProcessState::Running;
    f.host.group_memory_atomic_store(f.resource, descriptor.root + G::ROOT_GROW_LOCK, 1).unwrap();
    assert!(matches!(f.process.table.dispatch_group_channel_request(f.parent, call.token, &mut f.host).unwrap(), F::Retry { .. }));
    assert_eq!(f.host.group_memory_atomic_load(f.resource, descriptor.root).unwrap(), old);
    f.host.group_memory_atomic_store(f.resource, descriptor.root + G::ROOT_GROW_LOCK, 0).unwrap();
    let process = f.process.table.get_mut(f.parent.pid).unwrap();
    process.signals.set_action(10, crate::signal::SignalAction {
        handler: crate::signal::SignalHandler::Handler(37), flags: 0, mask: 0,
    }).unwrap();
    assert!(process.raise_for_thread(f.parent.tid, 10));
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { .. }));
    assert_eq!(clone_word(&mut f, channel + CH::RETURN_OFFSET as u32, None), old);
    assert_eq!(clone_word(&mut f, channel + CH::ERRNO_OFFSET as u32, None), 0);
    assert_eq!(f.host.group_memory_atomic_load(f.resource, descriptor.root).unwrap(), old + 2);
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { .. }));
    assert_eq!(f.host.group_memory_atomic_load(f.resource, descriptor.root).unwrap(), old + 2);
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
    assert_eq!(completion_count(&mut f), 0);
    assert!(f.process.table.get(f.parent.pid).unwrap().signal_pending_for(f.parent.tid, 10));
    let ordinary = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, ordinary.token, 0, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, ordinary.token, &mut f.host).unwrap(), F::Published { .. }));
    assert!(!f.process.table.get(f.parent.pid).unwrap().signal_pending_for(f.parent.tid, 10));
    assert_eq!(clone_word(&mut f, channel + CH::SIG_SIGNUM as u32, None), 10);
    f.process.table.acknowledge_group_channel_completion(f.parent, ordinary.token).unwrap();
}

fn completion_count<H: HostIO>(f: &mut Fixture<H>) -> u32 {
    let (store, admission) = f.process.table.memory_groups().storage_owner(f.parent).unwrap();
    store.completion_count(admission).unwrap()
}

#[test]
fn grouped_mapping_defers_orphan_collection_while_notification_queue_is_locked() {
    use wasm_posix_shared::{mmap, program_extensions::memory_group_v3 as L};
    fn mapping<H: HostIO>(f: &mut Fixture<H>, syscall: Syscall, args: [u64; 6], mut contend: bool) -> u32 {
        let mut input = [0; W::REQUEST_BYTES];
        input[..4].copy_from_slice(&kind::MAPPING.to_le_bytes());
        input[4..8].copy_from_slice(&(syscall as u32).to_le_bytes());
        for (index, value) in args.into_iter().enumerate() {
            input[8 + index * 8..16 + index * 8].copy_from_slice(&value.to_le_bytes());
        }
        let mut reply = f.process.table.begin_group_operation(f.parent, &input, &mut f.host).unwrap();
        let token = reply.operation;
        for _ in 0..16 {
            if reply.effect == E::COMPLETE {
                assert_eq!(reply.errno, 0);
                f.process.table.acknowledge_group_operation(f.parent, token).unwrap();
                return reply.value as u32;
            }
            assert!(matches!(reply.effect, E::WAIT_NATIVE | E::YIELD));
            let (store, admission) = f.process.table.memory_groups().storage_owner(f.parent).unwrap();
            let descriptor = store.descriptor(admission).unwrap();
            let epoch = f.host.group_memory_atomic_load(f.resource, descriptor.replica + L::REPLICA_REQUEST).unwrap();
            f.host.group_memory_atomic_store(f.resource, descriptor.replica + L::REPLICA_ACK, epoch).unwrap();
            if reply.effect == E::WAIT_NATIVE {
                f.process.table.memory_groups().storage_action(f.parent, Action::SettleNative,
                    reply.wait_token, 0, &mut f.host).unwrap();
            }
            if contend {
                let mut host = MappingContentionHost(&mut f.host, descriptor.root + L::ROOT_GROW_LOCK, 0);
                let result = f.process.table.poll_group_operation(f.parent, token, None, &mut host);
                assert!(host.2 >= 2, "contention must occur after removed-page inspection");
                f.host.group_memory_atomic_store(f.resource, L::WAIT_HEADER, 0).unwrap();
                reply = result.unwrap();
                contend = false;
            } else {
                reply = f.process.table.poll_group_operation(f.parent, token, None, &mut f.host).unwrap();
            }
        }
        panic!("mapping did not finish");
    }
    fn count<H: HostIO>(f: &mut Fixture<H>, name: &str) -> u32 {
        let (store, _) = f.process.table.memory_groups().storage_owner(f.parent).unwrap();
        let values = store.snapshot(&mut HostMemory { resource: f.resource, host: &mut f.host }).unwrap();
        values[wasm_posix_shared::group_storage::SNAPSHOT_FIELDS.iter().position(|field| *field == name).unwrap()]
    }
    let mut f = clone_fixture();
    let before = count(&mut f, "allocatedPages");
    let address = mapping(&mut f, Syscall::Mmap, [0, 65536, 3,
        u64::from(mmap::MAP_SHARED | mmap::MAP_ANONYMOUS), u64::MAX, 0], false);
    // An inode or descriptor can retain the model beyond the last VMA.
    let model = f.process.table.get(f.parent.pid).unwrap().memory.mappings().iter()
        .find(|mapping| mapping.addr == address as usize).unwrap()
        .file.as_ref().unwrap().group_shared.clone().unwrap();
    mapping(&mut f, Syscall::Munmap, [u64::from(address), 65536, 0, 0, 0, 0], false);
    assert_eq!(count(&mut f, "sharedObjects"), 1);
    assert_eq!(count(&mut f, "sharedImageReferences"), 0);
    drop(model);
    // The orphan is collectible, but an SDK participant owns the queue
    // mutex. Optional collection must not fail an unrelated mapping.
    mapping(&mut f, Syscall::Mmap, [0, 65536, 3,
        u64::from(mmap::MAP_PRIVATE | mmap::MAP_ANONYMOUS), u64::MAX, 0], true);
    assert_eq!(count(&mut f, "sharedObjects"), 1);
    assert_eq!(count(&mut f, "nativeObservers"), 0);
    f.host.group_memory_atomic_store(f.resource, L::WAIT_HEADER, 0).unwrap();
    let group = f.process.table.memory_groups().resolve_group(f.parent.group).unwrap();
    assert_eq!(f.process.table.memory_groups().sweep_storage_objects(group, &mut f.host), Ok(1));
    assert_eq!(count(&mut f, "sharedObjects"), 0);
    assert_eq!(count(&mut f, "allocatedPages"), before + 1);
}
#[test]
fn grouped_completion_admission_reservation_binds_exact_channels_at_full_budget() {
    let (mut f, _, child) = bound_clone();
    let parent_channel = f.process.table.group_task_channel(f.parent).unwrap();
    let child_channel = f.process.table.group_task_channel(child).unwrap();
    assert!(matches!(f.process.table.capture_group_channel_request(f.parent, &mut f.host), Err(Errno::ESRCH)));
    assert!(matches!(f.process.table.capture_group_channel_request(child, &mut f.host), Err(Errno::ESRCH)));
    let held = crate::io_buffer::IO_MEMORY.usage().0;
    let _full = crate::io_buffer::test_budget(held);
    // Wrong channels cannot consume admission. Binding cannot allocate.
    assert_eq!(f.process.table.bind_group_completion_channel(child, parent_channel), Err(Errno::ESRCH));
    for (receipt, channel) in [(f.parent, parent_channel), (child, child_channel)] {
        f.process.table.bind_group_completion_channel(receipt, channel).unwrap();
        f.process.table.bind_group_completion_channel(receipt, channel).unwrap();
        assert_eq!(f.process.table.bind_group_completion_channel(ReceiptRecord { serial: receipt.serial + 1000, ..receipt }, channel), Err(Errno::ESRCH));
    }
    assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
    assert_eq!(completion_count(&mut f), 0);
    f.process.table.detach_group_completion_channel(child).unwrap();
    f.process.table.bind_group_completion_channel(child, child_channel).unwrap();
    assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
    // Bound metadata alone cannot grant a prepared child execution.
    assert!(f.process.table.capture_group_channel_request(child, &mut f.host).is_err());
}
#[test]
fn grouped_completion_actual_kernel_publishes_once_and_holds_until_ack() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    assert_eq!(completion_count(&mut f), 1);
    f.process.table.complete_group_channel_request(f.parent, call.token, 0x1234567800000042, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { relisten: true, terminal: false }));
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, channel, None), wasm_posix_shared::ChannelStatus::Complete as u32);
    assert_eq!(clone_word(&mut f, channel + wasm_posix_shared::channel::RETURN_OFFSET as u32, None), 0x42);
    assert_eq!(clone_word(&mut f, channel + wasm_posix_shared::channel::RETURN_OFFSET as u32 + 4, None), 0x12345678);
    assert_eq!(completion_count(&mut f), 1);
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { relisten: true, terminal: false }));
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
    assert_eq!(completion_count(&mut f), 0);
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host), Err(Errno::ESRCH)));
}
#[test]
fn grouped_completion_observation_settlement_never_grants_cancelled_result_publication() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    f.host.group_memory_atomic_store(f.resource, wasm_posix_shared::program_extensions::memory_group_v3::WAIT_HEADER, 1).unwrap();
    let F::Observe { wait, .. } = f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap() else { panic!("missing native observation"); };
    assert_eq!(f.process.table.acknowledge_group_channel_completion(f.parent, call.token), Err(Errno::EBUSY));
    f.process.table.detach_group_completion_channel(f.parent).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::CancelObservation { .. }));
    assert_eq!(f.process.table.settle_group_completion_observation(f.parent, call.token, wait.token + 1), Err(Errno::ESRCH));
    assert_eq!(completion_count(&mut f), 1);
    f.process.table.settle_group_completion_observation(f.parent, call.token, wait.token).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Discarded));
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, channel, None), wasm_posix_shared::ChannelStatus::Pending as u32);
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
    f.host.group_memory_atomic_store(f.resource, wasm_posix_shared::program_extensions::memory_group_v3::WAIT_HEADER, 0).unwrap();
}
#[test]
fn grouped_completion_stop_holds_result_and_replacement_discards_it() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    f.process.table.get_mut(f.parent.pid).unwrap().state = crate::process::ProcessState::Stopped;
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::WaitStopped));
    assert_eq!(completion_count(&mut f), 1);
    f.process.table.get_mut(f.parent.pid).unwrap().exec_generation += 1;
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Discarded));
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
    assert_eq!(completion_count(&mut f), 0);
}
#[test]
fn grouped_completion_stop_continues_through_actual_rust_selection() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    f.process.table.get_mut(f.parent.pid).unwrap().state = crate::process::ProcessState::Stopped;
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::WaitStopped));
    f.process.table.get_mut(f.parent.pid).unwrap().state = crate::process::ProcessState::Running;
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { .. }));
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
}
#[test]
fn grouped_completion_bad_flags_are_retained_guest_einval_not_kernel_fatal() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, wasm_posix_shared::channel::REQUEST_FLAG_OPAQUE_RECORD);
    assert!(call.invalid);
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { .. }));
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, channel + wasm_posix_shared::channel::ERRNO_OFFSET as u32, None), Errno::EINVAL as u32);
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
    assert_eq!(completion_count(&mut f), 0);
}

#[test]
fn grouped_completion_natural_exit_permit_comes_from_actual_task_removal() {
    use crate::group_completion::Effect as F;
    let (mut f, token, child) = bound_clone();
    thread_until(&mut f, token, child, E::THREAD_SUCCEEDED);
    f.process.table.poll_group_operation(f.parent, token, None, &mut f.host).unwrap();
    f.process.table.acknowledge_group_operation(f.parent, token).unwrap();
    let channel = f.process.table.group_task_channel(child).unwrap();
    f.process.table.bind_group_completion_channel(child, channel).unwrap();
    for (offset, value) in [(wasm_posix_shared::channel::STATUS_OFFSET, wasm_posix_shared::ChannelStatus::Pending as u32),
        (wasm_posix_shared::channel::SYSCALL_OFFSET, wasm_posix_shared::Syscall::Exit as u32),
        (wasm_posix_shared::channel::REQUEST_FLAGS_OFFSET, 0)] { clone_word(&mut f, channel + offset as u32, Some(value)); }
    let call = f.process.table.capture_group_channel_request(child, &mut f.host).unwrap();
    assert!(matches!(f.process.table.dispatch_group_channel_request(child, call.token, &mut f.host).unwrap(), crate::group_completion::Effect::Dispatch));
    // This early attempted claim cannot mint a natural-exit permit.
    f.process.table.note_group_completion_thread_exit(child.pid, child.tid, child.generation, true);
    f.process.table.exit_thread_with_io(child.pid, child.tid, true, &mut f.host).unwrap();
    assert!(f.process.table.validate_task(child.pid, child.tid).is_err());
    f.process.table.detach_group_completion_channel(child).unwrap();
    f.process.table.complete_group_channel_request(child, call.token, -1, Errno::EFAULT as u32).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(child, call.token, &mut f.host).unwrap(), F::Published { relisten: false, terminal: true }));
    assert_eq!(clone_word(&mut f, channel + wasm_posix_shared::channel::RETURN_OFFSET as u32, None), 0);
    assert_eq!(clone_word(&mut f, channel + wasm_posix_shared::channel::ERRNO_OFFSET as u32, None), 0);
    f.process.table.acknowledge_group_channel_completion(child, call.token).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(child, call.token, &mut f.host), Err(Errno::ESRCH)));
}
#[test]
fn grouped_completion_early_exit_claim_cannot_publish_a_detached_live_task() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Exit as u32, 0);
    f.process.table.note_group_completion_thread_exit(f.parent.pid, f.parent.tid, f.parent.generation, true);
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    f.process.table.detach_group_completion_channel(f.parent).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Discarded));
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
}

#[test]
fn grouped_completion_process_exit_then_reaped_terminal_requests_never_dispatch_again() {
    use crate::group_completion::Effect as F;
    use wasm_posix_shared::{channel as C, abi::extended_syscalls::SYS_EXIT_GROUP};
    for reap in [false, true] {
        let mut f = clone_fixture();
        let channel = f.process.table.group_task_channel(f.parent).unwrap();
        let call = completion_capture(&mut f, SYS_EXIT_GROUP, 0);
        // The real exit transition grants terminal custody, including
        // after synthetic init has removed the Process record.
        f.process.table.get_mut(f.parent.pid).unwrap().ppid = 1;
        crate::syscalls::sys_exit(f.process.table.get_mut(f.parent.pid).unwrap(), &mut f.host, 7);
        f.process.table.apply_pending_exits(&mut f.host);
        if reap {
            // This native fixture never constructs a Worker. Retire its
            // exact execution admission before asking init to reap; the
            // separate physical completion hold must survive that step.
            f.process.table.memory_group_task_action(f.parent, wasm_posix_shared::memory_group::TaskAction::BeginRetirement).unwrap();
            f.process.table.memory_group_task_action(f.parent, wasm_posix_shared::memory_group::TaskAction::RetireQuiescent).unwrap();
            let publication = f.process.table.publish_process_exit_with_io(f.parent.pid, &mut f.host).unwrap();
            assert!(publication.reaped_by_init.is_some());
            // A reaped session leader can remain as the kernel's Limbo
            // group identity while this fixture's fork child still lives.
            assert!(f.process.table.get(f.parent.pid).is_none_or(|process|
                process.state == crate::process::ProcessState::Limbo));
            assert!(!f.process.table.procfs_pids().unwrap().contains(&f.parent.pid));
        }
        f.process.table.complete_group_channel_request(f.parent, call.token, -1, Errno::EFAULT as u32).unwrap();
        assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { relisten: true, terminal: true }));
        f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
        for syscall in [wasm_posix_shared::Syscall::Read as u32, wasm_posix_shared::Syscall::Exit as u32] {
            for (offset, value) in [(C::STATUS_OFFSET, wasm_posix_shared::ChannelStatus::Pending as u32),
                (C::SYSCALL_OFFSET, syscall), (C::REQUEST_FLAGS_OFFSET, 0)] {
                clone_word(&mut f, channel + offset as u32, Some(value));
            }
            let terminal = f.process.table.capture_group_channel_request(f.parent, &mut f.host).unwrap();
            assert!(terminal.automatic);
            assert_eq!(f.process.table.complete_group_channel_request(f.parent, terminal.token, 99, 0), Err(Errno::EBUSY));
            assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, terminal.token, &mut f.host).unwrap(), F::Published { relisten, terminal: true } if relisten == (syscall != wasm_posix_shared::Syscall::Exit as u32)));
            if syscall == wasm_posix_shared::Syscall::Read as u32 {
                assert_eq!(clone_word(&mut f, channel + C::ERRNO_OFFSET as u32, None), Errno::EINTR as u32);
                assert_eq!(clone_word(&mut f, channel + C::SIG_SI_CODE as u32, None), 0x4b455854);
            } else {
                assert_eq!(clone_word(&mut f, channel + C::RETURN_OFFSET as u32, None), 0);
            }
            f.process.table.acknowledge_group_channel_completion(f.parent, terminal.token).unwrap();
        }
        assert_eq!(completion_count(&mut f), 0);
    }
}

fn completion_running_child() -> (Fixture<impl HostIO>, ReceiptRecord, u32) {
    let (mut f, token, child) = bound_clone();
    thread_until(&mut f, token, child, E::THREAD_SUCCEEDED);
    f.process.table.poll_group_operation(f.parent, token, None, &mut f.host).unwrap();
    f.process.table.acknowledge_group_operation(f.parent, token).unwrap();
    let channel = f.process.table.group_task_channel(child).unwrap();
    f.process.table.bind_group_completion_channel(child, channel).unwrap();
    (f, child, channel)
}
fn release<H: HostIO>(f: &mut Fixture<H>, program: ReceiptRecord) -> Result<bool, Errno> {
    let gone = crate::group_place::Gone::Surely;
    f.process.table.release_group_place(program.pid, program.generation, gone, &mut f.host)
}
fn finish_native_retirement<H: HostIO>(f: &mut Fixture<H>, receipt: ReceiptRecord, mut reply: Reply) {
    for _ in 0..32 {
        let command = match reply.effect {
            E::COMPLETE => {
                f.process.table.retirement_control(receipt, R::command::ACK, 0, &mut f.host).unwrap();
                return;
            }
            R::DETACH_PLATFORM => R::command::PLATFORM_DETACHED,
            R::CONTAIN_WORKER => {
                let selected = ReceiptRecord::decode(&reply.payload[..32]).unwrap();
                // The fixture bound its main as a browser actor and its
                // constructed pthread as a Node actor.
                let joined = if selected.pid == selected.tid { 0 } else { R::WORKER_JOINED };
                f.process.table.retirement_control(selected, R::command::WORKER_CONTAINED, joined, &mut f.host).unwrap();
                R::command::POLL
            }
            R::DETACH_REFERENCES => {
                let selected = ReceiptRecord::decode(&reply.payload[..32]).unwrap();
                assert_eq!(f.process.table.retirement_control(selected, R::command::BEGIN_REFERENCES, 0, &mut f.host).unwrap().effect, R::DETACH_PLATFORM);
                f.process.table.retirement_control(selected, R::command::REFERENCES_DETACHED, 0, &mut f.host).unwrap();
                R::command::POLL
            }
            effect => panic!("unexpected retirement effect {effect}"),
        };
        reply = f.process.table.retirement_control(receipt, command, 0, &mut f.host).unwrap();
    }
    panic!("retirement did not finish");
}
#[test]
fn reaped_group_leader_limbo_does_not_block_exact_image_retirement() {
    let mut f = clone_fixture();
    let parent = f.parent;
    f.process.table.retirement_control(parent, R::command::BIND_REFERENCES, 0, &mut f.host).unwrap();
    f.process.table.get_mut(parent.pid).unwrap().ppid = 1;
    crate::syscalls::sys_exit(f.process.table.get_mut(parent.pid).unwrap(), &mut f.host, 7);
    f.process.table.apply_pending_exits(&mut f.host);
    // Exit publication can let init reap before the host begins physical
    // retirement. The living child keeps only the leader's group identity.
    let publication = f.process.table.publish_process_exit_with_io(parent.pid, &mut f.host).unwrap();
    assert!(publication.reaped_by_init.is_some());
    assert_eq!(f.process.table.get(parent.pid).unwrap().state, crate::process::ProcessState::Limbo);
    assert!(!f.process.table.procfs_pids().unwrap().contains(&parent.pid));
    assert!(f.process.table.memory_groups().storage_owner(parent).is_ok());
    release(&mut f, parent).unwrap();
    assert!(matches!(f.process.table.memory_groups().storage_owner(parent), Err(Errno::ESRCH)));
    assert_eq!(f.process.table.get(parent.pid).unwrap().state, crate::process::ProcessState::Limbo);
    assert!(f.process.table.memory_groups().storage_owner(f.child).is_ok());
}
#[test]
fn a_thread_that_exited_gives_back_its_part_before_the_program_does() {
    let (mut f, child, _) = completion_running_child();
    let parent = f.parent;
    f.process.table.retirement_control(child, R::command::WORKER_FENCE, 0, &mut f.host).unwrap();
    let thread = f.process.table.retirement_control(child, R::command::BEGIN_THREAD, 0, &mut f.host).unwrap();
    assert!(f.process.table.get_mut(parent.pid).unwrap().record_normal_exit(0));
    assert_eq!(release(&mut f, parent), Err(Errno::EINTR));
    finish_native_retirement(&mut f, child, thread);
    assert_eq!(release(&mut f, parent), Ok(true));
    for task in [child, parent] {
        assert!(matches!(f.process.table.memory_groups().storage_owner(task), Err(Errno::ESRCH)));
    }
    // One whose program was faster has nothing left to give back.
    let late = f.process.table.retirement_control(child, R::command::BEGIN_THREAD, 0, &mut f.host);
    assert!(matches!(late, Err(Errno::ESRCH)));
}
#[test]
fn actual_kernel_credits_a_native_join_after_the_terminal_worker_fence() {
    let (mut f, child, _) = completion_running_child();
    for fact in [R::command::WORKER_FENCE, R::command::NATIVE_JOIN] {
        assert_eq!(f.process.table.retirement_control(child, fact, 0, &mut f.host).unwrap().flags, R::STOP_ACCEPTED);
    }
    // Logical execution retired on the fence. Its later real Node join
    // still satisfies native containment without another platform effect.
    assert_eq!(f.process.table.retirement_control(child, R::command::BEGIN_REFERENCES, 0, &mut f.host).unwrap().effect, R::DETACH_PLATFORM);
}
#[test]
fn grouped_completion_binds_exact_prepared_thread_without_granting_execution() {
    let (mut f, token, child) = bound_clone();
    let channel = f.process.table.group_task_channel(child).unwrap();
    f.process.table.bind_group_completion_channel(child, channel).unwrap();
    assert!(f.process.table.capture_group_channel_request(child, &mut f.host).is_err());
    assert_eq!(completion_count(&mut f), 0);
    thread_until(&mut f, token, child, E::THREAD_SUCCEEDED);
    f.process.table.poll_group_operation(f.parent, token, None, &mut f.host).unwrap();
    f.process.table.acknowledge_group_operation(f.parent, token).unwrap();
    for (offset, value) in [(wasm_posix_shared::channel::STATUS_OFFSET, wasm_posix_shared::ChannelStatus::Pending as u32),
        (wasm_posix_shared::channel::SYSCALL_OFFSET, wasm_posix_shared::Syscall::Read as u32),
        (wasm_posix_shared::channel::REQUEST_FLAGS_OFFSET, 0)] { clone_word(&mut f, channel + offset as u32, Some(value)); }
    let call = f.process.table.capture_group_channel_request(child, &mut f.host).unwrap();
    assert_eq!(f.process.table.complete_group_channel_request(child, call.token, 1, 0), Err(Errno::EBUSY));
    assert!(matches!(f.process.table.dispatch_group_channel_request(child, call.token, &mut f.host).unwrap(), crate::group_completion::Effect::Dispatch));
    f.process.table.complete_group_channel_request(child, call.token, 1, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(child, call.token, &mut f.host).unwrap(), crate::group_completion::Effect::Published { .. }));
    f.process.table.acknowledge_group_channel_completion(child, call.token).unwrap();
}
#[test]
fn grouped_completion_publishes_with_no_signal_scan_allocation_headroom() {
    use crate::group_completion::Effect as F;
    let (mut f, _, _) = completion_running_child();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    let held = crate::io_buffer::IO_MEMORY.usage().0;
    let _budget = crate::io_buffer::test_budget(held);
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { .. }));
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
}

#[test]
fn grouped_completion_preflights_a_siblings_fatal_signal_before_publishing_any_result() {
    use crate::group_completion::Effect as F;
    let (mut f, child, _) = completion_running_child();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    assert!(f.process.table.get_mut(child.pid).unwrap().raise_for_thread(child.tid, 15));
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Discarded));
    assert_eq!(f.process.table.get(child.pid).unwrap().exit_signal, 15);
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, channel, None), wasm_posix_shared::ChannelStatus::Pending as u32);
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
}
#[test]
fn grouped_completion_idle_sibling_keeps_caught_signal_until_its_own_completion() {
    use crate::group_completion::Effect as F;
    use wasm_posix_shared::channel as C;
    let (mut f, child, channel) = completion_running_child();
    let parent = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    let process = f.process.table.get_mut(child.pid).unwrap();
    process.signals.set_action(10, crate::signal::SignalAction {
        handler: crate::signal::SignalHandler::Handler(37), flags: 0, mask: 0,
    }).unwrap();
    assert!(process.raise_for_thread(child.tid, 10));
    f.process.table.complete_group_channel_request(f.parent, parent.token, 51, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, parent.token, &mut f.host).unwrap(), F::Published { .. }));
    assert!(f.process.table.get(child.pid).unwrap().signal_pending_for(child.tid, 10));
    assert_eq!(clone_word(&mut f, channel + C::SIG_SIGNUM as u32, None), 0);
    f.process.table.acknowledge_group_channel_completion(f.parent, parent.token).unwrap();
    for (offset, value) in [(C::STATUS_OFFSET, wasm_posix_shared::ChannelStatus::Pending as u32),
        (C::SYSCALL_OFFSET, wasm_posix_shared::Syscall::Read as u32), (C::REQUEST_FLAGS_OFFSET, 0)] {
        clone_word(&mut f, channel + offset as u32, Some(value));
    }
    let call = f.process.table.capture_group_channel_request(child, &mut f.host).unwrap();
    assert!(matches!(f.process.table.dispatch_group_channel_request(child, call.token, &mut f.host).unwrap(), crate::group_completion::Effect::Dispatch));
    f.process.table.complete_group_channel_request(child, call.token, 52, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(child, call.token, &mut f.host).unwrap(), F::Published { .. }));
    assert!(!f.process.table.get(child.pid).unwrap().signal_pending_for(child.tid, 10));
    assert_eq!(clone_word(&mut f, channel + C::SIG_SIGNUM as u32, None), 10);
    f.process.table.acknowledge_group_channel_completion(child, call.token).unwrap();
}

#[test]
fn grouped_completion_detached_sibling_is_not_selected_for_transport_interrupt() {
    use crate::group_completion::Effect as F;
    use wasm_posix_shared::channel as C;
    let (mut f, child, channel) = completion_running_child();
    let parent = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    for (offset, value) in [(C::STATUS_OFFSET, wasm_posix_shared::ChannelStatus::Pending as u32),
        (C::SYSCALL_OFFSET, wasm_posix_shared::Syscall::Read as u32), (C::REQUEST_FLAGS_OFFSET, 0)] {
        clone_word(&mut f, channel + offset as u32, Some(value));
    }
    let call = f.process.table.capture_group_channel_request(child, &mut f.host).unwrap();
    assert!(matches!(f.process.table.dispatch_group_channel_request(child, call.token, &mut f.host).unwrap(), crate::group_completion::Effect::Dispatch));
    let process = f.process.table.get_mut(child.pid).unwrap();
    process.signals.set_action(10, crate::signal::SignalAction {
        handler: crate::signal::SignalHandler::Handler(37), flags: 0, mask: 0,
    }).unwrap();
    assert!(process.raise_for_thread(child.tid, 10));
    f.process.table.complete_group_channel_request(f.parent, parent.token, 51, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, parent.token, &mut f.host).unwrap(), F::InterruptTransport { receipt, .. } if receipt == child));
    f.process.table.detach_group_completion_channel(child).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, parent.token, &mut f.host).unwrap(), F::Published { .. }));
    assert!(matches!(f.process.table.poll_group_channel_completion(child, call.token, &mut f.host).unwrap(), F::Discarded));
    f.process.table.acknowledge_group_channel_completion(f.parent, parent.token).unwrap();
    f.process.table.acknowledge_group_channel_completion(child, call.token).unwrap();
    assert_eq!(completion_count(&mut f), 0);
}
#[test]
fn grouped_completion_prepares_all_signals_and_selects_transport_interruption_in_rust() {
    use crate::group_completion::Effect as F;
    let (mut f, child, channel) = completion_running_child();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    for (offset, value) in [(wasm_posix_shared::channel::STATUS_OFFSET, wasm_posix_shared::ChannelStatus::Pending as u32),
        (wasm_posix_shared::channel::SYSCALL_OFFSET, wasm_posix_shared::Syscall::Read as u32),
        (wasm_posix_shared::channel::REQUEST_FLAGS_OFFSET, 0)] { clone_word(&mut f, channel + offset as u32, Some(value)); }
    let child_call = f.process.table.capture_group_channel_request(child, &mut f.host).unwrap();
    assert!(matches!(f.process.table.dispatch_group_channel_request(child, child_call.token, &mut f.host).unwrap(), crate::group_completion::Effect::Dispatch));
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    let process = f.process.table.get_mut(child.pid).unwrap();
    process.signals.set_action(10, crate::signal::SignalAction { handler: crate::signal::SignalHandler::Handler(37), flags: 0, mask: 0 }).unwrap();
    process.signals.set_action(12, crate::signal::SignalAction { handler: crate::signal::SignalHandler::Handler(38), flags: 0, mask: 0 }).unwrap();
    assert!(process.raise_for_thread(child.tid, 10));
    assert!(process.raise_for_thread(child.tid, 12));
    let interrupt = f.process.table.group_completion_control(wasm_posix_shared::group_completion::Request {
        receipt: f.parent, command: wasm_posix_shared::group_completion::command::POLL,
        channel: 0, token: call.token, observation: 0, value: 0, errno: 0, argument: 0,
    }, &mut f.host).unwrap();
    assert_eq!(interrupt.effect, wasm_posix_shared::group_completion::effect::INTERRUPT);
    assert_eq!((interrupt.receipt, interrupt.token, interrupt.channel), (child, child_call.token, channel));
    let parent_channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, parent_channel, None), wasm_posix_shared::ChannelStatus::Pending as u32);
    assert_eq!(clone_word(&mut f, channel + wasm_posix_shared::channel::SIG_SIGNUM as u32, None), 10);
    f.process.table.report_group_completion_interrupt(child, child_call.token, true).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { .. }));
    assert!(matches!(f.process.table.poll_group_channel_completion(child, child_call.token, &mut f.host).unwrap(), F::Published { .. }));
    assert_eq!(clone_word(&mut f, channel + wasm_posix_shared::channel::ERRNO_OFFSET as u32, None), Errno::EINTR as u32);
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
    f.process.table.acknowledge_group_channel_completion(child, child_call.token).unwrap();
    // ACK is a host observation, not proof that the guest has consumed its
    // first handler record. A sibling cannot overwrite it with SIGUSR2.
    let next = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, next.token, 52, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, next.token, &mut f.host).unwrap(), F::Published { .. }));
    assert_eq!(clone_word(&mut f, channel + wasm_posix_shared::channel::SIG_SIGNUM as u32, None), 10);
    assert!(f.process.table.get(child.pid).unwrap().signal_pending_for(child.tid, 12));
    f.process.table.acknowledge_group_channel_completion(f.parent, next.token).unwrap();
}
struct CompletionFaultHost<'a, H>(&'a mut H, u32);
macro_rules! required {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {$ (
        fn $name(&mut self, $($arg: $ty),*) -> $ret { self.0.$name($($arg),*) }
    )*};
}
impl<H: HostIO> HostIO for CompletionFaultHost<'_, H> {
required! {
    fn host_close(h: i64) -> Result<(), Errno>;
    fn host_read(h: i64, b: &mut [u8]) -> Result<usize, Errno>;
    fn host_write(h: i64, b: &[u8]) -> Result<usize, Errno>;
    fn host_fstat(h: i64) -> Result<wasm_posix_shared::WasmStat, Errno>;
    fn host_readdir(h: i64, b: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno>;
    fn host_clock_gettime(c: u32) -> Result<(i64, i64), Errno>;
    fn host_ftruncate(h: i64, l: i64) -> Result<(), Errno>;
    fn host_fsync(h: i64) -> Result<(), Errno>;
    fn host_fchmod(h: i64, m: u32) -> Result<bool, Errno>;
    fn host_set_alarm(s: u32) -> Result<(), Errno>;
    fn host_set_posix_timer(t: i32, s: i32, v: i64, i: i64) -> Result<(), Errno>;
    fn host_getrandom(b: &mut [u8]) -> Result<usize, Errno>;
    fn host_net_connect(h: i32, a: &[u8], p: u16, peer: crate::socket::PeerCred) -> Result<(), Errno>;
    fn host_net_connect_status(h: i32) -> Result<(), Errno>;
    fn host_net_send(h: i32, d: &[u8], f: u32) -> Result<usize, Errno>;
    fn host_net_close(h: i32, r: bool) -> Result<(), Errno>;
    fn host_net_recv(h: i32, l: u32, f: u32, b: &mut [u8]) -> Result<usize, Errno>;
    fn host_net_listen(h: i32, p: u16, a: &[u8; 4]) -> Result<(), Errno>;
    fn host_getaddrinfo(n: &[u8], r: &mut [u8]) -> Result<usize, Errno>;
    fn bind_framebuffer(p: i32, a: usize, l: usize, w: u32, h: u32, s: u32, f: u32) -> ();
    fn unbind_framebuffer(p: i32) -> ();
    fn fb_write(p: i32, o: usize, b: &[u8]) -> ();
}
    fn group_memory_pages(&self, r: u64) -> Result<u32, Errno> { self.0.group_memory_pages(r) }
    fn group_memory_atomic_load(&self, r: u64, a: u32) -> Result<u32, Errno> { self.0.group_memory_atomic_load(r,a) }
    fn group_memory_atomic_store(&mut self, r: u64, a: u32, v: u32) -> Result<(), Errno> {
        if v == 0xabcd { self.1 += 1; Err(Errno::EAGAIN) } else { self.0.group_memory_atomic_store(r,a,v) }
    }
    fn group_memory_atomic_compare_exchange(&mut self, r: u64, a: u32, e: u32, v: u32) -> Result<u32, Errno> { self.0.group_memory_atomic_compare_exchange(r,a,e,v) }
    fn group_memory_atomic_notify(&mut self, r: u64, a: u32, n: u32) -> Result<u32, Errno> { self.0.group_memory_atomic_notify(r,a,n) }
}
struct MappingContentionHost<'a, H>(&'a mut H, u32, u32);
impl<H: HostIO> HostIO for MappingContentionHost<'_, H> {
required! {
    fn host_close(h: i64) -> Result<(), Errno>;
    fn host_read(h: i64, b: &mut [u8]) -> Result<usize, Errno>;
    fn host_write(h: i64, b: &[u8]) -> Result<usize, Errno>;
    fn host_fstat(h: i64) -> Result<wasm_posix_shared::WasmStat, Errno>;
    fn host_readdir(h: i64, b: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno>;
    fn host_clock_gettime(c: u32) -> Result<(i64, i64), Errno>;
    fn host_ftruncate(h: i64, l: i64) -> Result<(), Errno>;
    fn host_fsync(h: i64) -> Result<(), Errno>;
    fn host_fchmod(h: i64, m: u32) -> Result<bool, Errno>;
    fn host_set_alarm(s: u32) -> Result<(), Errno>;
    fn host_set_posix_timer(t: i32, s: i32, v: i64, i: i64) -> Result<(), Errno>;
    fn host_getrandom(b: &mut [u8]) -> Result<usize, Errno>;
    fn host_net_connect(h: i32, a: &[u8], p: u16, peer: crate::socket::PeerCred) -> Result<(), Errno>;
    fn host_net_connect_status(h: i32) -> Result<(), Errno>;
    fn host_net_send(h: i32, d: &[u8], f: u32) -> Result<usize, Errno>;
    fn host_net_close(h: i32, r: bool) -> Result<(), Errno>;
    fn host_net_recv(h: i32, l: u32, f: u32, b: &mut [u8]) -> Result<usize, Errno>;
    fn host_net_listen(h: i32, p: u16, a: &[u8; 4]) -> Result<(), Errno>;
    fn host_getaddrinfo(n: &[u8], r: &mut [u8]) -> Result<usize, Errno>;
    fn bind_framebuffer(p: i32, a: usize, l: usize, w: u32, h: u32, s: u32, f: u32) -> ();
    fn unbind_framebuffer(p: i32) -> ();
    fn fb_write(p: i32, o: usize, b: &[u8]) -> ();
}
    fn group_memory_read(&self, r: u64, a: u32, b: &mut [u8]) -> Result<(), Errno> { self.0.group_memory_read(r,a,b) }
    fn group_memory_grow(&mut self, r: u64, n: u32) -> Result<u32, Errno> { self.0.group_memory_grow(r,n) }
    fn group_memory_write(&mut self, r: u64, a: u32, b: &[u8]) -> Result<(), Errno> { self.0.group_memory_write(r,a,b) }
    fn group_memory_fill(&mut self, r: u64, a: u32, n: u32, b: u8) -> Result<(), Errno> { self.0.group_memory_fill(r,a,n,b) }
    fn group_memory_copy(&mut self, r: u64, a: u32, b: u32, n: u32) -> Result<(), Errno> { self.0.group_memory_copy(r,a,b,n) }
    fn group_memory_pages(&self, r: u64) -> Result<u32, Errno> { self.0.group_memory_pages(r) }
    fn group_memory_atomic_load(&self, r: u64, a: u32) -> Result<u32, Errno> { self.0.group_memory_atomic_load(r,a) }
    fn group_memory_atomic_store(&mut self, r: u64, a: u32, v: u32) -> Result<(), Errno> {
        self.0.group_memory_atomic_store(r,a,v)?;
        if a == self.1 && v == 0 {
            self.2 += 1;
            if self.2 == 2 {
                // A participant acquires Q after removed-page inspection
                // releases the root lock and before the optional sweep.
                self.0.group_memory_atomic_store(r, wasm_posix_shared::program_extensions::memory_group_v3::WAIT_HEADER, 1)?;
            }
        }
        Ok(())
    }
    fn group_memory_atomic_compare_exchange(&mut self, r: u64, a: u32, e: u32, v: u32) -> Result<u32, Errno> { self.0.group_memory_atomic_compare_exchange(r,a,e,v) }
    fn group_memory_atomic_notify(&mut self, r: u64, a: u32, n: u32) -> Result<u32, Errno> { self.0.group_memory_atomic_notify(r,a,n) }
}
#[test]
fn grouped_completion_foreign_eagain_is_uncertain_and_never_becomes_a_lock_retry() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, call.token, 0xabcd, 0).unwrap();
    let mut host = CompletionFaultHost(&mut f.host, 0);
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut host).unwrap(), F::Fatal));
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut host).unwrap(), F::Fatal));
    assert_eq!(host.1, 1);
    assert_eq!(completion_count(&mut f), 1);
    assert_eq!(f.process.table.acknowledge_group_channel_completion(f.parent, call.token), Err(Errno::EBUSY));
    assert_eq!(f.host.group_memory_atomic_load(f.resource, wasm_posix_shared::program_extensions::memory_group_v3::WAIT_HEADER).unwrap(), 0);
}

#[test]
fn grouped_completion_failed_signal_copy_retains_first_handler_and_never_dequeues_again() {
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, wasm_posix_shared::Syscall::Read as u32, 0);
    let process = f.process.table.get_mut(f.parent.pid).unwrap();
    for (signal, handler) in [(10, 0xabcd), (12, 0xabce)] {
        process.signals.set_action(signal, crate::signal::SignalAction {
            handler: crate::signal::SignalHandler::Handler(handler), flags: 0, mask: 0,
        }).unwrap();
        assert!(process.raise_for_thread(f.parent.tid, signal));
    }
    let mut host = CompletionFaultHost(&mut f.host, 0);
    assert_eq!(f.process.table.prepare_group_completion_signal(f.parent, false, &mut host), Err(Errno::EIO));
    assert_eq!(f.process.table.prepare_group_completion_signal(f.parent, false, &mut host), Err(Errno::EIO));
    assert_eq!(host.1, 1);
    assert!(f.process.table.get(f.parent.pid).unwrap().signal_pending_for(f.parent.tid, 12));
    assert_eq!(completion_count(&mut f), 1);
    assert_eq!(f.process.table.acknowledge_group_channel_completion(f.parent, call.token), Err(Errno::EBUSY));
}

fn clone_request(flags: u32, parent_tid: u32) -> [u8; W::REQUEST_BYTES] {
    let mut bytes = [0; W::REQUEST_BYTES];
    bytes[..4].copy_from_slice(&kind::CLONE.to_le_bytes());
    bytes[4..8]
        .copy_from_slice(&wasm_posix_shared::abi::extended_syscalls::SYS_CLONE.to_le_bytes());
    for (index, value) in [flags, 0x17000, parent_tid, 0x13000, 0x12004, 0]
        .into_iter()
        .enumerate()
    {
        bytes[8 + index * 8..16 + index * 8].copy_from_slice(&u64::from(value).to_le_bytes());
    }
    bytes
}

#[test]
fn an_operation_waits_for_the_pages_of_a_program_that_has_ended() {
    let mut f = clone_fixture();
    // Nearly all that the group has.
    let mut request = [0; W::REQUEST_BYTES];
    request[..4].copy_from_slice(&kind::MAPPING.to_le_bytes());
    request[4..8].copy_from_slice(&(wasm_posix_shared::Syscall::Mmap as u32).to_le_bytes());
    let taken = f.process.table.memory_groups();
    let group = taken.resolve_group(f.parent.group).unwrap();
    let taken = taken.storage_allocated_pages(group, &mut f.host).unwrap();
    for (index, value) in [0, u64::from(2048 - taken + 1) * 65536, 3, 0x22, u64::MAX, 0].into_iter().enumerate() {
        request[8 + index * 8..16 + index * 8].copy_from_slice(&value.to_le_bytes());
    }
    let request = W::Request::decode(&request).unwrap();
    let mut waits = |f: &mut Fixture<_>| {
        f.process.table.group_operation_awaits_room(f.parent, &request, &mut f.host).unwrap()
    };
    assert!(!waits(&mut f), "nobody is about to give anything back");
    crate::syscalls::sys_exit(f.process.table.get_mut(f.child.pid).unwrap(), &mut f.host, 0);
    assert!(waits(&mut f));
    let gone = crate::group_place::Gone::Perhaps;
    f.process.table.release_group_place(f.child.pid, f.child.generation, gone, &mut f.host).unwrap();
    assert!(!waits(&mut f), "the pages never come back");
}

fn settle_clone_observer<H: HostIO>(f: &mut Fixture<H>, reply: &Reply) {
    if reply.effect == E::WAIT_NATIVE && reply.wait_token != 0 {
        f.process
            .table
            .memory_groups()
            .storage_action(
                f.parent,
                Action::SettleNative,
                reply.wait_token,
                0,
                &mut f.host,
            )
            .unwrap();
    }
}

fn finish_failed_clone<H: HostIO>(f: &mut Fixture<H>, mut reply: Reply) -> Reply {
    for _ in 0..64 {
        match reply.effect {
            E::COMPLETE => return reply,
            E::DETACH_THREAD_BINDING => {
                reply = f
                    .process
                    .table
                    .report_group_thread_binding(f.parent, reply.operation, true, &mut f.host)
                    .unwrap();
                continue;
            }
            E::KERNEL_THREAD_EXIT => {
                let target = f
                    .process
                    .table
                    .group_operation_thread_exit_target(f.parent, reply.operation)
                    .unwrap();
                assert!(!f
                    .process
                    .table
                    .group_operation_thread_exit_clears_child_tid(f.parent, reply.operation)
                    .unwrap());
                let (process, locks) = f
                    .process
                    .table
                    .process_and_advisory_locks(target.pid)
                    .unwrap();
                crate::syscalls::cleanup_exiting_thread_with_state(
                    process,
                    locks,
                    &mut f.host,
                    target.tid,
                )
                .unwrap();
                f.process
                    .table
                    .memory_groups()
                    .note_thread_exit(crate::memory_group::GroupExecution {
                        pid: target.pid,
                        tid: target.tid,
                        exec_generation: target.generation,
                    })
                    .unwrap();
                f.process
                    .table
                    .finish_group_operation_thread_exit(f.parent, reply.operation)
                    .unwrap();
            }
            _ => {}
        }
        if reply.wait_token != 0 {
            f.process
                .table
                .memory_groups()
                .storage_action(
                    f.parent,
                    Action::SettleNative,
                    reply.wait_token,
                    0,
                    &mut f.host,
                )
                .unwrap();
        }
        reply = f
            .process
            .table
            .poll_group_operation(f.parent, reply.operation, None, &mut f.host)
            .unwrap();
    }
    panic!(
        "failed clone retained an unexpected effect {}",
        reply.effect
    );
}

#[test]
fn grouped_clone_preflights_before_allocating_a_task_or_writing_parent_tid() {
    let mut f = clone_fixture();
    for (flags, address, errno) in [
        (0, 0x12000, Errno::ENOSYS),
        (0x390100, 0, Errno::EFAULT),
        (0x390100, 0x12001, Errno::EFAULT),
        (0x390100, 0xffff0000, Errno::EFAULT),
    ] {
        let request = clone_request(flags, address);
        let reply = f
            .process
            .table
            .begin_group_operation(f.parent, &request, &mut f.host)
            .unwrap();
        assert_eq!((reply.effect, reply.errno), (E::COMPLETE, errno as u32));
        assert_eq!(clone_word(&mut f, 0x12000, None), 0x1234);
        f.process
            .table
            .acknowledge_group_operation(f.parent, reply.operation)
            .unwrap();
    }
    let tid = f
        .process
        .table
        .create_thread(f.parent.pid, f.parent.tid, 0, 0, 0)
        .unwrap();
    assert_eq!(
        tid,
        f.child.pid + 1,
        "preflight refusals consumed a task identity"
    );
}

#[test]
fn grouped_clone_cancel_restores_parent_word_and_reclaims_the_exact_task() {
    let mut f = clone_fixture();
    let request = clone_request(0x390100, 0x12000);
    let reply = f
        .process
        .table
        .begin_group_operation(f.parent, &request, &mut f.host)
        .unwrap();
    let offset = W::layout::THREAD_RECEIPT_OFFSET;
    let child = ReceiptRecord::decode(&reply.payload[offset..offset + 32]).unwrap();
    assert_eq!(child.tid, f.child.pid + 1);
    assert_eq!(clone_word(&mut f, 0x12000, None), child.tid);
    assert!(f
        .process
        .table
        .get(child.pid)
        .unwrap()
        .get_thread(child.tid)
        .is_some());
    assert_eq!(
        f.process
            .table
            .memory_group_task_action(child, TaskAction::Start),
        Err(Errno::EBUSY)
    );
    assert_eq!(
        f.process
            .table
            .acknowledge_group_operation(f.parent, reply.operation),
        Err(Errno::EBUSY)
    );
    settle_clone_observer(&mut f, &reply);
    let cancelled = f
        .process
        .table
        .poll_group_operation(
            f.parent,
            reply.operation,
            Some(Errno::EIO as u32),
            &mut f.host,
        )
        .unwrap();
    let done = finish_failed_clone(&mut f, cancelled);
    assert_eq!((done.effect, done.errno), (E::COMPLETE, Errno::EIO as u32));
    assert_ne!(done.flags & flags::THREAD_RETIRED, 0);
    assert_eq!(clone_word(&mut f, 0x12000, None), 0x1234);
    assert_eq!(
        clone_word(&mut f, 0x12004, None),
        0x5678,
        "unstarted failure cleared child_tid"
    );
    assert!(f
        .process
        .table
        .get(child.pid)
        .unwrap()
        .get_thread(child.tid)
        .is_none());
    assert!(f
        .process
        .table
        .memory_groups()
        .resolve_receipt(child)
        .is_err());
    f.process
        .table
        .acknowledge_group_operation(f.parent, done.operation)
        .unwrap();
}

#[test]
fn grouped_clone_cancel_preserves_an_intervening_user_parent_tid_write() {
    let mut f = clone_fixture();
    let reply = f
        .process
        .table
        .begin_group_operation(f.parent, &clone_request(0x390100, 0x12000), &mut f.host)
        .unwrap();
    clone_word(&mut f, 0x12000, Some(0x778899));
    settle_clone_observer(&mut f, &reply);
    let cancelled = f
        .process
        .table
        .poll_group_operation(
            f.parent,
            reply.operation,
            Some(Errno::ENOMEM as u32),
            &mut f.host,
        )
        .unwrap();
    let done = finish_failed_clone(&mut f, cancelled);
    assert_eq!(done.errno, Errno::ENOMEM as u32);
    assert_eq!(clone_word(&mut f, 0x12000, None), 0x778899);
    f.process
        .table
        .acknowledge_group_operation(f.parent, done.operation)
        .unwrap();
}

#[test]
fn grouped_clone_refuses_readonly_parent_tid_without_allocating() {
    let mut f = clone_fixture();
    let (store, admission) = f
        .process
        .table
        .memory_groups()
        .storage_owner(f.parent)
        .unwrap();
    let descriptor = store.descriptor(admission).unwrap();
    let address = descriptor.root
        + wasm_posix_shared::program_extensions::memory_group_v3::ROOT_HEADER_BYTES
        + 4;
    let pte = f
        .host
        .group_memory_atomic_load(f.resource, address)
        .unwrap();
    f.host
        .group_memory_atomic_store(f.resource, address, pte & !2)
        .unwrap();
    let reply = f
        .process
        .table
        .begin_group_operation(f.parent, &clone_request(0x110100, 0x12000), &mut f.host)
        .unwrap();
    assert_eq!(
        (reply.effect, reply.errno),
        (E::COMPLETE, Errno::EFAULT as u32)
    );
    assert_eq!(clone_word(&mut f, 0x12000, None), 0x1234);
    f.process
        .table
        .acknowledge_group_operation(f.parent, reply.operation)
        .unwrap();
    f.host
        .group_memory_atomic_store(f.resource, address, pte)
        .unwrap();
    let tid = f
        .process
        .table
        .create_thread(f.parent.pid, f.parent.tid, 0, 0, 0)
        .unwrap();
    assert_eq!(tid, f.child.pid + 1);
}

#[test]
fn grouped_clone_queued_cancellation_has_no_task_or_parent_tid_effect() {
    let mut f = clone_fixture();
    clone_word(&mut f, 0x12008, Some(0x9abc));
    let first = f
        .process
        .table
        .begin_group_operation(f.parent, &clone_request(0x390100, 0x12000), &mut f.host)
        .unwrap();
    let queued = f
        .process
        .table
        .begin_group_operation(f.parent, &clone_request(0x390100, 0x12008), &mut f.host)
        .unwrap();
    assert_eq!(queued.effect, E::WAIT_OPERATION);
    assert_eq!(clone_word(&mut f, 0x12008, None), 0x9abc);
    let cancelled = f
        .process
        .table
        .poll_group_operation(
            f.parent,
            queued.operation,
            Some(Errno::EIO as u32),
            &mut f.host,
        )
        .unwrap();
    assert_eq!(cancelled.effect, E::COMPLETE);
    assert_eq!(cancelled.flags & flags::THREAD_RETIRED, 0);
    f.process
        .table
        .acknowledge_group_operation(f.parent, cancelled.operation)
        .unwrap();
    settle_clone_observer(&mut f, &first);
    let cancelled = f
        .process
        .table
        .poll_group_operation(
            f.parent,
            first.operation,
            Some(Errno::EIO as u32),
            &mut f.host,
        )
        .unwrap();
    let done = finish_failed_clone(&mut f, cancelled);
    f.process
        .table
        .acknowledge_group_operation(f.parent, done.operation)
        .unwrap();
    assert_eq!(clone_word(&mut f, 0x12008, None), 0x9abc);
    let tid = f
        .process
        .table
        .create_thread(f.parent.pid, f.parent.tid, 0, 0, 0)
        .unwrap();
    assert_eq!(
        tid,
        f.child.pid + 2,
        "queued clone allocated before owning its turn"
    );
}

#[test]
fn grouped_clone_keeps_its_original_entry_until_binding_failure_reclamation() {
    use wasm_posix_shared::program_extensions::memory_group_v3 as G;
    let mut f = clone_fixture();
    let mut reply = f
        .process
        .table
        .begin_group_operation(f.parent, &clone_request(0x390100, 0x12000), &mut f.host)
        .unwrap();
    let offset = W::layout::THREAD_RECEIPT_OFFSET;
    let child = ReceiptRecord::decode(&reply.payload[offset..offset + 32]).unwrap();
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    clone_word(
        &mut f,
        channel + wasm_posix_shared::channel::DATA_OFFSET as u32,
        Some(999),
    );
    for _ in 0..32 {
        if reply.effect == E::PREPARE_THREAD_BINDING {
            break;
        }
        settle_clone_observer(&mut f, &reply);
        let (store, admission) = f
            .process
            .table
            .memory_groups()
            .storage_owner(f.parent)
            .unwrap();
        let descriptor = store.descriptor(admission).unwrap();
        let epoch = f
            .host
            .group_memory_atomic_load(f.resource, descriptor.replica + G::REPLICA_REQUEST)
            .unwrap();
        f.host
            .group_memory_atomic_store(f.resource, descriptor.replica + G::REPLICA_ACK, epoch)
            .unwrap();
        reply = f
            .process
            .table
            .poll_group_operation(f.parent, reply.operation, None, &mut f.host)
            .unwrap();
    }
    assert_eq!(reply.effect, E::PREPARE_THREAD_BINDING);
    assert_eq!(
        u32::from_le_bytes(reply.payload[28..32].try_into().unwrap()),
        37
    );
    assert_eq!(
        u32::from_le_bytes(reply.payload[32..36].try_into().unwrap()),
        91
    );
    assert_eq!(
        ReceiptRecord::decode(&reply.payload[offset..offset + 32]).unwrap(),
        child
    );
    let failed = f
        .process
        .table
        .report_group_thread_binding_failure(f.parent, reply.operation, true, &mut f.host)
        .unwrap();
    let done = finish_failed_clone(&mut f, failed);
    assert_eq!(done.errno, Errno::ENOMEM as u32);
    assert_eq!(clone_word(&mut f, 0x12000, None), 0x1234);
    assert_eq!(clone_word(&mut f, 0x12004, None), 0x5678);
    assert!(f
        .process
        .table
        .memory_groups()
        .resolve_receipt(child)
        .is_err());
    f.process
        .table
        .acknowledge_group_operation(f.parent, done.operation)
        .unwrap();
}

fn bound_clone() -> (Fixture<impl HostIO>, u64, ReceiptRecord) {
    use wasm_posix_shared::program_extensions::memory_group_v3 as G;
    let mut f = clone_fixture();
    let mut reply = f
        .process
        .table
        .begin_group_operation(f.parent, &clone_request(0x390100, 0x12000), &mut f.host)
        .unwrap();
    for _ in 0..32 {
        if reply.effect == E::PREPARE_THREAD_BINDING {
            break;
        }
        settle_clone_observer(&mut f, &reply);
        let (store, admission) = f
            .process
            .table
            .memory_groups()
            .storage_owner(f.parent)
            .unwrap();
        let descriptor = store.descriptor(admission).unwrap();
        let epoch = f
            .host
            .group_memory_atomic_load(f.resource, descriptor.replica + G::REPLICA_REQUEST)
            .unwrap();
        f.host
            .group_memory_atomic_store(f.resource, descriptor.replica + G::REPLICA_ACK, epoch)
            .unwrap();
        reply = f
            .process
            .table
            .poll_group_operation(f.parent, reply.operation, None, &mut f.host)
            .unwrap();
    }
    assert_eq!(reply.effect, E::PREPARE_THREAD_BINDING);
    let offset = W::layout::THREAD_RECEIPT_OFFSET;
    let child = ReceiptRecord::decode(&reply.payload[offset..offset + 32]).unwrap();
    let channel = u32::from_le_bytes(reply.payload[20..24].try_into().unwrap());
    f.process
        .table
        .enter_group_thread_binding(child, reply.operation, channel)
        .unwrap();
    let bound = f
        .process
        .table
        .report_group_thread_binding(f.parent, reply.operation, false, &mut f.host)
        .unwrap();
    assert_eq!(bound.effect, E::THREAD_LAUNCH);
    (f, reply.operation, child)
}

fn thread_native<H: HostIO>(
    f: &mut Fixture<H>,
    token: u64,
    command: u32,
    sequence: u32,
) -> Reply {
    f.process
        .table
        .group_thread_launch_control(f.parent, token, command, sequence, &mut f.host)
        .unwrap()
}
fn thread_step<H: HostIO>(
    f: &mut Fixture<H>,
    token: u64,
    child: ReceiptRecord,
    reply: Reply,
) -> Reply {
    let entered = thread_native(f, token, C::THREAD_NATIVE_ENTERED, reply.length);
    assert_ne!(entered.flags & flags::NATIVE_EXECUTE, 0);
    if reply.effect == E::THREAD_BIND {
        f.process
            .table
            .retirement_control(
                child,
                R::command::BIND_REFERENCES,
                R::NATIVE_JOIN_CAPABILITY,
                &mut f.host,
            )
            .unwrap();
    }
    if reply.effect == E::THREAD_REFERENCES {
        let containment = f.process.table.retirement_control(child, R::command::BEGIN_REFERENCES, 0, &mut f.host).unwrap();
        if containment.effect == R::CONTAIN_WORKER {
            let (store, admission) = f.process.table.memory_groups().storage_owner(child).unwrap();
            let joined = !store.worker_absence(admission).unwrap();
            f.process.table.retirement_control(child, R::command::WORKER_CONTAINED,
                if joined { R::WORKER_JOINED } else { 0 }, &mut f.host).unwrap();
        } else { assert_eq!(containment.effect, R::DETACH_PLATFORM); }
        assert_eq!(
            f.process
                .table
                .retirement_control(child, R::command::BEGIN_REFERENCES, 0, &mut f.host)
                .unwrap()
                .effect,
            R::DETACH_PLATFORM
        );
        f.process
            .table
            .retirement_control(child, R::command::REFERENCES_DETACHED, 0, &mut f.host)
            .unwrap();
    }
    thread_native(f, token, C::THREAD_NATIVE_COMPLETED, reply.length)
}
fn thread_until<H: HostIO>(
    f: &mut Fixture<H>,
    token: u64,
    child: ReceiptRecord,
    effect: u32,
) -> Reply {
    let mut reply = thread_native(f, token, C::THREAD_NATIVE_POLL, 0);
    for _ in 0..32 {
        if reply.effect == effect {
            return reply;
        }
        reply = thread_step(f, token, child, reply);
    }
    panic!(
        "missing native thread effect {effect}, actual {}",
        reply.effect
    );
}

#[test]
fn grouped_clone_native_owner_selects_startup_and_commits_exact_child_result() {
    let (mut f, token, child) = bound_clone();
    let success = thread_until(&mut f, token, child, E::THREAD_SUCCEEDED);
    assert_eq!(success.errno, 0);
    let done = f
        .process
        .table
        .poll_group_operation(f.parent, token, None, &mut f.host)
        .unwrap();
    assert_eq!(
        (done.effect, done.value, done.errno),
        (E::COMPLETE, i64::from(child.tid), 0)
    );
    assert_eq!(clone_word(&mut f, 0x12000, None), child.tid);
    f.process
        .table
        .acknowledge_group_operation(f.parent, token)
        .unwrap();
}

#[test]
fn grouped_clone_native_cancel_before_delivery_reclaims_without_false_worker_absence() {
    let (mut f, token, child) = bound_clone();
    let ready = thread_until(&mut f, token, child, E::THREAD_READY);
    thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, ready.length);
    let failed = thread_native(&mut f, token, C::THREAD_NATIVE_FAILED, ready.length);
    assert_eq!(failed.effect, E::THREAD_CANCEL_NATIVE);
    thread_until(&mut f, token, child, E::THREAD_FAILED);
    let (store, admission) = f
        .process
        .table
        .memory_groups()
        .storage_owner(child)
        .unwrap();
    assert!(
        !store.accepted_worker_fact(admission).unwrap(),
        "kernel non-delivery became a fake native fact"
    );
    let cleanup = f
        .process
        .table
        .poll_group_operation(f.parent, token, None, &mut f.host)
        .unwrap();
    let done = finish_failed_clone(&mut f, cleanup);
    assert_eq!(done.errno, Errno::EIO as u32);
    assert_eq!(clone_word(&mut f, 0x12000, None), 0x1234);
    assert_eq!(clone_word(&mut f, 0x12004, None), 0x5678);
    f.process
        .table
        .acknowledge_group_operation(f.parent, token)
        .unwrap();
}

#[test]
fn grouped_clone_native_stale_observation_cannot_acknowledge_cleanup() {
    let (mut f, token, child) = bound_clone();
    let ready = thread_until(&mut f, token, child, E::THREAD_READY);
    thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, ready.length);
    f.process
        .table
        .poll_group_operation(f.parent, token, Some(Errno::EINTR as u32), &mut f.host)
        .unwrap();
    let stale = thread_native(&mut f, token, C::THREAD_NATIVE_COMPLETED, ready.length);
    assert_eq!(stale.effect, E::THREAD_CANCEL_NATIVE);
    assert_eq!(stale.flags & flags::NATIVE_EXECUTE, 0);
    assert!(matches!(
        f.process.table.group_thread_launch_control(
            f.parent,
            token,
            C::THREAD_NATIVE_COMPLETED,
            stale.length,
            &mut f.host
        ),
        Err(Errno::EBUSY)
    ));
}

#[test]
fn grouped_clone_native_memory_delivery_failure_is_fatal_and_retained() {
    let (mut f, token, child) = bound_clone();
    let delivery = thread_until(&mut f, token, child, E::THREAD_DELIVER);
    thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, delivery.length);
    assert_eq!(clone_word(&mut f, 0x12000, None), child.tid);
    let failure = thread_native(&mut f, token, C::THREAD_NATIVE_FAILED, delivery.length);
    assert_eq!(failure.effect, E::THREAD_FATAL);
    let (store, admission) = f
        .process
        .table
        .memory_groups()
        .storage_owner(child)
        .unwrap();
    assert_eq!(
        store.status(admission).unwrap()
            & wasm_posix_shared::group_storage::status::SOURCE_LIVE,
        0
    );
    let group = f
        .process
        .table
        .memory_groups()
        .resolve_group(child.group)
        .unwrap();
    assert_eq!(
        f.process
            .table
            .memory_groups()
            .snapshot(group)
            .unwrap()
            .quarantined_tasks,
        2
    );
    assert!(f
        .process
        .table
        .get(child.pid)
        .unwrap()
        .get_thread(child.tid)
        .is_some());
    assert_eq!(
        f.process.table.acknowledge_group_operation(f.parent, token),
        Err(Errno::EBUSY)
    );
}

#[test]
fn grouped_clone_native_child_exit_during_delivery_does_not_rollback_creation() {
    let (mut f, token, child) = bound_clone();
    let delivery = thread_until(&mut f, token, child, E::THREAD_DELIVER);
    thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, delivery.length);
    let (process, locks) = f
        .process
        .table
        .process_and_advisory_locks(child.pid)
        .unwrap();
    crate::syscalls::cleanup_exiting_thread_with_state(process, locks, &mut f.host, child.tid)
        .unwrap();
    f.process
        .table
        .memory_groups()
        .note_thread_exit(crate::memory_group::GroupExecution {
            pid: child.pid,
            tid: child.tid,
            exec_generation: child.generation,
        })
        .unwrap();
    let success = thread_native(&mut f, token, C::THREAD_NATIVE_COMPLETED, delivery.length);
    assert_eq!(success.effect, E::THREAD_SUCCEEDED);
    let done = f
        .process
        .table
        .poll_group_operation(f.parent, token, None, &mut f.host)
        .unwrap();
    assert_eq!((done.value, done.errno), (i64::from(child.tid), 0));
    assert_eq!(clone_word(&mut f, 0x12000, None), child.tid);
}

#[test]
fn pthread_constructor_applies_default_stop_and_retries_a_revoked_exact_effect() {
    use crate::process::ProcessState;
    let (mut f, token, child) = bound_clone();
    let start = thread_until(&mut f, token, child, E::THREAD_START);
    assert!(f.process.table.get_mut(child.pid).unwrap().raise_for_thread(child.tid, wasm_posix_shared::signal::SIGSTOP));
    let held = thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, start.length);
    assert_eq!((held.effect, held.delay), (E::YIELD, 0));
    assert_eq!(held.flags & flags::NATIVE_EXECUTE, 0);
    f.process.table.get_mut(child.pid).unwrap().state = ProcessState::Running;
    assert_ne!(thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, start.length).flags & flags::NATIVE_EXECUTE, 0);
    f.process.table.get_mut(child.pid).unwrap().state = ProcessState::Stopped;
    assert_eq!(thread_native(&mut f, token, C::THREAD_NATIVE_VALIDATE, start.length).flags & flags::NATIVE_EXECUTE, 0);
    let retry = thread_native(&mut f, token, C::THREAD_NATIVE_NOT_APPLIED, start.length);
    assert_eq!(retry.effect, E::YIELD);
    assert!(retry.length > start.length);
    f.process.table.get_mut(child.pid).unwrap().state = ProcessState::Running;
    let next = thread_native(&mut f, token, C::THREAD_NATIVE_POLL, 0);
    assert_eq!(next.effect, E::THREAD_START);
    assert_ne!(thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, next.length).flags & flags::NATIVE_EXECUTE, 0);
    assert_eq!(thread_native(&mut f, token, C::THREAD_NATIVE_COMPLETED, next.length).effect, E::THREAD_READY);
}

#[test]
fn grouped_clone_native_stopped_process_cannot_construct_or_deliver() {
    let (mut f, token, child) = bound_clone();
    let start = thread_until(&mut f, token, child, E::THREAD_START);
    f.process.table.get_mut(child.pid).unwrap().state = crate::process::ProcessState::Stopped;
    let gated = thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, start.length);
    assert_eq!(gated.effect, E::YIELD);
    assert_eq!(gated.flags & flags::NATIVE_EXECUTE, 0);
    assert_eq!(gated.delay, 0);
    f.process.table.get_mut(child.pid).unwrap().state = crate::process::ProcessState::Running;
    assert_ne!(
        thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, start.length).flags
            & flags::NATIVE_EXECUTE,
        0
    );
}

#[test]
fn grouped_clone_native_cancellation_waits_for_the_exact_interrupted_observer() {
    let (mut f, token, child) = bound_clone();
    let ready = thread_until(&mut f, token, child, E::THREAD_READY);
    thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, ready.length);
    f.process
        .table
        .poll_group_operation(f.parent, token, Some(Errno::EINTR as u32), &mut f.host)
        .unwrap();
    let cancel = thread_native(&mut f, token, C::THREAD_NATIVE_POLL, 0);
    thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, cancel.length);
    let pending = thread_native(&mut f, token, C::THREAD_NATIVE_COMPLETED, cancel.length);
    assert_eq!(pending.effect, E::YIELD);
    let (store, admission) = f
        .process
        .table
        .memory_groups()
        .storage_owner(child)
        .unwrap();
    assert_eq!(
        store.status(admission).unwrap() & wasm_posix_shared::group_storage::status::STOPPED,
        0
    );
    thread_native(&mut f, token, C::THREAD_NATIVE_TIMEOUT, ready.length);
    assert_eq!(
        thread_native(&mut f, token, C::THREAD_NATIVE_POLL, 0).effect,
        E::YIELD
    );
    thread_native(&mut f, token, C::THREAD_NATIVE_FAILED, ready.length);
    thread_until(&mut f, token, child, E::THREAD_FAILED);
    let cleanup = f
        .process
        .table
        .poll_group_operation(f.parent, token, None, &mut f.host)
        .unwrap();
    let done = finish_failed_clone(&mut f, cleanup);
    assert_eq!(done.errno, Errno::EINTR as u32);
}

#[test]
fn grouped_clone_native_late_uncertain_constructor_still_quarantines_custody() {
    let (mut f, token, child) = bound_clone();
    let start = thread_until(&mut f, token, child, E::THREAD_START);
    thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, start.length);
    f.process
        .table
        .poll_group_operation(f.parent, token, Some(Errno::EIO as u32), &mut f.host)
        .unwrap();
    let late = thread_native(
        &mut f,
        token,
        C::THREAD_NATIVE_CONSTRUCTOR_UNKNOWN,
        start.length,
    );
    assert_eq!(late.effect, E::THREAD_FATAL);
    let group = f
        .process
        .table
        .memory_groups()
        .resolve_group(child.group)
        .unwrap();
    assert_eq!(
        f.process
            .table
            .memory_groups()
            .snapshot(group)
            .unwrap()
            .quarantined_tasks,
        2
    );
    assert_eq!(
        f.process.table.acknowledge_group_operation(f.parent, token),
        Err(Errno::EBUSY)
    );
}

#[test]
fn grouped_clone_native_join_after_non_delivery_stop_keeps_physical_cleanup_owned() {
    let (mut f, token, child) = bound_clone();
    let ready = thread_until(&mut f, token, child, E::THREAD_READY);
    thread_native(&mut f, token, C::THREAD_NATIVE_ENTERED, ready.length);
    thread_native(&mut f, token, C::THREAD_NATIVE_FAILED, ready.length);
    let contain = thread_until(&mut f, token, child, E::THREAD_CONTAIN);
    assert_ne!(
        f.process
            .table
            .retirement_control(child, R::command::NATIVE_JOIN, 0, &mut f.host)
            .unwrap()
            .flags
            & R::STOP_ACCEPTED,
        0
    );
    assert!(f
        .process
        .table
        .memory_groups()
        .resolve_receipt(child)
        .is_err());
    assert!(f.process.table.memory_groups().storage_owner(child).is_ok());
    thread_step(&mut f, token, child, contain);
    thread_until(&mut f, token, child, E::THREAD_FAILED);
    let cleanup = f
        .process
        .table
        .poll_group_operation(f.parent, token, None, &mut f.host)
        .unwrap();
    let done = finish_failed_clone(&mut f, cleanup);
    assert_eq!(done.errno, Errno::EIO as u32);
    assert!(f
        .process
        .table
        .memory_groups()
        .storage_owner(child)
        .is_err());
}

#[test]
fn grouped_clone_native_parent_exit_after_handoff_suppresses_only_publication() {
    let (mut f, token, child) = bound_clone();
    thread_until(&mut f, token, child, E::THREAD_SUCCEEDED);
    f.process.table.get_mut(child.pid).unwrap().state = crate::process::ProcessState::Exited;
    let done = f
        .process
        .table
        .poll_group_operation(f.parent, token, None, &mut f.host)
        .unwrap();
    assert_eq!(
        (done.effect, done.value, done.errno),
        (E::COMPLETE, i64::from(child.tid), 0)
    );
    assert_eq!(done.flags & flags::DELIVER, 0);
    assert!(f
        .process
        .table
        .get(child.pid)
        .unwrap()
        .get_thread(child.tid)
        .is_some());
    assert_eq!(clone_word(&mut f, 0x12000, None), child.tid);
}

#[test]
fn grouped_clone_native_pending_fatal_exit_after_handoff_suppresses_publication() {
    let (mut f, token, child) = bound_clone();
    thread_until(&mut f, token, child, E::THREAD_SUCCEEDED);
    let parent = f.process.table.get_mut(child.pid).unwrap();
    assert_eq!(parent.state, crate::process::ProcessState::Running);
    parent.exit_signal = 9;
    let done = f
        .process
        .table
        .poll_group_operation(f.parent, token, None, &mut f.host)
        .unwrap();
    assert_eq!(
        (done.effect, done.value, done.errno),
        (E::COMPLETE, i64::from(child.tid), 0)
    );
    assert_eq!(done.flags & flags::DELIVER, 0);
    assert!(f.process.table.get(child.pid).unwrap().get_thread(child.tid).is_some());
    assert_eq!(clone_word(&mut f, 0x12000, None), child.tid);
}

#[test]
fn grouped_clone_native_parent_stop_after_handoff_retains_result_until_continue() {
    let (mut f, token, child) = bound_clone();
    thread_until(&mut f, token, child, E::THREAD_SUCCEEDED);
    f.process.table.get_mut(child.pid).unwrap().state = crate::process::ProcessState::Stopped;
    let parked = f
        .process
        .table
        .poll_group_operation(f.parent, token, None, &mut f.host)
        .unwrap();
    assert_eq!(parked.effect, E::YIELD);
    assert_eq!(
        f.process.table.acknowledge_group_operation(f.parent, token),
        Err(Errno::EBUSY)
    );
    f.process.table.get_mut(child.pid).unwrap().state = crate::process::ProcessState::Running;
    let done = f
        .process
        .table
        .poll_group_operation(f.parent, token, None, &mut f.host)
        .unwrap();
    assert_eq!(
        (done.effect, done.value, done.errno),
        (E::COMPLETE, i64::from(child.tid), 0)
    );
    assert_ne!(done.flags & flags::DELIVER, 0);
}

#[test]
fn pthread_layout_and_replay_recipe_come_from_exact_kernel_caller_and_control_owner() {
    use wasm_posix_shared::program_extensions::memory_group_v3 as G;
    let mut f = fixture();
    let (store, admission) = f
        .process
        .table
        .memory_groups()
        .storage_owner(f.parent)
        .unwrap();
    let descriptor = store.descriptor(admission).unwrap();
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    for (offset, value) in [(0, 37), (4, 91)] {
        let address = channel + wasm_posix_shared::channel::DATA_OFFSET as u32 + offset;
        let pte = f
            .host
            .group_memory_atomic_load(
                f.resource,
                descriptor.root + G::ROOT_HEADER_BYTES + address / 65536 * 4,
            )
            .unwrap();
        f.host
            .group_memory_atomic_store(f.resource, (pte & 0xffff0000) + address % 65536, value)
            .unwrap();
    }
    let mut request = [0; W::REQUEST_BYTES];
    request[..4].copy_from_slice(&kind::CLONE.to_le_bytes());
    request[4..8]
        .copy_from_slice(&wasm_posix_shared::abi::extended_syscalls::SYS_CLONE.to_le_bytes());
    for (index, value) in [0x290100u32, 0x12000, 0, 0x13000, 0x14000, 0]
        .into_iter()
        .enumerate()
    {
        request[8 + index * 8..16 + index * 8].copy_from_slice(&u64::from(value).to_le_bytes());
    }
    let mut reply = f
        .process
        .table
        .begin_group_operation(f.parent, &request, &mut f.host)
        .unwrap();
    let offset = W::layout::THREAD_RECEIPT_OFFSET;
    let tid = ReceiptRecord::decode(&reply.payload[offset..offset + 32])
        .unwrap()
        .tid;
    for _ in 0..16 {
        if reply.effect == E::PREPARE_THREAD_BINDING {
            break;
        }
        if reply.wait_token != 0 {
            f.process
                .table
                .memory_groups()
                .storage_action(
                    f.parent,
                    Action::SettleNative,
                    reply.wait_token,
                    0,
                    &mut f.host,
                )
                .unwrap();
        }
        let epoch = f
            .host
            .group_memory_atomic_load(f.resource, descriptor.replica + G::REPLICA_REQUEST)
            .unwrap();
        f.host
            .group_memory_atomic_store(f.resource, descriptor.replica + G::REPLICA_ACK, epoch)
            .unwrap();
        reply = f
            .process
            .table
            .poll_group_operation(f.parent, reply.operation, None, &mut f.host)
            .unwrap();
    }
    assert_eq!(reply.effect, E::PREPARE_THREAD_BINDING);
    let words: alloc::vec::Vec<u32> = reply.payload[..W::layout::THREAD_BYTES]
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    assert_eq!(&words[6..], &[channel, 37, 91, 0x12000, 0x13000, 0x14000]);
    assert_eq!(
        words[5],
        words[0] * 65536
            + wasm_posix_shared::process_memory::THREAD_SLOT_CHANNEL_PRIMARY_PAGE * 65536
    );
    let entry = f
        .process
        .table
        .get(f.parent.pid)
        .unwrap()
        .get_thread(tid)
        .unwrap()
        .grouped_entry
        .unwrap();
    assert_eq!(
        (entry.function, entry.argument, entry.slot_start),
        (37, 91, reply.value as u32)
    );
    // The former preallocated preparation wire is unsupported before
    // it can mint another owner for this already allocated child.
    let mut legacy = request;
    legacy[..4].copy_from_slice(&4u32.to_le_bytes());
    legacy[56..60].copy_from_slice(&tid.to_le_bytes());
    assert!(matches!(
        f.process
            .table
            .begin_group_operation(f.parent, &legacy, &mut f.host),
        Err(Errno::EINVAL)
    ));
    let child = f
        .process
        .table
        .memory_group_task(f.parent.pid, tid)
        .unwrap()
        .unwrap()
        .record();
    assert!(matches!(
        f.process
            .table
            .enter_group_thread_binding(child, 0, words[5]),
        Err(Errno::ESRCH)
    ));
    assert!(matches!(
        f.process
            .table
            .enter_group_thread_binding(child, reply.operation, words[5] + 4),
        Err(Errno::EINVAL)
    ));
    assert!(matches!(
        f.process.table.report_group_thread_binding(
            f.parent,
            reply.operation,
            false,
            &mut f.host
        ),
        Err(Errno::EBUSY)
    ));
    assert_eq!(
        f.process
            .table
            .enter_group_thread_binding(child, reply.operation, words[5])
            .unwrap()
            .effect,
        E::PREPARE_THREAD_BINDING
    );
    assert!(matches!(
        f.process
            .table
            .enter_group_thread_binding(child, reply.operation, words[5]),
        Err(Errno::EBUSY)
    ));
    let failure = f
        .process
        .table
        .report_group_thread_binding_failure(f.parent, reply.operation, false, &mut f.host)
        .unwrap();
    assert_eq!(
        (failure.effect, failure.errno),
        (E::DETACH_THREAD_BINDING, Errno::EIO as u32)
    );
    let exit = f
        .process
        .table
        .report_group_thread_binding(f.parent, reply.operation, true, &mut f.host)
        .unwrap();
    assert_eq!(exit.effect, E::KERNEL_THREAD_EXIT);
    let target = f
        .process
        .table
        .group_operation_thread_exit_target(f.parent, reply.operation)
        .unwrap();
    assert_eq!(target.tid, tid);
    let (process, locks) = f
        .process
        .table
        .process_and_advisory_locks(target.pid)
        .unwrap();
    crate::syscalls::cleanup_exiting_thread_with_state(process, locks, &mut f.host, tid)
        .unwrap();
    f.process
        .table
        .memory_groups()
        .note_thread_exit(crate::memory_group::GroupExecution {
            pid: target.pid,
            tid,
            exec_generation: target.generation,
        })
        .unwrap();
    f.process
        .table
        .finish_group_operation_thread_exit(f.parent, reply.operation)
        .unwrap();
    let retired = f
        .process
        .table
        .poll_group_operation(f.parent, reply.operation, None, &mut f.host)
        .unwrap();
    assert_eq!(
        (retired.effect, retired.errno),
        (E::COMPLETE, Errno::EIO as u32)
    );
    assert_ne!(retired.flags & flags::THREAD_RETIRED, 0);
    assert!(f
        .process
        .table
        .get(target.pid)
        .unwrap()
        .get_thread(tid)
        .is_none());
    assert!(f.process.table.memory_group_task(target.pid, tid).is_err());
    f.process
        .table
        .acknowledge_group_operation(f.parent, reply.operation)
        .unwrap();
}

/// The parent's words at the ends of its mailbox, and the child's.
fn mailbox(f: &mut Fixture<impl HostIO>, program: ReceiptRecord) -> [u32; 2] {
    let channel = f.process.table.get(f.parent.pid).unwrap().main_channel_addr as u32;
    let last = channel + wasm_posix_shared::channel::MIN_CHANNEL_SIZE as u32 - 4;
    let (store, admission) = f.process.table.memory_groups().storage_owner(program).unwrap();
    let memory = HostMemory { resource: store.resource(), host: &mut f.host };
    [channel, last].map(|address| store.execution_word(&memory, admission, address).unwrap())
}

#[test]
fn a_fork_child_does_not_make_its_parents_call_again() {
    let mut f = fixture();
    let (parent, child) = (f.parent, f.child);
    assert_eq!(mailbox(&mut f, parent), [0xa5a5a5a5; 2]);
    assert_eq!(mailbox(&mut f, child), [0; 2]);
    let [parent, child] = [parent, child].map(|program| f.process.table.get(program.pid).unwrap().main_channel_addr);
    assert_eq!(parent, child);
}

/// Fork again. `launch` says what comes of handing over the child.
fn fork_again(
    f: &mut Fixture<impl HostIO>, launch: Result<u64, Errno>,
) -> (Reply, Option<ForkLaunch>, Option<u32>) {
    use wasm_posix_shared::program_extensions::memory_group_v3 as G;
    let mut request = [0; W::REQUEST_BYTES];
    request[..4].copy_from_slice(&kind::FORK.to_le_bytes());
    request[4..8].copy_from_slice(&wasm_posix_shared::abi::host_intercepted::SYS_FORK.to_le_bytes());
    let table = &mut f.process.table;
    let mut reply = table.begin_group_operation(f.parent, &request, &mut f.host).unwrap();
    let operation = reply.operation;
    let (mut made, mut removed) = (None, None);
    for _ in 0..16 {
        let table = &mut f.process.table;
        reply = match reply.effect {
            E::COMPLETE => {
                table.acknowledge_group_operation(f.parent, operation).unwrap();
                return (reply, made, removed);
            }
            E::KERNEL_FORK_MAKE | E::KERNEL_FORK_LAUNCH | E::KERNEL_FORK_REMOVE => {
                let hand_over = |fork| {
                    made = Some(fork);
                    launch
                };
                table.drive_group_fork(f.parent, operation, &mut f.host, hand_over, |pid| removed = Some(pid)).unwrap()
            }
            _ => {
                if reply.wait_token != 0 {
                    let settle = Action::SettleNative;
                    table.memory_groups().storage_action(f.parent, settle, reply.wait_token, 0, &mut f.host).unwrap();
                }
                let (store, admission) = table.memory_groups().storage_owner(f.parent).unwrap();
                let replica = store.descriptor(admission).unwrap().replica;
                let epoch = f.host.group_memory_atomic_load(f.resource, replica + G::REPLICA_REQUEST).unwrap();
                f.host.group_memory_atomic_store(f.resource, replica + G::REPLICA_ACK, epoch).unwrap();
                table.poll_group_operation(f.parent, operation, None, &mut f.host).unwrap()
            }
        };
    }
    panic!("the fork did not end");
}

#[test]
fn a_child_that_cannot_be_launched_leaves_nothing() {
    let mut f = fixture();
    let group = f.process.table.memory_groups().resolve_group(f.parent.group).unwrap();
    let count = |f: &mut Fixture<_>| {
        let groups = f.process.table.memory_groups();
        (groups.snapshot(group).unwrap(), groups.storage_allocated_pages(group, &mut f.host).unwrap())
    };
    let before = count(&mut f);
    let (reply, made, removed) = fork_again(&mut f, Err(Errno::EIO));
    assert_eq!((reply.errno, reply.value), (Errno::EIO as u32, -1));
    assert_eq!(removed, made.map(|fork| fork.child));
    assert_eq!(count(&mut f), before);
}

#[test]
fn a_broken_stack_makes_no_child() {
    let mut f = fixture();
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    let anchor = channel - wasm_posix_shared::process_memory::FORK_SAVE_BUFFER_SIZE;
    for stack in [0, 32, 65536 + 33, 0xffff_0020] {
        clone_word(&mut f, anchor, Some(stack));
        let (reply, made, removed) = fork_again(&mut f, Ok(1));
        assert_eq!((reply.errno, made), (Errno::EFAULT as u32, None), "{stack:x}");
        assert!(removed.is_some());
    }
}
