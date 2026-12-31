use super::*;
use crate::{
    group_layout::Layout,
    grouped_exec::tests::{grouped, Fixture as ProcessFixture},
    memory_group::{ImageLayout, MemoryGroupLimits},
};
use kandelo_shared::{group_storage::Action, memory_group::TaskAction};
use Effect as E;
use crate::{group_test_host::Host, wait_queue::MonotonicNs};
/// Stands for the launch of a child, which ends as `launch` says.
struct Launches {
    launch: Result<(), Errno>,
    made: Option<ForkLaunch>,
    removed: Option<u32>,
}
impl Launches {
    fn new(launch: Result<(), Errno>) -> Self {
        Self { launch, made: None, removed: None }
    }
}
impl Forks for Launches {
    fn launch(&mut self, caller: ReceiptRecord, token: u64, fork: ForkLaunch) -> Result<(), Errno> {
        self.made = Some(fork);
        self.launch?;
        // Nobody waits when a test takes each step itself.
        let _ = crate::wait_park::with(|parks| parks.turn_into_launch(caller.group, token, LAUNCH));
        Ok(())
    }
    fn remove(&mut self, child: u32) {
        self.removed = Some(child);
    }
}
/// The number of a child's launch.
const LAUNCH: u64 = 7;
const FORK: Request = Request { kind: Kind::Fork, syscall: kandelo_shared::abi::host_intercepted::SYS_FORK, args: [0; 6] };

struct Fixture<H> {
    process: ProcessFixture,
    host: H,
    parent: ReceiptRecord,
    child: ReceiptRecord,
    resource: u64,
}
fn fixture() -> Fixture<Host> {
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
    table.get_mut(process.pid).unwrap().thread_slots.configure(73, layout.1);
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
    host.runs(process.pid, descriptor.root);
    crate::group_place::install_for_test(&layout, table.get_mut(process.pid).unwrap());
    // A real caller is blocked in its mailbox while the kernel copies it.
    // Seed both channel pages so the operation tests catch stale requests.
    for address in [
        layout.0[4] as u32,
        layout.0[4] as u32 + kandelo_shared::channel::MIN_CHANNEL_SIZE as u32 - 4,
    ] {
        let entry = host
            .group_memory_atomic_load(
                descriptor.resource,
                descriptor.root
                    + kandelo_shared::program_extensions::memory_group_v3::ROOT_HEADER_BYTES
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
    let anchor = layout.0[4] as u32 - kandelo_shared::process_memory::FORK_SAVE_BUFFER_SIZE;
    let entry = host
        .group_memory_atomic_load(
            descriptor.resource,
            descriptor.root
                + kandelo_shared::program_extensions::memory_group_v3::ROOT_HEADER_BYTES
                + anchor / 65536 * 4,
        )
        .unwrap();
    host.group_memory_atomic_store(
        descriptor.resource,
        (entry & 0xffff0000) + anchor % 65536,
        65536 + 32,
    )
    .unwrap();
    let operation = table.admit_group_operation(parent.record(), FORK, [0; PAYLOAD_BYTES], Look::Now).unwrap();
    let first = table.poll_group_operation(parent.record(), operation, &mut host).unwrap();
    let epoch = host
        .group_memory_atomic_load(
            descriptor.resource,
            descriptor.replica
                + kandelo_shared::program_extensions::memory_group_v3::REPLICA_REQUEST,
        )
        .unwrap();
    host.group_memory_atomic_store(
        descriptor.resource,
        descriptor.replica
            + kandelo_shared::program_extensions::memory_group_v3::REPLICA_ACK,
        epoch,
    )
    .unwrap();
    // This native fixture observes the barrier ACK synchronously. Settle
    // the exact retry observation before polling, just as the platform
    // dispatcher does after its native wait completes. Leaving this pin
    // behind must prevent later image reclamation.
    if first.effect == E::WaitWord {
        table.memory_groups().storage_action(parent.record(), Action::SettleNative,
            first.wait_token, 0, &mut host).unwrap();
    }
    let table = &mut process.table;
    let mut launches = Launches::new(Ok(()));
    let mut step = table.poll_group_operation(parent.record(), operation, &mut host).unwrap();
    while step.effect != E::Complete {
        step = table.drive_group_fork(parent.record(), operation, &mut host, &mut launches).unwrap();
    }
    assert_eq!((step.errno, launches.removed), (0, None));
    let ForkLaunch { child, continuation, .. } = launches.made.unwrap();
    assert_eq!(continuation, 65536 + 32);
    table.acknowledge_group_operation(parent.record(), operation).unwrap();
    let child = table.open_group_place(child, &mut host).unwrap().receipt;
    Fixture { process, host, parent: parent.record(), child, resource: descriptor.resource }
}
fn clone_fixture() -> Fixture<Host> {
    let mut f = fixture();
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    for (address, value) in [
        (channel + kandelo_shared::channel::DATA_OFFSET as u32, 37),
        (
            channel + kandelo_shared::channel::DATA_OFFSET as u32 + 4,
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
    for (offset, value) in [(kandelo_shared::channel::STATUS_OFFSET, kandelo_shared::ChannelStatus::Pending as u32),
        (kandelo_shared::channel::SYSCALL_OFFSET, syscall),
        (kandelo_shared::channel::REQUEST_FLAGS_OFFSET, flags)] {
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
    use kandelo_shared::{channel as CH, program_extensions::memory_group_v3 as G};
    let mut f = clone_fixture();
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    f.process.table.bind_group_completion_channel(f.parent, channel).unwrap();
    let (store, admission) = f.process.table.memory_groups().storage_owner(f.parent).unwrap();
    let descriptor = store.descriptor(admission).unwrap();
    let old = f.host.group_memory_atomic_load(f.resource, descriptor.root).unwrap();
    for (offset, value) in [(CH::STATUS_OFFSET, kandelo_shared::ChannelStatus::Pending as u32),
        (CH::SYSCALL_OFFSET, kandelo_shared::extension_requests::MEMORY_GROUP_GROW_V1),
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
    let ordinary = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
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
    use kandelo_shared::{mmap, program_extensions::memory_group_v3 as L};
    fn mapping<H: HostIO>(f: &mut Fixture<H>, syscall: Syscall, args: [u64; 6], mut contend: bool) -> u32 {
        let request = Request { kind: Kind::Mapping, syscall: syscall as u32, args };
        let table = &mut f.process.table;
        let token = table.admit_group_operation(f.parent, request, [0; PAYLOAD_BYTES], Look::Now).unwrap();
        let mut reply = table.poll_group_operation(f.parent, token, &mut f.host).unwrap();
        for _ in 0..16 {
            if reply.effect == E::Complete {
                assert_eq!(reply.errno, 0);
                f.process.table.acknowledge_group_operation(f.parent, token).unwrap();
                return reply.value as u32;
            }
            assert!(matches!(reply.effect, E::WaitWord | E::Yield));
            let (store, admission) = f.process.table.memory_groups().storage_owner(f.parent).unwrap();
            let descriptor = store.descriptor(admission).unwrap();
            let epoch = f.host.group_memory_atomic_load(f.resource, descriptor.replica + L::REPLICA_REQUEST).unwrap();
            f.host.group_memory_atomic_store(f.resource, descriptor.replica + L::REPLICA_ACK, epoch).unwrap();
            if reply.effect == E::WaitWord {
                f.process.table.memory_groups().storage_action(f.parent, Action::SettleNative,
                    reply.wait_token, 0, &mut f.host).unwrap();
            }
            if contend {
                let mut host = MappingContentionHost(&mut f.host, descriptor.root + L::ROOT_GROW_LOCK, 0);
                let result = f.process.table.poll_group_operation(f.parent, token, &mut host);
                assert!(host.2 >= 2, "contention must occur after removed-page inspection");
                f.host.group_memory_atomic_store(f.resource, L::WAIT_HEADER, 0).unwrap();
                reply = result.unwrap();
                contend = false;
            } else {
                reply = f.process.table.poll_group_operation(f.parent, token, &mut f.host).unwrap();
            }
        }
        panic!("mapping did not finish");
    }
    fn count<H: HostIO>(f: &mut Fixture<H>, name: &str) -> u32 {
        let (store, _) = f.process.table.memory_groups().storage_owner(f.parent).unwrap();
        let values = store.snapshot(&mut HostMemory { resource: f.resource, host: &mut f.host }).unwrap();
        values[kandelo_shared::group_storage::SNAPSHOT_FIELDS.iter().position(|field| *field == name).unwrap()]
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
    let mut f = clone_fixture();
    let (child, _) = make_thread(&mut f);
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
}
#[test]
fn grouped_completion_actual_kernel_publishes_once_and_holds_until_ack() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
    assert_eq!(completion_count(&mut f), 1);
    f.process.table.complete_group_channel_request(f.parent, call.token, 0x1234567800000042, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { relisten: true, terminal: false }));
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, channel, None), kandelo_shared::ChannelStatus::Complete as u32);
    assert_eq!(clone_word(&mut f, channel + kandelo_shared::channel::RETURN_OFFSET as u32, None), 0x42);
    assert_eq!(clone_word(&mut f, channel + kandelo_shared::channel::RETURN_OFFSET as u32 + 4, None), 0x12345678);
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
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    f.host.group_memory_atomic_store(f.resource, kandelo_shared::program_extensions::memory_group_v3::WAIT_HEADER, 1).unwrap();
    let F::Observe { wait, .. } = f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap() else { panic!("missing native observation"); };
    assert_eq!(f.process.table.acknowledge_group_channel_completion(f.parent, call.token), Err(Errno::EBUSY));
    f.process.table.detach_group_completion_channel(f.parent).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::CancelObservation { .. }));
    assert_eq!(f.process.table.settle_group_completion_observation(f.parent, call.token, wait.token + 1), Err(Errno::ESRCH));
    assert_eq!(completion_count(&mut f), 1);
    f.process.table.settle_group_completion_observation(f.parent, call.token, wait.token).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Discarded));
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, channel, None), kandelo_shared::ChannelStatus::Pending as u32);
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
    f.host.group_memory_atomic_store(f.resource, kandelo_shared::program_extensions::memory_group_v3::WAIT_HEADER, 0).unwrap();
}
#[test]
fn grouped_completion_stop_holds_result_and_replacement_discards_it() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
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
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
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
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, kandelo_shared::channel::REQUEST_FLAG_OPAQUE_RECORD);
    assert!(call.invalid);
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { .. }));
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, channel + kandelo_shared::channel::ERRNO_OFFSET as u32, None), Errno::EINVAL as u32);
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
    assert_eq!(completion_count(&mut f), 0);
}

#[test]
fn grouped_completion_natural_exit_permit_comes_from_actual_task_removal() {
    use crate::group_completion::Effect as F;
    let (mut f, child, channel) = completion_running_child();
    for (offset, value) in [(kandelo_shared::channel::STATUS_OFFSET, kandelo_shared::ChannelStatus::Pending as u32),
        (kandelo_shared::channel::SYSCALL_OFFSET, kandelo_shared::Syscall::Exit as u32),
        (kandelo_shared::channel::REQUEST_FLAGS_OFFSET, 0)] { clone_word(&mut f, channel + offset as u32, Some(value)); }
    let call = f.process.table.capture_group_channel_request(child, &mut f.host).unwrap();
    assert!(matches!(f.process.table.dispatch_group_channel_request(child, call.token, &mut f.host).unwrap(), crate::group_completion::Effect::Dispatch));
    // This early attempted claim cannot mint a natural-exit permit.
    f.process.table.note_group_completion_thread_exit(child.pid, child.tid, child.generation, true);
    f.process.table.exit_thread_with_io(child.pid, child.tid, true, &mut f.host).unwrap();
    assert!(f.process.table.validate_task(child.pid, child.tid).is_err());
    f.process.table.detach_group_completion_channel(child).unwrap();
    f.process.table.complete_group_channel_request(child, call.token, -1, Errno::EFAULT as u32).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(child, call.token, &mut f.host).unwrap(), F::Published { relisten: false, terminal: true }));
    assert_eq!(clone_word(&mut f, channel + kandelo_shared::channel::RETURN_OFFSET as u32, None), 0);
    assert_eq!(clone_word(&mut f, channel + kandelo_shared::channel::ERRNO_OFFSET as u32, None), 0);
    f.process.table.acknowledge_group_channel_completion(child, call.token).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(child, call.token, &mut f.host), Err(Errno::ESRCH)));
}
#[test]
fn a_host_may_finish_with_the_channel_of_a_thread_that_gave_back_its_place() {
    let (mut f, child, _) = completion_running_child();
    f.process.table.exit_thread_with_io(child.pid, child.tid, true, &mut f.host).unwrap();
    f.process.table.release_group_thread(child, &mut f.host).unwrap();
    assert_eq!(f.process.table.retire_group_request(child, &mut f.host), Ok(false));
    assert_eq!(f.process.table.detach_group_channel(child, &mut f.host), Ok(()));
    // A receipt that fits no thread is still refused.
    let wrong = ReceiptRecord { serial: f.parent.serial + 1000, ..f.parent };
    assert_eq!(f.process.table.retire_group_request(wrong, &mut f.host), Err(Errno::ESRCH));
    assert_eq!(f.process.table.detach_group_channel(wrong, &mut f.host), Err(Errno::ESRCH));
}
#[test]
fn grouped_completion_early_exit_claim_cannot_publish_a_detached_live_task() {
    use crate::group_completion::Effect as F;
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Exit as u32, 0);
    f.process.table.note_group_completion_thread_exit(f.parent.pid, f.parent.tid, f.parent.generation, true);
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    f.process.table.detach_group_completion_channel(f.parent).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Discarded));
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
}

#[test]
fn grouped_completion_process_exit_then_reaped_terminal_requests_never_dispatch_again() {
    use crate::group_completion::Effect as F;
    use kandelo_shared::{channel as C, abi::extended_syscalls::SYS_EXIT_GROUP};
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
            f.process.table.memory_group_task_action(f.parent, kandelo_shared::memory_group::TaskAction::BeginRetirement).unwrap();
            f.process.table.memory_group_task_action(f.parent, kandelo_shared::memory_group::TaskAction::RetireQuiescent).unwrap();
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
        for syscall in [kandelo_shared::Syscall::Read as u32, kandelo_shared::Syscall::Exit as u32] {
            for (offset, value) in [(C::STATUS_OFFSET, kandelo_shared::ChannelStatus::Pending as u32),
                (C::SYSCALL_OFFSET, syscall), (C::REQUEST_FLAGS_OFFSET, 0)] {
                clone_word(&mut f, channel + offset as u32, Some(value));
            }
            let terminal = f.process.table.capture_group_channel_request(f.parent, &mut f.host).unwrap();
            assert!(terminal.automatic);
            assert_eq!(f.process.table.complete_group_channel_request(f.parent, terminal.token, 99, 0), Err(Errno::EBUSY));
            assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, terminal.token, &mut f.host).unwrap(), F::Published { relisten, terminal: true } if relisten == (syscall != kandelo_shared::Syscall::Exit as u32)));
            if syscall == kandelo_shared::Syscall::Read as u32 {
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

/// A fixture whose parent has a thread, with the channel of that thread.
fn completion_running_child() -> (Fixture<Host>, ReceiptRecord, u32) {
    let mut f = clone_fixture();
    let (thread, _) = make_thread(&mut f);
    let channel = f.process.table.group_task_channel(thread).unwrap();
    f.process.table.bind_group_completion_channel(thread, channel).unwrap();
    (f, thread, channel)
}
fn release<H: HostIO>(f: &mut Fixture<H>, program: ReceiptRecord) -> Result<bool, Errno> {
    let gone = crate::group_place::Gone::Surely;
    f.process.table.release_group_place(program.pid, program.generation, gone, &mut f.host)
}
#[test]
fn reaped_group_leader_limbo_does_not_block_exact_image_retirement() {
    let mut f = clone_fixture();
    let parent = f.parent;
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
fn grouped_completion_of_a_thread_needs_its_request_dispatched_first() {
    let (mut f, child, channel) = completion_running_child();
    for (offset, value) in [(kandelo_shared::channel::STATUS_OFFSET, kandelo_shared::ChannelStatus::Pending as u32),
        (kandelo_shared::channel::SYSCALL_OFFSET, kandelo_shared::Syscall::Read as u32),
        (kandelo_shared::channel::REQUEST_FLAGS_OFFSET, 0)] { clone_word(&mut f, channel + offset as u32, Some(value)); }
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
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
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
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    assert!(f.process.table.get_mut(child.pid).unwrap().raise_for_thread(child.tid, 15));
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Discarded));
    assert_eq!(f.process.table.get(child.pid).unwrap().exit_signal, 15);
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, channel, None), kandelo_shared::ChannelStatus::Pending as u32);
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
}
#[test]
fn grouped_completion_idle_sibling_keeps_caught_signal_until_its_own_completion() {
    use crate::group_completion::Effect as F;
    use kandelo_shared::channel as C;
    let (mut f, child, channel) = completion_running_child();
    let parent = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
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
    for (offset, value) in [(C::STATUS_OFFSET, kandelo_shared::ChannelStatus::Pending as u32),
        (C::SYSCALL_OFFSET, kandelo_shared::Syscall::Read as u32), (C::REQUEST_FLAGS_OFFSET, 0)] {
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
    use kandelo_shared::channel as C;
    let (mut f, child, channel) = completion_running_child();
    let parent = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
    for (offset, value) in [(C::STATUS_OFFSET, kandelo_shared::ChannelStatus::Pending as u32),
        (C::SYSCALL_OFFSET, kandelo_shared::Syscall::Read as u32), (C::REQUEST_FLAGS_OFFSET, 0)] {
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
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
    for (offset, value) in [(kandelo_shared::channel::STATUS_OFFSET, kandelo_shared::ChannelStatus::Pending as u32),
        (kandelo_shared::channel::SYSCALL_OFFSET, kandelo_shared::Syscall::Read as u32),
        (kandelo_shared::channel::REQUEST_FLAGS_OFFSET, 0)] { clone_word(&mut f, channel + offset as u32, Some(value)); }
    let child_call = f.process.table.capture_group_channel_request(child, &mut f.host).unwrap();
    assert!(matches!(f.process.table.dispatch_group_channel_request(child, child_call.token, &mut f.host).unwrap(), crate::group_completion::Effect::Dispatch));
    f.process.table.complete_group_channel_request(f.parent, call.token, 51, 0).unwrap();
    let process = f.process.table.get_mut(child.pid).unwrap();
    process.signals.set_action(10, crate::signal::SignalAction { handler: crate::signal::SignalHandler::Handler(37), flags: 0, mask: 0 }).unwrap();
    process.signals.set_action(12, crate::signal::SignalAction { handler: crate::signal::SignalHandler::Handler(38), flags: 0, mask: 0 }).unwrap();
    assert!(process.raise_for_thread(child.tid, 10));
    assert!(process.raise_for_thread(child.tid, 12));
    let F::InterruptTransport { receipt, token, channel: at } =
        f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap() else { panic!("no interrupt") };
    assert_eq!((receipt, token, at), (child, child_call.token, channel));
    let parent_channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, parent_channel, None), kandelo_shared::ChannelStatus::Pending as u32);
    assert_eq!(clone_word(&mut f, channel + kandelo_shared::channel::SIG_SIGNUM as u32, None), 10);
    f.process.table.report_group_completion_interrupt(child, child_call.token, true).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut f.host).unwrap(), F::Published { .. }));
    assert!(matches!(f.process.table.poll_group_channel_completion(child, child_call.token, &mut f.host).unwrap(), F::Published { .. }));
    assert_eq!(clone_word(&mut f, channel + kandelo_shared::channel::ERRNO_OFFSET as u32, None), Errno::EINTR as u32);
    f.process.table.acknowledge_group_channel_completion(f.parent, call.token).unwrap();
    f.process.table.acknowledge_group_channel_completion(child, child_call.token).unwrap();
    // ACK is a host observation, not proof that the guest has consumed its
    // first handler record. A sibling cannot overwrite it with SIGUSR2.
    let next = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, next.token, 52, 0).unwrap();
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, next.token, &mut f.host).unwrap(), F::Published { .. }));
    assert_eq!(clone_word(&mut f, channel + kandelo_shared::channel::SIG_SIGNUM as u32, None), 10);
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
    fn host_fstat(h: i64) -> Result<kandelo_shared::WasmStat, Errno>;
    fn host_readdir(h: i64, b: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno>;
    fn host_clock_gettime(c: u32) -> Result<(i64, i64), Errno>;
    fn host_ftruncate(h: i64, l: i64) -> Result<(), Errno>;
    fn host_fsync(h: i64) -> Result<(), Errno>;
    fn host_fchmod(h: i64, m: u32) -> Result<bool, Errno>;
    fn host_getrandom(b: &mut [u8]) -> Result<usize, Errno>;
    fn host_net_connect(h: i32, a: &[u8], p: u16, peer: crate::socket::PeerCred) -> Result<(), Errno>;
    fn host_net_connect_status(h: i32) -> Result<(), Errno>;
    fn host_net_send(h: i32, d: &[u8]) -> Result<usize, Errno>;
    fn host_net_close(h: i32, r: bool) -> Result<(), Errno>;
    fn host_net_recv(h: i32, b: &mut [u8]) -> Result<usize, Errno>;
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
    fn host_fstat(h: i64) -> Result<kandelo_shared::WasmStat, Errno>;
    fn host_readdir(h: i64, b: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno>;
    fn host_clock_gettime(c: u32) -> Result<(i64, i64), Errno>;
    fn host_ftruncate(h: i64, l: i64) -> Result<(), Errno>;
    fn host_fsync(h: i64) -> Result<(), Errno>;
    fn host_fchmod(h: i64, m: u32) -> Result<bool, Errno>;
    fn host_getrandom(b: &mut [u8]) -> Result<usize, Errno>;
    fn host_net_connect(h: i32, a: &[u8], p: u16, peer: crate::socket::PeerCred) -> Result<(), Errno>;
    fn host_net_connect_status(h: i32) -> Result<(), Errno>;
    fn host_net_send(h: i32, d: &[u8]) -> Result<usize, Errno>;
    fn host_net_close(h: i32, r: bool) -> Result<(), Errno>;
    fn host_net_recv(h: i32, b: &mut [u8]) -> Result<usize, Errno>;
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
                self.0.group_memory_atomic_store(r, kandelo_shared::program_extensions::memory_group_v3::WAIT_HEADER, 1)?;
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
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, call.token, 0xabcd, 0).unwrap();
    let mut host = CompletionFaultHost(&mut f.host, 0);
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut host).unwrap(), F::Fatal));
    assert!(matches!(f.process.table.poll_group_channel_completion(f.parent, call.token, &mut host).unwrap(), F::Fatal));
    assert_eq!(host.1, 1);
    assert_eq!(completion_count(&mut f), 1);
    assert_eq!(f.process.table.acknowledge_group_channel_completion(f.parent, call.token), Err(Errno::EBUSY));
    assert_eq!(f.host.group_memory_atomic_load(f.resource, kandelo_shared::program_extensions::memory_group_v3::WAIT_HEADER).unwrap(), 0);
}

#[test]
fn grouped_completion_failed_signal_copy_retains_first_handler_and_never_dequeues_again() {
    let mut f = clone_fixture();
    let call = completion_capture(&mut f, kandelo_shared::Syscall::Read as u32, 0);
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

/// Let the parent ask for a thread in its channel.
fn ask_for_thread(f: &mut Fixture<Host>, flags: u32, parent_word: u32) -> Request {
    use kandelo_shared::channel::{ARG_SIZE, ARGS_OFFSET};
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    for (index, value) in [flags, 0x17000, parent_word, 0x13000, CHILD_WORD].into_iter().enumerate() {
        clone_word(f, channel + (ARGS_OFFSET + index * ARG_SIZE) as u32, Some(value));
        clone_word(f, channel + (ARGS_OFFSET + index * ARG_SIZE) as u32 + 4, Some(0));
    }
    Request { kind: Kind::Clone, syscall: kandelo_shared::abi::extended_syscalls::SYS_CLONE, args: [0; 6] }
}
#[test]
fn an_operation_waits_for_the_pages_of_a_program_that_has_ended() {
    let mut f = clone_fixture();
    // Nearly all that the group has.
    let taken = f.process.table.memory_groups();
    let group = taken.resolve_group(f.parent.group).unwrap();
    let taken = taken.storage_allocated_pages(group, &mut f.host).unwrap();
    let args = [0, u64::from(2048 - taken + 1) * 65536, 3, 0x22, u64::MAX, 0];
    let request = Request { kind: Kind::Mapping, syscall: Syscall::Mmap as u32, args };
    let waits = |f: &mut Fixture<_>| {
        f.process.table.group_operation_awaits_room(f.parent, &request, &mut f.host).unwrap()
    };
    assert!(!waits(&mut f), "nobody is about to give anything back");
    crate::syscalls::sys_exit(f.process.table.get_mut(f.child.pid).unwrap(), &mut f.host, 0);
    assert!(waits(&mut f));
    let gone = crate::group_place::Gone::Perhaps;
    f.process.table.release_group_place(f.child.pid, f.child.generation, gone, &mut f.host).unwrap();
    assert!(!waits(&mut f), "the pages never come back");
}

/// The parent asks for all pages that the group has left, and one of those that
/// its child still has. The child has ended.
fn wait_for_the_childs_pages(f: &mut Fixture<Host>) {
    let taken = in_use(f).1;
    crate::syscalls::sys_exit(f.process.table.get_mut(f.child.pid).unwrap(), &mut f.host, 0);
    let more = [0, i64::from(2048 - taken + 1) * PAGE, 3, 0x22, -1, 0];
    let tid = f.parent.tid;
    let waits = call(f, tid, Syscall::Mmap, more);
    assert!(matches!(waits, Ok(GroupCall::Waits(_))), "{waits:?}");
    assert_eq!(f.process.table.next_group_call(), None, "no time makes room");
    f.process.table.tell_next_group_call();
}

/// How often the kernel looks for room while `during` runs.
fn looks(f: &mut Fixture<Host>, during: impl FnOnce(&mut Fixture<Host>)) -> u32 {
    let count = || crate::group_room::LOOKS.with(|looks| looks.get());
    let before = count();
    during(f);
    count() - before
}

fn settle(f: &mut Fixture<Host>) {
    f.process.table.settle_group_calls(MonotonicNs::MAX, &mut Launches::new(Ok(())), &mut f.host);
}

#[test]
fn a_call_that_waits_for_room_goes_on_when_it_is_there_and_not_before() {
    let mut f = clone_fixture();
    wait_for_the_childs_pages(&mut f);
    let (child, pid) = (f.child, f.parent.pid);
    let while_it_waits = looks(&mut f, |f| {
        for _ in 0..50 {
            settle(f);
        }
        f.process.table.stop_group_place(child.pid, child.generation, &mut f.host).unwrap();
        settle(f);
    });
    assert_eq!(while_it_waits, 0, "nothing came back");
    assert!(!f.process.table.group_call_is_sooner());

    let when_it_is_there = looks(&mut f, |f| {
        assert_eq!(release(f, child), Ok(true));
        assert!(f.process.table.take_sooner_group_call(), "the host hears of it in the same entry");
        settle(f);
    });
    assert_eq!(when_it_is_there, 1);
    let [(tid, value, 0)] = wait_for_news(&mut f, &mut Launches::new(Ok(())))[..] else { panic!("one answer") };
    assert!(tid == pid && value > 0, "{value}");
}

#[test]
fn a_call_stops_waiting_for_room_that_will_never_come() {
    let mut f = clone_fixture();
    wait_for_the_childs_pages(&mut f);
    f.process.table.release_group_place(f.child.pid, f.child.generation, Gone::Perhaps, &mut f.host).unwrap();
    assert!(f.process.table.group_call_is_sooner());
    let news = wait_for_news(&mut f, &mut Launches::new(Ok(())));
    assert_eq!(news, [(f.parent.pid, -(Errno::ENOMEM as i32), 0)]);
}

#[test]
fn room_that_comes_right_after_the_look_is_not_missed() {
    let mut f = clone_fixture();
    let group = f.process.table.memory_groups().resolve_group(f.parent.group).unwrap();
    let changes = |f: &mut Fixture<Host>| f.process.table.memory_groups().room_changes(group);
    let pages = u64::from(2048 - in_use(&mut f).1 + 1) * 65536;
    crate::syscalls::sys_exit(f.process.table.get_mut(f.child.pid).unwrap(), &mut f.host, 0);
    let before = changes(&mut f);
    let args = [0, pages, 3, 0x22, u64::MAX, 0];
    let step = begin(&mut f, Request { kind: Kind::Mapping, syscall: Syscall::Mmap as u32, args });
    assert_eq!((step.effect, step.wait_token), (E::WaitRoom, before));
    // The room comes before the operation is told to wait.
    let child = f.child;
    release(&mut f, child).unwrap();
    f.process.table.group_call(f.parent.group, step.operation).unwrap().look = Look::Room(step.wait_token);
    assert_eq!(f.process.table.next_group_call(), Some(MonotonicNs::MIN));
}

#[test]
fn every_kind_of_room_counts() {
    let mut f = clone_fixture();
    let group = f.process.table.memory_groups().resolve_group(f.parent.group).unwrap();
    let mut last = f.process.table.memory_groups().room_changes(group);
    let mut changed = |f: &mut Fixture<Host>, what: &str, expected: bool| {
        let now = f.process.table.memory_groups().room_changes(group);
        assert_eq!(now != last, expected, "{what}");
        last = now;
    };
    let (thread, slot) = make_thread(&mut f);
    let tid = f.parent.tid;
    call(&mut f, tid, Syscall::Mmap, MAP_PRIVATE_MEMORY).unwrap();
    let [(_, at, 0)] = wait_for_news(&mut f, &mut Launches::new(Ok(())))[..] else { panic!("one answer") };
    changed(&mut f, "pages that a program got", false);
    call(&mut f, tid, Syscall::Munmap, [i64::from(at), PAGE, 0, 0, 0, 0]).unwrap();
    wait_for_news(&mut f, &mut Launches::new(Ok(())));
    changed(&mut f, "pages that a program gave back", true);
    end_thread(&mut f, thread);
    changed(&mut f, "a thread whose Worker has yet to stop", false);
    give_back(&mut f, slot, Gone::Surely).unwrap();
    changed(&mut f, "a thread", true);
    crate::syscalls::sys_exit(f.process.table.get_mut(f.child.pid).unwrap(), &mut f.host, 0);
    changed(&mut f, "a program whose Workers have yet to stop", false);
    let child = f.child;
    release(&mut f, child).unwrap();
    changed(&mut f, "a program", true);
}

#[test]
fn a_program_that_ends_while_it_waits_for_room_waits_no_more() {
    let mut f = clone_fixture();
    wait_for_the_childs_pages(&mut f);
    let ReceiptRecord { pid, generation, .. } = f.parent;
    crate::syscalls::sys_exit(f.process.table.get_mut(pid).unwrap(), &mut f.host, 0);
    crate::wait_park::retire_process(pid);
    f.process.table.stop_group_place(pid, generation, &mut f.host).unwrap();
    f.process.table.end_group_calls_of(pid, generation, 0, &mut Launches::new(Ok(())), &mut f.host);
    assert!(f.process.table.group_operations().entries.is_empty());
    let parent = f.parent;
    assert_eq!(release(&mut f, parent), Ok(true));
}

/// Wasm's `memory.grow` in a program of a group is a request in its channel.
#[test]
fn a_program_whose_memory_grows_waits_for_room_as_well() {
    use crate::group_completion::Left;
    use kandelo_shared::channel as CH;
    let mut f = clone_fixture();
    let (tid, child) = (f.parent.tid, f.child);
    // Leave one page less than it will ask for.
    let all = [0, i64::from(2048 - in_use(&mut f).1 - 1) * PAGE, 3, 0x22, -1, 0];
    call(&mut f, tid, Syscall::Mmap, all).unwrap();
    wait_for_news(&mut f, &mut Launches::new(Ok(())));
    let left = 2048 - in_use(&mut f).1;
    crate::syscalls::sys_exit(f.process.table.get_mut(child.pid).unwrap(), &mut f.host, 0);
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    f.process.table.bind_group_completion_channel(f.parent, channel).unwrap();
    for (offset, value) in [(CH::STATUS_OFFSET, kandelo_shared::ChannelStatus::Pending as u32),
        (CH::SYSCALL_OFFSET, kandelo_shared::extension_requests::MEMORY_GROUP_GROW_V1),
        (CH::REQUEST_FLAGS_OFFSET, 0), (CH::ARGS_OFFSET, left + 1), (CH::ARGS_OFFSET + 4, 0)] {
        clone_word(&mut f, channel + offset as u32, Some(value));
    }
    assert_eq!(f.process.table.take_group_request(f.parent, &mut f.host), Ok(Left::Waits { stopped: false }));
    assert_eq!(f.process.table.next_group_call(), None, "no time makes room");
    f.process.table.settle_group_requests(MonotonicNs::MAX, &mut f.host).unwrap();
    assert_eq!(clone_word(&mut f, channel, None), kandelo_shared::ChannelStatus::Pending as u32);
    release(&mut f, child).unwrap();
    assert_eq!(f.process.table.next_group_call(), Some(MonotonicNs::MIN));
    f.process.table.settle_group_requests(0, &mut f.host).unwrap();
    assert_eq!(clone_word(&mut f, channel, None), kandelo_shared::ChannelStatus::Complete as u32);
    assert_ne!(clone_word(&mut f, channel + CH::RETURN_OFFSET as u32, None), u32::MAX);
}

/// CLONE_VM, CLONE_THREAD, CLONE_SETTLS, CLONE_PARENT_SETTID and
/// CLONE_CHILD_CLEARTID.
const THREAD_FLAGS: u32 = 0x0039_0100;
const PARENT_WORD: u32 = 0x12000;
const CHILD_WORD: u32 = 0x12004;

/// Go on with an operation of the parent, whose Workers stand still when asked.
fn go_on(f: &mut Fixture<Host>, reply: &Step, cancel: Option<Errno>) -> Step {
    use kandelo_shared::program_extensions::memory_group_v3 as G;
    let table = &mut f.process.table;
    if reply.wait_token != 0 && reply.effect == E::WaitWord {
        table.group_memory_woken(f.resource, reply.wait_token).unwrap();
    }
    let pid = f.parent.pid;
    let threads = table.get(pid).unwrap().threads.iter().map(|thread| thread.tid);
    for tid in core::iter::once(pid).chain(threads).collect::<alloc::vec::Vec<_>>() {
        let task = table.memory_group_task(pid, tid).unwrap().unwrap();
        let Ok(worker) = table.memory_groups().storage_descriptor(task) else { continue };
        let epoch = f.host.group_memory_atomic_load(f.resource, worker.replica + G::REPLICA_REQUEST).unwrap();
        f.host.group_memory_atomic_store(f.resource, worker.replica + G::REPLICA_ACK, epoch).unwrap();
    }
    if let Some(error) = cancel {
        ProcessTable::cancel_group_operation(table.group_call(f.parent.group, reply.operation).unwrap(), error);
    }
    table.poll_group_operation(f.parent, reply.operation, &mut f.host).unwrap()
}

fn finish(f: &mut Fixture<Host>, mut reply: Step) -> Step {
    for _ in 0..32 {
        if reply.effect == E::Complete {
            f.process.table.acknowledge_group_operation(f.parent, reply.operation).unwrap();
            return reply;
        }
        reply = go_on(f, &reply, None);
    }
    panic!("the operation did not end: {:?}", reply.effect);
}

fn begin(f: &mut Fixture<Host>, request: Request) -> Step {
    let table = &mut f.process.table;
    let token = table.admit_group_operation(f.parent, request, [0; PAYLOAD_BYTES], Look::Now).unwrap();
    table.poll_group_operation(f.parent, token, &mut f.host).unwrap()
}

/// Make a thread of the parent. Returns its receipt and the id of its slot.
fn make_thread(f: &mut Fixture<Host>) -> (ReceiptRecord, u32) {
    let request = ask_for_thread(f, THREAD_FLAGS, PARENT_WORD);
    let reply = begin(f, request);
    let reply = finish(f, reply);
    assert_eq!(reply.errno, 0);
    let thread = f.process.table.memory_group_task(f.parent.pid, reply.value as u32).unwrap().unwrap();
    (thread.record(), reply.thread.unwrap().0.slot.id)
}

fn end_thread(f: &mut Fixture<Host>, thread: ReceiptRecord) {
    f.process.table.exit_thread_with_io(thread.pid, thread.tid, true, &mut f.host).unwrap();
}

fn give_back(f: &mut Fixture<Host>, slot: u32, gone: Gone) -> Result<(), Errno> {
    crate::thread_slots::give_back(&mut f.process.table, &mut f.host, f.parent.pid, slot, gone)
}

/// How much of the group is in use.
fn in_use(f: &mut Fixture<Host>) -> (crate::memory_group::MemoryGroupSnapshot, u32) {
    let groups = f.process.table.memory_groups();
    let group = groups.resolve_group(f.parent.group).unwrap();
    (groups.snapshot(group).unwrap(), groups.storage_allocated_pages(group, &mut f.host).unwrap())
}

#[test]
fn an_operation_waits_for_what_a_thread_that_has_ended_still_has() {
    let mut f = clone_fixture();
    let (thread, slot) = make_thread(&mut f);
    // As many threads as the group may have.
    let snapshot = in_use(&mut f).0;
    let more = snapshot.limits.maximum_tasks - snapshot.tasks;
    for _ in 0..more {
        make_thread(&mut f);
    }
    let request = ask_for_thread(&mut f, THREAD_FLAGS, PARENT_WORD);
    let waits = |f: &mut Fixture<_>| {
        f.process.table.group_operation_awaits_room(f.parent, &request, &mut f.host).unwrap()
    };
    assert!(!waits(&mut f), "nobody is about to leave");
    end_thread(&mut f, thread);
    assert!(waits(&mut f), "its Worker has yet to stop");
    give_back(&mut f, slot, Gone::Surely).unwrap();
    assert!(!waits(&mut f));
    make_thread(&mut f);
}

#[test]
fn a_thread_starts_as_any_other_does() {
    use kandelo_shared::process_memory::{PAGES_PER_THREAD_SLOT, WASM_PAGE_SIZE as PAGE};
    let mut f = clone_fixture();
    let request = ask_for_thread(&mut f, THREAD_FLAGS, PARENT_WORD);
    let reply = begin(&mut f, request);
    let reply = finish(&mut f, reply);
    let tid = reply.value as u32;
    let (launch, descriptor) = reply.thread.unwrap();
    let mut record = [0; 88];
    launch.encode(&mut record);
    let field = |at: usize| u64::from_le_bytes(record[at * 8..at * 8 + 8].try_into().unwrap());
    let thread = f.process.table.memory_group_task(f.parent.pid, tid).unwrap().unwrap().record();
    let proc = f.process.table.get(f.parent.pid).unwrap();
    let (address, length) = proc.memory.group_thread_control_interval(thread).unwrap();
    assert_eq!(length as u32, (PAGES_PER_THREAD_SLOT + 1) * PAGE);
    // The slot: its id, where it is, and the thread's TLS block behind it.
    let block = address as u64 + u64::from(PAGES_PER_THREAD_SLOT * PAGE);
    // This program has no thread-local variables.
    assert_eq!([field(1), field(2), field(3)], [address as u64, block, 0]);
    let start = [tid, 37, 91, 0x17000, 0x13000, CHILD_WORD, PARENT_WORD];
    assert_eq!(core::array::from_fn(|at| field(4 + at) as u32), start);
    let state = proc.get_thread(tid).unwrap();
    assert_eq!(state.slot, Some(field(0) as u32));
    assert_eq!(clone_word(&mut f, PARENT_WORD, None), tid);
    // What its Worker gets of the group's memory is its own.
    assert_eq!(descriptor.receipt, thread);
}

#[test]
fn a_bad_request_makes_no_thread() {
    use kandelo_shared::program_extensions::memory_group_v3::ROOT_HEADER_BYTES;
    let mut f = clone_fixture();
    let before = in_use(&mut f);
    let refused = |f: &mut Fixture<Host>, flags, parent_word, errno: Errno| {
        let request = ask_for_thread(f, flags, parent_word);
        let reply = begin(f, request);
        assert_eq!((reply.effect, reply.errno), (E::Complete, errno as u32), "{flags:x} {parent_word:x}");
        finish(f, reply);
        assert_eq!(clone_word(f, PARENT_WORD, None), 0x1234);
    };
    refused(&mut f, 0, PARENT_WORD, Errno::ENOSYS);
    for word in [0, PARENT_WORD + 1, 0xffff_0000] {
        refused(&mut f, THREAD_FLAGS, word, Errno::EFAULT);
    }
    // The program may only read its word.
    let (store, admission) = f.process.table.memory_groups().storage_owner(f.parent).unwrap();
    let entry = store.descriptor(admission).unwrap().root + ROOT_HEADER_BYTES + PARENT_WORD / 65536 * 4;
    let rights = f.host.group_memory_atomic_load(f.resource, entry).unwrap();
    let read_only = |f: &mut Fixture<Host>, rights| f.host.group_memory_atomic_store(f.resource, entry, rights).unwrap();
    let request = ask_for_thread(&mut f, THREAD_FLAGS, PARENT_WORD);
    read_only(&mut f, rights & !2);
    let reply = begin(&mut f, request);
    assert_eq!((reply.effect, reply.errno), (E::Complete, Errno::EFAULT as u32));
    finish(&mut f, reply);
    read_only(&mut f, rights);
    assert_eq!(in_use(&mut f), before);
    let (thread, _) = make_thread(&mut f);
    assert_eq!(thread.tid, f.child.pid + 1, "no refusal used up a thread id");
}

#[test]
fn a_clone_that_is_cancelled_leaves_nothing() {
    for steps in 0..2 {
        let mut f = clone_fixture();
        let before = in_use(&mut f);
        let request = ask_for_thread(&mut f, THREAD_FLAGS, PARENT_WORD);
        let mut reply = begin(&mut f, request);
        assert_eq!(clone_word(&mut f, PARENT_WORD, None), f.child.pid + 1);
        // Another waits for its turn, and has not begun.
        let queued = begin(&mut f, request);
        assert_eq!(queued.effect, E::WaitOperation);
        let queued = go_on(&mut f, &queued, Some(Errno::EIO));
        assert_eq!((queued.effect, queued.errno), (E::Complete, Errno::EIO as u32));
        finish(&mut f, queued);
        for _ in 0..steps {
            clone_word(&mut f, PARENT_WORD, Some(0x778899));
        }
        reply = go_on(&mut f, &reply, Some(Errno::ENOMEM));
        let reply = finish(&mut f, reply);
        assert_eq!((reply.errno, reply.value, reply.thread.is_none()), (Errno::ENOMEM as u32, -1, true));
        assert_eq!(clone_word(&mut f, PARENT_WORD, None), if steps == 0 { 0 } else { 0x778899 });
        assert_eq!(clone_word(&mut f, CHILD_WORD, None), 0x5678, "it never ran");
        assert!(f.process.table.get(f.parent.pid).unwrap().threads.is_empty());
        assert_eq!(in_use(&mut f), before);
    }
}

#[test]
fn a_thread_gives_back_its_slot_for_the_next_one() {
    use kandelo_shared::program_extensions::memory_group_v3::WAIT_HEADER;
    let mut f = clone_fixture();
    let (first, slot) = make_thread(&mut f);
    let full = in_use(&mut f);
    let address = |f: &Fixture<Host>, thread| {
        f.process.table.get(f.parent.pid).unwrap().memory.group_thread_control_interval(thread).unwrap().0
    };
    let place = address(&f, first);
    assert_eq!(give_back(&mut f, slot, Gone::Surely), Err(Errno::EBUSY), "it still runs");
    end_thread(&mut f, first);
    assert_eq!(clone_word(&mut f, CHILD_WORD, None), 0);
    f.host.group_memory_atomic_store(f.resource, WAIT_HEADER, 1).unwrap();
    assert_eq!(give_back(&mut f, slot, Gone::Surely), Err(Errno::EINTR));
    f.host.group_memory_atomic_store(f.resource, WAIT_HEADER, 0).unwrap();
    assert_eq!(give_back(&mut f, slot, Gone::Surely), Ok(()));
    assert_eq!(give_back(&mut f, slot, Gone::Surely), Err(Errno::EINVAL), "it is back already");
    let (second, next) = make_thread(&mut f);
    assert_eq!((address(&f, second), in_use(&mut f)), (place, full));
    assert_ne!(next, slot);
    // The rest of the program waits for each of its Workers to stand still.
    end_thread(&mut f, second);
    assert_eq!(give_back(&mut f, next, Gone::Perhaps), Err(Errno::EOWNERDEAD));
}

#[test]
fn a_thread_that_does_not_start_goes_the_same_way() {
    let mut f = clone_fixture();
    let (thread, slot) = make_thread(&mut f);
    let full = in_use(&mut f);
    crate::thread_create::launch_failed(&mut f.process.table, &mut f.host, thread.pid, thread.tid).unwrap();
    assert_eq!(clone_word(&mut f, PARENT_WORD, None), 0);
    assert_eq!(clone_word(&mut f, CHILD_WORD, None), 0x5678, "it never ran");
    give_back(&mut f, slot, Gone::Surely).unwrap();
    make_thread(&mut f);
    assert_eq!(in_use(&mut f), full);
}

#[test]
fn a_program_takes_along_what_its_threads_had() {
    let mut f = clone_fixture();
    let ((ended, late), (runs, _)) = (make_thread(&mut f), make_thread(&mut f));
    let parent = f.parent;
    end_thread(&mut f, ended);
    assert!(f.process.table.get_mut(parent.pid).unwrap().record_normal_exit(0));
    assert_eq!(release(&mut f, parent), Ok(true));
    for task in [ended, runs, parent] {
        assert!(matches!(f.process.table.memory_groups().storage_owner(task), Err(Errno::ESRCH)));
    }
    // The end of one thread's Worker was heard of later.
    assert_eq!(give_back(&mut f, late, Gone::Surely), Ok(()));
}

#[test]
fn a_child_of_a_thread_keeps_that_threads_memory() {
    let mut f = clone_fixture();
    let (thread, _) = make_thread(&mut f);
    let main = f.parent;
    let channel = f.process.table.group_task_channel(thread).unwrap();
    clone_word(&mut f, channel - kandelo_shared::process_memory::FORK_SAVE_BUFFER_SIZE, Some(65536 + 32));
    f.parent = thread;
    let (reply, made, _) = fork_again(&mut f, Ok(()));
    assert_eq!(reply.errno, 0);
    let kept = made.unwrap().kept.unwrap();
    assert_eq!(kept.address as u32 + 0x1_0000, channel);
    // Its own children go on there as well.
    assert_eq!(f.process.table.get(made.unwrap().child).unwrap().kept_variables, Some(kept));
    assert_eq!(f.process.table.get(main.pid).unwrap().kept_variables, None);
}

/// The parent's words at the ends of its mailbox, and the child's.
fn mailbox(f: &mut Fixture<impl HostIO>, program: ReceiptRecord) -> [u32; 2] {
    let channel = f.process.table.get(f.parent.pid).unwrap().main_channel_addr as u32;
    let last = channel + kandelo_shared::channel::MIN_CHANNEL_SIZE as u32 - 4;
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
fn fork_again(f: &mut Fixture<Host>, launch: Result<(), Errno>) -> (Step, Option<ForkLaunch>, Option<u32>) {
    let (mut step, mut launches) = (begin(f, FORK), Launches::new(launch));
    for _ in 0..16 {
        step = match step.effect {
            E::Complete => {
                f.process.table.acknowledge_group_operation(f.parent, step.operation).unwrap();
                return (step, launches.made, launches.removed);
            }
            E::ForkMake | E::ForkLaunch | E::ForkRemove => {
                f.process.table.drive_group_fork(f.parent, step.operation, &mut f.host, &mut launches).unwrap()
            }
            _ => go_on(f, &step, None),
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
    let anchor = channel - kandelo_shared::process_memory::FORK_SAVE_BUFFER_SIZE;
    for stack in [0, 32, 65536 + 33, 0xffff_0020] {
        clone_word(&mut f, anchor, Some(stack));
        let (reply, made, removed) = fork_again(&mut f, Ok(()));
        assert_eq!((reply.errno, made), (Errno::EFAULT as u32, None), "{stack:x}");
        assert!(removed.is_some());
    }
}

/// Let every thread of the parent that was asked to stand still do so, and
/// end the engine's waits.
fn stand_still(f: &mut Fixture<Host>) {
    use kandelo_shared::program_extensions::memory_group_v3 as G;
    let threads = f.process.table.get(f.parent.pid).unwrap().threads.iter().map(|thread| thread.tid);
    for tid in core::iter::once(f.parent.pid).chain(threads).collect::<alloc::vec::Vec<_>>() {
        let task = f.process.table.memory_group_task(f.parent.pid, tid).unwrap().unwrap();
        let Ok(worker) = f.process.table.memory_groups().storage_descriptor(task) else { continue };
        let epoch = f.host.group_memory_atomic_load(f.resource, worker.replica + G::REPLICA_REQUEST).unwrap();
        f.host.group_memory_atomic_store(f.resource, worker.replica + G::REPLICA_ACK, epoch).unwrap();
    }
    for (_, token) in core::mem::take(&mut f.host.waits) {
        f.process.table.group_memory_woken(f.resource, token).unwrap();
    }
}

fn call(f: &mut Fixture<Host>, tid: u32, syscall: Syscall, args: [i64; 6]) -> Result<GroupCall, Errno> {
    f.process.table.serve_group_call(f.parent.pid, tid, syscall as u32, &args, &mut Launches::new(Ok(())), &mut f.host).unwrap()
}

/// What the kernel has to say of calls that waited: task, value and flags.
fn told() -> alloc::vec::Vec<(u32, i32, u32)> {
    use kandelo_shared::wait_completion_wire as wire;
    let mut out = [0; 8 * wire::RECORD_BYTES];
    let count = crate::wait_park::with(|parks| parks.drain(&mut out, 8, 0, &|_| false, &mut |_, _, _| true));
    let word = |record: &[u8], at: usize| u32::from_le_bytes(record[at..at + 4].try_into().unwrap());
    out.chunks_exact(wire::RECORD_BYTES).take(count as usize)
        .filter(|record| word(record, wire::FLAGS_OFFSET) & wire::FLAG_ENDED == 0)
        .map(|record| {
            (word(record, wire::TID_OFFSET), word(record, wire::VALUE_OFFSET) as i32, word(record, wire::FLAGS_OFFSET))
        }).collect()
}

/// The answers to calls that waited: task and value.
fn answers() -> alloc::vec::Vec<(u32, i32)> {
    told().into_iter().map(|(tid, value, flags)| {
        assert_eq!(flags, 0);
        (tid, value)
    }).collect()
}

/// Let the calls that wait go on until the kernel has something to say.
fn wait_for_news(f: &mut Fixture<Host>, launches: &mut Launches) -> alloc::vec::Vec<(u32, i32, u32)> {
    for _ in 0..16 {
        stand_still(f);
        f.process.table.settle_group_calls(0, launches, &mut f.host);
        let news = told();
        if !news.is_empty() {
            return news;
        }
    }
    panic!("the call does not end");
}

const PAGE: i64 = 65536;
const MAP_PRIVATE_MEMORY: [i64; 6] = [0, PAGE, 3, 0x22, -1, 0];

#[test]
fn a_mapping_call_waits_in_the_kernel_until_the_threads_stand_still() {
    let mut f = clone_fixture();
    let (first, second) = (f.parent.pid, make_thread(&mut f).0.tid);
    let mapped = |f: &Fixture<_>| f.process.table.get(first).unwrap().memory.mappings().len();
    let before = mapped(&f);
    for tid in [first, second] {
        assert!(matches!(call(&mut f, tid, Syscall::Mmap, MAP_PRIVATE_MEMORY), Ok(GroupCall::Waits(_))));
    }
    // It is halfway through, so a signal does not end it.
    let process = f.process.table.get_mut(first).unwrap();
    process.signals.set_action(10, crate::signal::SignalAction {
        handler: crate::signal::SignalHandler::Handler(0xabcd), flags: 0, mask: 0,
    }).unwrap();
    assert!(process.raise_for_thread(first, 10));
    crate::wait_park::settle_signals(&mut f.process.table);
    assert_eq!((mapped(&f), answers()), (before, alloc::vec![]));
    assert_eq!(f.process.table.next_group_call(), None, "nothing to look at before a thread moves");

    // One pass does the first call, and begins the second.
    for expected in [first, second] {
        for _ in 0..8 {
            stand_still(&mut f);
            if f.process.table.next_group_call().is_some() {
                f.process.table.settle_group_calls(0, &mut Launches::new(Ok(())), &mut f.host);
            }
            let answers = answers();
            if !answers.is_empty() {
                let [(tid, at)] = answers[..] else { panic!("{answers:?}") };
                assert_eq!(tid, expected);
                let mappings = f.process.table.get(first).unwrap().memory.mappings();
                assert!(mappings.iter().any(|mapping| mapping.addr == at as usize), "{at:#x}");
                break;
            }
        }
    }
    assert_eq!(mapped(&f), before + 2);
    assert!(f.process.table.group_operations().entries.is_empty());
}

#[test]
fn a_signal_that_came_before_the_wait_does_not_end_a_group_call_either() {
    let (mut f, _child, _) = completion_running_child();
    let ReceiptRecord { pid, tid, .. } = f.parent;
    completion_capture(&mut f, Syscall::Mmap as u32, 0);
    f.process.table.get_mut(pid).unwrap().signals.set_action(10, crate::signal::SignalAction {
        handler: crate::signal::SignalHandler::Handler(0xabcd), flags: 0, mask: 0,
    }).unwrap();
    assert!(f.process.table.get_mut(pid).unwrap().raise_for_thread(tid, 10));
    // Another thread's answer can pick the signal while the call is served.
    assert_eq!(f.process.table.prepare_group_completion_signal(f.parent, false, &mut f.host), Ok(10));
    let waits = call(&mut f, tid, Syscall::Mmap, [0, PAGE, 3, 0x22, -1, 0]);
    assert!(matches!(waits, Ok(GroupCall::Waits(_))), "{waits:?}");
    assert_eq!(f.process.table.group_request_waits(f.parent, &mut f.host), Ok(crate::group_completion::Left::Waits { stopped: false }));
    assert!(crate::wait_park::with(|parks| parks.outlasts_signals(pid, tid)));
}

#[test]
fn a_mapping_call_answers_at_once_if_it_can() {
    let mut f = clone_fixture();
    let tid = f.parent.tid;
    let at = f.process.table.get(tid).unwrap().memory.get_brk() as i64;
    assert_eq!(call(&mut f, tid, Syscall::Brk, [0; 6]), Ok(GroupCall::Done(at, 0)));
    assert_eq!(call(&mut f, tid, Syscall::Mmap, [1 << 32, PAGE, 3, 0x22, -1, 0]), Err(Errno::EFAULT));
    let mut ordinary = |syscall: Syscall, args| {
        f.process.table.serve_group_call(tid, tid, syscall as u32, &args, &mut Launches::new(Ok(())), &mut f.host).is_none()
    };
    assert!(ordinary(Syscall::Getpid, [0; 6]));
    assert!(ordinary(Syscall::Ioctl, [1, 0x5413, 0, 0, 0, 0]));
}

#[test]
fn the_host_hears_of_a_call_that_can_go_on() {
    let mut f = clone_fixture();
    let (first, second) = (f.parent.pid, make_thread(&mut f).0.tid);
    let ask = |f: &mut Fixture<Host>| {
        ask_for_thread(f, THREAD_FLAGS, PARENT_WORD);
        f.process.table.create_group_thread(first, first, &mut Launches::new(Ok(())), &mut f.host).unwrap()
    };
    assert!(matches!(ask(&mut f), Ok(GroupThread::Waits(_))));
    assert!(matches!(call(&mut f, second, Syscall::Mmap, MAP_PRIVATE_MEMORY), Ok(GroupCall::Waits(_))));
    wait_for_news(&mut f, &mut Launches::new(Ok(())));
    f.process.table.tell_next_group_call();
    assert!(!f.process.table.group_call_is_sooner());
    // The mapping waited for the thread, which the host comes for in an entry
    // that looks at no other call.
    assert!(matches!(ask(&mut f), Ok(GroupThread::Made(_))));
    assert!(f.process.table.group_call_is_sooner());
    assert!(f.process.table.take_sooner_group_call());
    assert!(!f.process.table.take_sooner_group_call(), "the host asks only when it has nothing left to collect");
    assert!(!f.process.table.group_call_is_sooner(), "the host was told");
}

/// A handler for signal 10 that has the call made again, and the signal itself.
fn restarting_signal(f: &mut Fixture<Host>) {
    let ReceiptRecord { pid, tid, .. } = f.parent;
    let process = f.process.table.get_mut(pid).unwrap();
    process.signals.set_action(10, crate::signal::SignalAction {
        handler: crate::signal::SignalHandler::Handler(0xabcd), flags: kandelo_shared::signal::SA_RESTART, mask: 0,
    }).unwrap();
    assert!(process.raise_for_thread(tid, 10));
}

fn told_to_restart(f: &mut Fixture<Host>) -> bool {
    use kandelo_shared::channel::{SIG_FLAGS, SIG_SIGNUM};
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(f, channel + SIG_SIGNUM as u32, None), 10);
    clone_word(f, channel + SIG_FLAGS as u32, None) & kandelo_shared::signal::SA_RESTART != 0
}

#[test]
fn a_signal_that_came_with_an_answer_does_not_end_the_next_wait() {
    use crate::group_completion::Left;
    let mut f = clone_fixture();
    let ReceiptRecord { pid, tid, .. } = f.parent;
    let request = completion_capture(&mut f, Syscall::Write as u32, 0);
    restarting_signal(&mut f);
    // The call is still being served when the signal is chosen for the thread.
    assert_eq!(f.process.table.prepare_group_completion_signal(f.parent, false, &mut f.host), Ok(10));
    f.process.table.complete_group_channel_request(f.parent, request.token, 51, 0).unwrap();
    f.process.table.keep_group_answer(f.parent, &mut f.host).unwrap();
    assert_eq!(f.process.table.go_on_with_group_request(f.parent, &mut f.host), Ok(Left::Over));
    assert!(!told_to_restart(&mut f));

    completion_capture(&mut f, Syscall::Pause as u32, 0);
    crate::wait_park::with(|parks| parks.park(
        pid, tid, crate::wait_queue::WaitKind::Call, alloc::vec![], None, crate::wait_park::Resume::Suspend,
    )).unwrap();
    assert_eq!(f.process.table.group_request_waits(f.parent, &mut f.host), Ok(Left::Waits { stopped: false }));
    assert!(crate::wait_park::with(|parks| parks.take_completions()).is_empty(), "nothing ended it");
    crate::wait_park::with(|parks| parks.retire_task(pid, tid));
}

#[test]
fn an_answer_is_kept_for_a_signal_that_comes_while_it_waits() {
    use crate::group_completion::Left;
    use kandelo_shared::program_extensions::memory_group_v3::WAIT_HEADER;
    let mut f = clone_fixture();
    let request = completion_capture(&mut f, Syscall::Write as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, request.token, 51, 0).unwrap();
    f.process.table.keep_group_answer(f.parent, &mut f.host).unwrap();
    f.host.group_memory_atomic_store(f.resource, WAIT_HEADER, 1).unwrap();
    assert_eq!(f.process.table.go_on_with_group_request(f.parent, &mut f.host), Ok(Left::Waits { stopped: false }));
    restarting_signal(&mut f);
    f.host.group_memory_atomic_store(f.resource, WAIT_HEADER, 0).unwrap();
    let [(_, token)] = f.host.waits[..] else { panic!("{:?}", f.host.waits) };
    f.process.table.group_memory_woken(f.resource, token).unwrap();
    f.process.table.settle_group_requests(0, &mut f.host).unwrap();
    assert!(!told_to_restart(&mut f), "the bytes would be written twice");
}

#[test]
fn an_answer_that_waits_for_room_goes_out_by_itself() {
    use crate::group_completion::Left;
    use kandelo_shared::program_extensions::memory_group_v3::WAIT_HEADER;
    let mut f = clone_fixture();
    let request = completion_capture(&mut f, Syscall::Read as u32, 0);
    f.process.table.complete_group_channel_request(f.parent, request.token, 51, 0).unwrap();
    f.host.group_memory_atomic_store(f.resource, WAIT_HEADER, 1).unwrap();
    let waits = Ok(Left::Waits { stopped: false });
    assert_eq!(f.process.table.go_on_with_group_request(f.parent, &mut f.host), waits);
    assert_eq!(f.process.table.go_on_with_group_request(f.parent, &mut f.host), waits, "one wait is enough");
    let [(_, token)] = f.host.waits[..] else { panic!("{:?}", f.host.waits) };
    assert_eq!(f.process.table.next_group_call(), None, "the word brings the kernel back");
    f.process.table.tell_next_group_call();

    f.host.group_memory_atomic_store(f.resource, WAIT_HEADER, 0).unwrap();
    f.process.table.group_memory_woken(f.resource, token).unwrap();
    // Any kernel entry can get here. The host has to come back for it.
    assert!(f.process.table.take_sooner_group_call());
    assert!(!f.process.table.take_sooner_group_call(), "it says so once");
    f.process.table.settle_group_requests(0, &mut f.host).unwrap();
    let channel = f.process.table.group_task_channel(f.parent).unwrap();
    assert_eq!(clone_word(&mut f, channel, None), kandelo_shared::ChannelStatus::Complete as u32);
    assert_eq!(clone_word(&mut f, channel + kandelo_shared::channel::RETURN_OFFSET as u32, None), 51);
    assert_eq!((completion_count(&mut f), f.process.table.next_group_call()), (0, None));
}

#[test]
fn a_mapping_call_of_a_program_that_ends_is_undone() {
    let mut f = clone_fixture();
    let (tid, before) = (f.parent.tid, in_use(&mut f).1);
    assert!(matches!(call(&mut f, tid, Syscall::Mmap, MAP_PRIVATE_MEMORY), Ok(GroupCall::Waits(_))));
    let (pid, generation) = (f.parent.pid, f.parent.generation);
    crate::syscalls::sys_exit(f.process.table.get_mut(pid).unwrap(), &mut f.host, 0);
    crate::wait_park::retire_process(pid);
    f.process.table.stop_group_place(pid, generation, &mut f.host).unwrap();
    // Its Worker is gone and sent nothing: the engine's wait ends by its time.
    for (_, token) in core::mem::take(&mut f.host.waits) {
        f.process.table.group_memory_woken(f.resource, token).unwrap();
    }
    f.process.table.settle_group_calls(0, &mut Launches::new(Ok(())), &mut f.host);
    assert!(f.process.table.group_operations().entries.is_empty());
    assert_eq!((answers(), in_use(&mut f).1), (alloc::vec![], before));
}

#[test]
fn a_clone_waits_and_then_asks_again_for_its_thread() {
    use kandelo_shared::wait_completion_wire::FLAG_CONTINUED;
    let mut f = clone_fixture();
    let (pid, before) = (f.parent.pid, in_use(&mut f));
    let ask = |f: &mut Fixture<Host>| {
        ask_for_thread(f, THREAD_FLAGS, PARENT_WORD);
        f.process.table.create_group_thread(pid, pid, &mut Launches::new(Ok(())), &mut f.host).unwrap()
    };
    assert!(matches!(ask(&mut f), Ok(GroupThread::Waits(_))));
    assert_eq!(wait_for_news(&mut f, &mut Launches::new(Ok(()))), [(pid, 0, FLAG_CONTINUED)]);
    let Ok(GroupThread::Made((launch, descriptor))) = ask(&mut f) else { panic!("there is a thread") };
    assert_eq!(descriptor.receipt.tid, launch.start.tid);
    assert!(f.process.table.group_operations().entries.is_empty());

    // The program ends before anybody comes for its next thread.
    assert!(matches!(ask(&mut f), Ok(GroupThread::Waits(_))));
    wait_for_news(&mut f, &mut Launches::new(Ok(())));
    assert!(f.process.table.get_mut(pid).unwrap().record_normal_exit(0));
    let parent = f.parent;
    f.process.table.end_group_calls_of(pid, parent.generation, 0, &mut Launches::new(Ok(())), &mut f.host);
    assert!(f.process.table.group_operations().entries.is_empty());
    assert_eq!(release(&mut f, parent), Ok(true));
    assert!(in_use(&mut f).1 < before.1);
}

#[test]
fn a_clone_that_waits_can_fail() {
    let mut f = clone_fixture();
    let pid = f.parent.pid;
    ask_for_thread(&mut f, THREAD_FLAGS, PARENT_WORD);
    let mut launches = Launches::new(Ok(()));
    let asked = f.process.table.create_group_thread(pid, pid, &mut launches, &mut f.host).unwrap();
    assert!(matches!(asked, Ok(GroupThread::Waits(_))));
    let operation = f.process.table.group_operations().entries.iter().next().map(|(key, _)| key.token).unwrap();
    ProcessTable::cancel_group_operation(f.process.table.group_call(f.parent.group, operation).unwrap(), Errno::ENOMEM);
    assert_eq!(wait_for_news(&mut f, &mut launches), [(pid, -(Errno::ENOMEM as i32), 0)]);
    assert!(f.process.table.get(pid).unwrap().threads.is_empty());
}

#[test]
fn the_wait_of_a_fork_becomes_that_of_the_launch() {
    use kandelo_shared::wait_completion_wire::FLAG_LAUNCH;
    let mut f = clone_fixture();
    let (pid, mut launches) = (f.parent.pid, Launches::new(Ok(())));
    let fork = |f: &mut Fixture<Host>, launches: &mut Launches| {
        f.process.table.serve_group_fork(pid, pid, launches, &mut f.host).unwrap().unwrap()
    };
    let generation = fork(&mut f, &mut launches);
    assert_eq!(wait_for_news(&mut f, &mut launches), [(pid, 0, FLAG_LAUNCH)]);
    assert!(f.process.table.group_operations().entries.is_empty(), "the caller's threads run again");
    let child = launches.made.unwrap().child;
    crate::wait_park::with(|parks| {
        parks.finish_launch(LAUNCH, child as i32);
        let [answer] = parks.take_completions()[..] else { panic!("one answer") };
        assert_eq!((answer.generation, answer.value), (generation, child as i32));
    });

    let mut refused = Launches::new(Err(Errno::EAGAIN));
    fork(&mut f, &mut refused);
    assert_eq!(wait_for_news(&mut f, &mut refused), [(pid, -(Errno::EAGAIN as i32), 0)]);
    assert_eq!(refused.removed, refused.made.map(|fork| fork.child));
}
