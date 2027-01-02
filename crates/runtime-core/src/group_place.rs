//! The place of a program in a memory group.
//!
//! A program of a memory group starts and ends as any other does
//! (`program_control`). Only its memory is of another kind: pages of the
//! group's one memory, found through a page table of its own. So a host asks
//! for a place here where it would make a memory, and gives it back where it
//! would let that memory go.
//!
//! - `reserve` takes the pages before the program is committed. If the group
//!   has no room, the caller of `execve` or `posix_spawn` still learns of it.
//! - The commit puts the reserved address space into the process.
//! - `open` lets the first Worker use the pages.
//! - `stop` tells every Worker of the program to leave.
//! - `release` gives the pages back, once the Workers are gone.
//!
//! A place is named by the process and the generation of its program, and
//! outlives both: a parent can reap a child whose Workers are still leaving.

use crate::group_layout::{Artifact, Layout};
use crate::memgroup::Backend;
use crate::memory::{MemoryManager, linear::InitialLayout};
use crate::memory_group::{GroupAdmission, ImageLayout, MemoryGroupId, ReplicaDescriptor};
use crate::process::HostIO;
use crate::process_table::ProcessTable;
use kandelo_shared::Errno;
use kandelo_shared::group_storage::Action;
use kandelo_shared::memory_group::{ReceiptRecord, TaskAction};

/// What a host learns of a reserved place.
pub struct Place {
    pub generation: u64,
    /// The group's memory (`HostIO::group_memory_create`).
    pub resource: u64,
    pub(crate) layout: Layout,
}

impl Place {
    /// What a host has to know of the program's memory: its pointer width, how
    /// many pages it has and may get, and its main channel
    /// (`shared::process_layout_contract`).
    pub fn layout(&self) -> [u64; 4] {
        let words = &self.layout.0;
        [4, words[0], words[1], words[4]]
    }
}

/// A place for a program that is not committed yet.
pub(crate) struct Reserved {
    target: u32,
    admission: GroupAdmission,
    space: crate::IoBox<AddressSpace>,
}

struct AddressSpace {
    memory: MemoryManager,
    channel: u64,
    threads: u32,
    tls: crate::thread_slots::TlsLayout,
}

impl AddressSpace {
    fn new(layout: &Layout) -> Result<Self, Errno> {
        // `Layout::configured` keeps every address below 4 GiB, and the
        // manager checks them again.
        let at = |index: usize| layout.0[index] as usize;
        let mut memory = MemoryManager::new();
        // A program can declare more than the manager's default.
        memory.set_address_space_end(at(9));
        memory.install_group_linear_layout(InitialLayout {
            initial_pages: layout.0[0] as u32,
            maximum_pages: layout.0[1] as u32,
            brk_base: at(6),
            mmap_base: at(7),
            brk_limit: at(8),
            control_start: at(2),
            control_end: at(3),
        })?;
        Ok(Self { memory, channel: layout.0[4], threads: layout.0[13] as u32, tls: layout.1 })
    }

    fn install(mut self, proc: &mut crate::process::Process) {
        self.memory.set_data_limit(proc.rlimits[2][0]);
        proc.memory = self.memory.into();
        proc.main_channel_addr = self.channel;
        proc.thread_slots.configure(self.threads, self.tls);
    }
}

#[cfg(test)]
pub(crate) fn install_for_test(layout: &Layout, proc: &mut crate::process::Process) {
    AddressSpace::new(layout).unwrap().install(proc);
}

/// The allocator and the wait queue of a group are locked by whichever
/// program uses them, and then answer `EAGAIN`, as a full group does. To a
/// host, `EINTR` says that it has to ask again.
pub(crate) fn ask_again(error: Errno) -> Errno {
    if error == Errno::EAGAIN { Errno::EINTR } else { error }
}

/// How sure a host is that no Worker of a program is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    Surely,
    /// One was ended without a sign that it had stopped. It may still write.
    Perhaps,
}

impl ProcessTable {
    /// Make sure `group` has its memory. Returns whether it was made now.
    pub fn provide_group_memory(&mut self, group: MemoryGroupId, host: &mut dyn HostIO) -> Result<bool, Errno> {
        if self.memory_groups().has_storage(group) {
            return Ok(false);
        }
        let initial = self.memory_groups().initial_backing_pages(group)?;
        self.memory_groups().create_storage(group, initial, host)?;
        // If this is the GPU's group, the device's restart begins now.
        let now = crate::wait_park::now_ns(host).ok().and_then(|now| u64::try_from(now).ok()).unwrap_or(0);
        self.kgpu_follow_backing(host, now);
        Ok(true)
    }

    /// Reserve a place in `group` for the program `target` of process `pid`,
    /// or for the program the host attached to it if `target` is 0. `EINTR` when
    /// a program of the group is just taking pages, or is about to give some
    /// back: ask again. `EAGAIN` says that the group has as many programs or
    /// threads as it may.
    ///
    /// `maximum_pages` and `thread_slots` are what the host gives a program
    /// at most.
    pub fn reserve_group_place(
        &mut self, pid: u32, target: u32, group: u32, maximum_pages: u32, thread_slots: u32, host: &mut dyn HostIO,
    ) -> Result<Place, Errno> {
        let id = self.memory_groups().resolve_group(group)?;
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        if proc.group_place.is_some() {
            return Err(Errno::EBUSY);
        }
        // The caller of `vfork` waits for the memory that this child runs on.
        if proc.pointer_width != 4 || proc.vfork_child {
            return Err(Errno::EOPNOTSUPP);
        }
        let attached = target == 0;
        let (artifact, generation) = if attached {
            self.validate_memory_group_admission(id, pid)?;
            (crate::exec_target::attached_group_artifact(proc, host)?, proc.exec_generation)
        } else {
            if self.exec_target_backend(pid, target)? != Backend::Grouped(id) {
                return Err(Errno::EPERM);
            }
            let artifact = Artifact::read(crate::exec_target::artifact_bytes(proc, pid, target)?)?;
            (artifact, proc.exec_generation.checked_add(1).ok_or(Errno::EOVERFLOW)?)
        };
        let limits = crate::process_layout::Limits { maximum_pages, threads: thread_slots }.of_next(proc);
        let layout = Layout::configured(artifact, limits.maximum_pages, limits.threads)?;
        if let Some(request) = proc.exec_requests.for_target(target) {
            request.check_room(4, layout.0[8] - layout.0[7])?;
        }
        let space = crate::IoBox::try_new(AddressSpace::new(&layout)?)?;
        self.provide_group_memory(id, host)?;
        if attached && artifact.psync {
            // A commit does this for any other program.
            self.get_mut(pid).ok_or(Errno::ESRCH)?.admit_psync()?;
        }

        // What a refusal means if an ended program is about to leave the group.
        let awaits_room = self.room_is_coming(id);
        let refusal = |error| if awaits_room { Errno::EINTR } else { error };
        let groups = self.memory_groups();
        let resource = groups.storage_resource(id)?;
        let admission = groups.prepare_image(id, pid, generation).map_err(|error| {
            if error == Errno::EAGAIN { refusal(error) } else { error }
        })?;
        let pages = ImageLayout {
            initial_pages: layout.0[0] as u32,
            maximum_pages: layout.0[1] as u32,
            scratch_bytes: kandelo_shared::process_memory::WASM_PAGE_SIZE,
        };
        if let Err(error) = groups.prepare_storage_image(admission, pages, host) {
            // No page was taken, unless the group's memory is broken. Then
            // what it holds stays charged to the group.
            groups.forget_image_without_pages(pid, generation);
            return Err(if error == Errno::ENOMEM { refusal(error) } else { ask_again(error) });
        }
        let proc = self.get_mut(pid).expect("validated process vanished");
        if attached {
            space.into_inner().install(proc);
            proc.exec_memory_group = None;
        } else {
            proc.group_place = Some(Reserved { target, admission, space });
        }
        Ok(Place { generation, resource, layout })
    }

    /// Whether the reserved place of `pid` is for `target`, in `group`.
    pub(crate) fn has_group_place(&self, pid: u32, target: u32, group: MemoryGroupId) -> bool {
        self.get(pid).is_some_and(|proc| {
            proc.group_place.as_ref().is_some_and(|reserved| {
                let execution = reserved.admission.execution();
                reserved.target == target
                    && reserved.admission.group() == group
                    && proc.exec_generation.checked_add(1) == Some(execution.exec_generation)
            })
        })
    }

    /// The commit made the program the image of `pid`: it gets its address
    /// space.
    pub(crate) fn take_group_place(&mut self, pid: u32) {
        let Some(proc) = self.get_mut(pid) else { return };
        let Some(reserved) = proc.group_place.take() else { return };
        debug_assert_eq!(reserved.admission.execution().exec_generation, proc.exec_generation);
        reserved.space.into_inner().install(proc);
    }

    /// The Worker of the program that `pid` runs is about to be made: let it
    /// use its place. No Worker of the program before may be left
    /// (`program_control`).
    pub fn open_group_place(&mut self, pid: u32, host: &mut dyn HostIO) -> Result<ReplicaDescriptor, Errno> {
        let record = self.memory_group_task(pid, pid)?.ok_or(Errno::ESRCH)?.record();
        self.memory_group_task_action(record, TaskAction::Start)?;
        let reply = self.memory_groups().storage_action(record, Action::Publish, 0, 0, host)?;
        reply.descriptor.ok_or(Errno::EIO)
    }

    /// Tell every Worker of program `generation` of `pid` to leave. `EINTR`
    /// when one is at the group's wait queue just then: ask again.
    pub fn stop_group_place(&mut self, pid: u32, generation: u64, host: &mut dyn HostIO) -> Result<(), Errno> {
        match self.group_place_root(pid, generation)? {
            Some(root) => {
                self.memory_groups().storage_action(root, Action::StopImage, 0, 0, host).map(drop).map_err(ask_again)
            }
            None => Ok(()),
        }
    }

    /// Give back the place of program `generation` of `pid`, whose Workers
    /// are gone, or which got none. `EINTR` when something still refers to its
    /// pages: ask again. Returns whether the group got the pages.
    pub fn release_group_place(
        &mut self, pid: u32, generation: u64, gone: Gone, host: &mut dyn HostIO,
    ) -> Result<bool, Errno> {
        if let Some(proc) = self.get_mut(pid) {
            if proc.group_place.as_ref().is_some_and(|place| place.admission.execution().exec_generation == generation) {
                proc.group_place = None;
            }
        }
        // Whoever waits to make a group looks again: this one gets room back or
        // ends, or never will. Calls inside the group count the changes
        // themselves (`group_room`).
        crate::wakeup::push_device_readable();
        let Some(root) = self.group_place_root(pid, generation)? else {
            // It got no pages, or they went back before.
            self.memory_groups().forget_image_without_pages(pid, generation);
            return Ok(true);
        };
        if gone == Gone::Perhaps {
            // Nobody can use these pages again.
            self.memory_groups().quarantine_image_tasks(root)?;
            let _ = self.memory_groups().storage_action(root, Action::ContainImage, 0, 0, host);
            return Ok(false);
        }
        self.memory_groups().release_image(root, host).map_err(ask_again)?;
        self.forget_released_group_completions(root, true);
        let group = self.memory_groups().resolve_group(root.group)?;
        match self.memory_groups().sweep_storage_objects(group, host) {
            Ok(_) | Err(Errno::EAGAIN) => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// The main thread's receipt of a program that has pages.
    fn group_place_root(&mut self, pid: u32, generation: u64) -> Result<Option<ReceiptRecord>, Errno> {
        let groups = self.memory_groups();
        let Some(group) = groups.image_group(pid, generation) else { return Ok(None) };
        let image = ReceiptRecord { group: group.as_raw(), pid, tid: pid, serial: 0, generation };
        match groups.storage(group).and_then(|storage| storage.root_for_image(image)) {
            Ok(root) => Ok(Some(root.record())),
            Err(Errno::ESRCH | Errno::ENOENT) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group_test_host::{Host, storage_host};
    use crate::grouped_exec::tests::{Fixture, grouped};
    use crate::memory_group::{MemoryGroupLimits, MemoryGroupSnapshot};
    use crate::process::test_host::NoopHost;
    use crate::syscalls::{sys_exit_with_locks, sys_fcntl, sys_open, sys_read};
    use kandelo_shared::flags::{O_CLOEXEC, O_RDONLY};

    const PAGES: u32 = 2048;
    const PAGE: usize = 65536;

    /// A computer with one group, and a process that may join it.
    struct Computer {
        f: Fixture,
        host: Host,
        group: MemoryGroupId,
    }

    impl Computer {
        fn new() -> Self {
            let mut f = Fixture::new();
            f.table.memory_groups().configure(PAGES, 1).unwrap();
            let limits = MemoryGroupLimits { maximum_pages: PAGES, maximum_processes: 2, maximum_tasks: 4 };
            let group = f.table.memory_groups().create(limits).unwrap();
            let pid = f.pid;
            f.table.join_memory_group_for_test(group, pid);
            Self { f, host: storage_host(), group }
        }

        /// One whose process runs a program in the group.
        fn running() -> Self {
            let mut computer = Self::new();
            let pid = computer.f.pid;
            computer.f.table.get_mut(pid).unwrap().grouped_artifact = Some(Artifact::read(&grouped(3)).unwrap());
            assert_eq!(computer.reserve(0).unwrap().generation, 0);
            computer.open().unwrap();
            computer
        }

        fn reserve(&mut self, target: u32) -> Result<Place, Errno> {
            let pid = self.f.pid;
            self.f.table.reserve_group_place(pid, target, self.group.as_raw(), PAGES, 8, &mut self.host)
        }

        fn commit(&mut self, target: u32) -> Result<(), Errno> {
            let pid = self.f.pid;
            self.f.table.commit_exec_target(&mut self.host, pid, pid, target)
        }

        fn open(&mut self) -> Result<ReplicaDescriptor, Errno> {
            self.f.table.open_group_place(self.f.pid, &mut self.host)
        }

        fn release(&mut self, generation: u64, gone: Gone) -> Result<bool, Errno> {
            self.f.table.release_group_place(self.f.pid, generation, gone, &mut self.host)
        }

        fn ledger(&mut self) -> MemoryGroupSnapshot {
            self.f.table.memory_groups().snapshot(self.group).unwrap()
        }

        fn counts(&mut self) -> (u32, u32, u32) {
            let ledger = self.ledger();
            (ledger.processes, ledger.tasks, ledger.images)
        }

        fn pages(&mut self) -> u32 {
            self.f.table.memory_groups().storage_allocated_pages(self.group, &mut self.host).unwrap()
        }

        fn exit(&mut self) {
            let (proc, locks) = self.f.table.process_and_advisory_locks(self.f.pid).unwrap();
            sys_exit_with_locks(proc, locks, &mut NoopHost, 0);
        }
    }

    #[test]
    fn a_program_replaces_another_one_in_its_group() {
        let mut m = Computer::running();
        let (pid, one) = (m.f.pid, m.pages());
        for _ in 0..3 {
            m.f.target(&grouped(3));
        }
        let target = m.f.target(&grouped(3));
        let path = b"/tmp/grouped-exec-admission";
        let proc = m.f.table.get_mut(pid).unwrap();
        let keep = sys_open(proc, &mut NoopHost, path, O_RDONLY, 0).unwrap();
        let close = sys_open(proc, &mut NoopHost, path, O_RDONLY | O_CLOEXEC, 0).unwrap();
        let high = sys_fcntl(proc, keep, kandelo_shared::fcntl_cmd::F_DUPFD_CLOEXEC, 256).unwrap();
        let grown = proc.memory.get_brk() + PAGE;
        proc.memory.set_brk(grown);
        let brk = proc.memory.get_brk();

        // Nothing of the program that runs changes before the commit.
        let place = m.reserve(target).unwrap();
        assert_eq!(place.generation, 1);
        assert_eq!(m.counts(), (1, 2, 2));
        assert_eq!(m.pages(), 2 * one - 1, "the group's own page is there once");
        assert_eq!(m.f.table.get(pid).unwrap().memory.get_brk(), brk);
        assert!(matches!(m.reserve(target), Err(Errno::EBUSY)));

        m.commit(target).unwrap();
        let proc = m.f.table.get_mut(pid).unwrap();
        assert_eq!((proc.pid, proc.exec_generation), (pid, 1));
        let [_, initial, maximum, channel] = place.layout();
        assert_eq!(proc.memory.group_virtual_extent(), Some(initial as u32));
        assert_eq!(proc.memory.group_virtual_maximum(), Some(maximum as u32));
        assert_eq!(proc.memory.get_brk() as u64, initial * PAGE as u64);
        assert_eq!(proc.main_channel_addr, channel);
        assert!(proc.prepared_exec_targets.drain().next().is_none());
        let mut header = [0; 4];
        assert_eq!(sys_read(proc, &mut NoopHost, keep, &mut header), Ok(4));
        assert!(proc.fd_table.get(high).is_err() && proc.fd_table.get(close).is_err());

        // The host has stopped the old Workers by now, and gives their place
        // back in its own time.
        m.f.table.stop_group_place(pid, 0, &mut m.host).unwrap();
        assert_eq!(m.open().unwrap().receipt.generation, 1);
        assert_eq!(m.release(0, Gone::Surely), Ok(true));
        assert_eq!((m.counts(), m.pages()), ((1, 1, 1), one));
        assert_eq!(m.release(0, Gone::Surely), Ok(true), "a second release changes nothing");
        assert_eq!(m.counts(), (1, 1, 1));
    }

    #[test]
    fn a_place_that_is_not_needed_goes_back() {
        let mut m = Computer::running();
        let (counts, pages) = (m.counts(), m.pages());
        let target = m.f.target(&grouped(3));
        for _ in 0..2 {
            let generation = m.reserve(target).unwrap().generation;
            assert_eq!(m.release(generation, Gone::Surely), Ok(true));
            assert_eq!((m.counts(), m.pages()), (counts, pages));
        }
        // One that was committed as well.
        m.reserve(target).unwrap();
        m.commit(target).unwrap();
        m.exit();
        assert_eq!(m.release(1, Gone::Surely), Ok(true));
        assert_eq!((m.counts(), m.pages()), (counts, pages));
    }

    #[test]
    fn a_full_group_waits_for_programs_that_have_ended() {
        let mut m = Computer::running();
        for generation in 1..4 {
            let target = m.f.target(&grouped(3));
            assert_eq!(m.reserve(target).unwrap().generation, generation);
            m.commit(target).unwrap();
            m.open().unwrap();
        }
        assert_eq!(m.counts(), (1, 4, 4), "as many as the group may have");
        let target = m.f.target(&grouped(3));
        assert_eq!(m.reserve(target).map(drop), Err(Errno::EINTR));
        m.release(0, Gone::Surely).unwrap();
        let generation = m.reserve(target).unwrap().generation;
        m.release(generation, Gone::Surely).unwrap();

        // Places that never come back are no reason to wait.
        for generation in 1..3 {
            m.release(generation, Gone::Perhaps).unwrap();
        }
        m.reserve(target).unwrap();
        m.commit(target).unwrap();
        m.open().unwrap();
        let next = m.f.target(&grouped(3));
        assert_eq!(m.reserve(next).map(drop), Err(Errno::EINTR));
        m.release(3, Gone::Perhaps).unwrap();
        assert_eq!(m.reserve(next).map(drop), Err(Errno::EAGAIN));
    }

    #[test]
    fn a_commit_needs_a_place_for_just_that_program() {
        let mut m = Computer::running();
        let (target, other) = (m.f.target(&grouped(3)), m.f.target(&grouped(3)));
        let generation = m.reserve(other).unwrap().generation;
        assert_eq!(m.commit(target), Err(Errno::EBUSY));
        let proc = m.f.table.get(m.f.pid).unwrap();
        assert_eq!(proc.exec_generation, 0);
        assert!(proc.prepared_exec_targets.get(target).is_err(), "a refusal consumes the target");
        m.release(generation, Gone::Surely).unwrap();
        assert_eq!(m.commit(other), Err(Errno::EBUSY));
    }

    #[test]
    fn a_program_without_room_for_its_arguments_gets_no_place() {
        let mut m = Computer::new();
        let (pid, group) = (m.f.pid, m.group.as_raw());
        let target = m.f.target(&grouped(3));
        let proc = m.f.table.get_mut(pid).unwrap();
        let argv = crate::process::ProcessStrings::copy_from(&[[b'x'; PAGE]]).unwrap();
        proc.exec_requests.insert(crate::exec_request::ExecRequest::for_test(proc, target, argv));
        // The program and its control area end at page 259.
        let mut reserve = |pages| m.f.table.reserve_group_place(pid, target, group, pages, 8, &mut m.host).map(drop);
        assert_eq!(reserve(260), Err(Errno::E2BIG));
        assert_eq!(reserve(261), Ok(()));
    }

    #[test]
    fn a_program_from_outside_joins_the_group_and_one_without_a_build_leaves_it() {
        let mut m = Computer::new();
        let pid = m.f.pid;
        let target = m.f.target(&grouped(3));
        m.reserve(target).unwrap();
        m.commit(target).unwrap();
        assert_eq!(m.f.table.process_memory_group(pid), Ok(Some(m.group)));
        assert!(m.f.table.get(pid).unwrap().exec_memory_group.is_none());
        // It needs no other program to stop: the ordinary one is not here.
        m.open().unwrap();

        let ordinary = m.f.target(include_bytes!("../../../abi/program-fixtures/v57/echo.wasm"));
        assert!(matches!(m.reserve(ordinary), Err(Errno::EPERM)));
        m.commit(ordinary).unwrap();
        let proc = m.f.table.get(pid).unwrap();
        assert_eq!(proc.exec_generation, 2);
        assert_eq!(proc.memory.group_virtual_extent(), None);
        assert_eq!(m.f.table.process_memory_group(pid), Ok(None));
        assert_eq!(m.counts(), (1, 1, 1), "its Workers have not stopped");
        assert_eq!(m.release(1, Gone::Surely), Ok(true));
        assert_eq!((m.counts(), m.pages()), ((0, 0, 0), 1));
    }

    #[test]
    fn a_place_outlives_its_process() {
        let mut m = Computer::running();
        let (pid, group) = (m.f.pid, m.group);
        let tid = m.f.table.create_thread(pid, pid, 0x8000, 0, 0).unwrap();
        let thread = m.f.table.memory_group_task(pid, tid).unwrap().unwrap();
        m.f.table.memory_groups().prepare_storage_thread(thread, &mut m.host).unwrap();
        let target = m.f.target(&grouped(3));
        m.reserve(target).unwrap();
        m.exit();
        assert!(m.f.table.remove_process(pid).is_some());
        assert_eq!(m.counts(), (1, 3, 2));

        // Its Workers are told to leave, and the one place may not be used
        // again before the thread that was being made has been given up.
        m.f.table.stop_group_place(pid, 0, &mut m.host).unwrap();
        assert_eq!(m.release(1, Gone::Surely), Ok(true));
        assert_eq!(m.release(0, Gone::Surely), Err(Errno::EINTR));
        m.f.table.memory_groups().cancel_unconstructed_with_storage(thread, &mut m.host).unwrap();
        assert_eq!(m.release(0, Gone::Surely), Ok(true));
        assert_eq!((m.counts(), m.pages()), ((0, 0, 0), 1));
        assert_eq!(m.f.table.memory_groups().snapshot(group).unwrap().quarantined_tasks, 0);
    }

    #[test]
    fn stopping_clears_the_run_word_of_every_worker() {
        use crate::process::HostIO;
        use kandelo_shared::program_extensions::memory_group_v3::REPLICA_RUN;
        let mut m = Computer::running();
        let pid = m.f.pid;
        let main = m.f.table.memory_group_task(pid, pid).unwrap().unwrap();
        let main = m.f.table.memory_groups().storage_descriptor(main).unwrap();
        let tid = m.f.table.create_thread(pid, pid, 0x8000, 0, 0).unwrap();
        let thread = m.f.table.memory_group_task(pid, tid).unwrap().unwrap();
        let groups = m.f.table.memory_groups();
        groups.prepare_storage_thread(thread, &mut m.host).unwrap();
        groups.start(thread).unwrap();
        let thread = groups.publish_storage(thread).unwrap();
        let run = |m: &Computer, replica: &ReplicaDescriptor| {
            m.host.group_memory_atomic_load(main.resource, replica.replica + REPLICA_RUN).unwrap()
        };
        assert_eq!((run(&m, &main), run(&m, &thread)), (1, 1));
        m.f.table.stop_group_place(pid, 0, &mut m.host).unwrap();
        assert_eq!((run(&m, &main), run(&m, &thread)), (0, 0));
        assert_eq!(m.f.table.stop_group_place(pid, 7, &mut m.host), Ok(()), "there is no such program");
        assert_eq!(m.release(0, Gone::Surely), Ok(true));
        assert_eq!(m.counts(), (0, 0, 0));
    }

    #[test]
    fn a_group_that_is_busy_asks_to_be_asked_again() {
        use crate::process::HostIO;
        use kandelo_shared::program_extensions::memory_group_v3::{CONTROL, WAIT_HEADER};
        let mut m = Computer::running();
        let (pid, counts) = (m.f.pid, m.counts());
        let resource = m.f.table.memory_groups().storage_resource(m.group).unwrap();
        let target = m.f.target(&grouped(3));
        m.host.group_memory_atomic_store(resource, CONTROL, 1).unwrap();
        assert_eq!(m.reserve(target).err(), Some(Errno::EINTR));
        assert_eq!(m.counts(), counts);
        m.host.group_memory_atomic_store(resource, CONTROL, 0).unwrap();
        m.host.group_memory_atomic_store(resource, WAIT_HEADER, 1).unwrap();
        assert_eq!(m.f.table.stop_group_place(pid, 0, &mut m.host), Err(Errno::EINTR));
        assert_eq!(m.release(0, Gone::Surely), Err(Errno::EINTR));
        m.host.group_memory_atomic_store(resource, WAIT_HEADER, 0).unwrap();
        assert_eq!(m.release(0, Gone::Surely), Ok(true));
        assert_eq!(m.counts(), (0, 0, 0));
    }

    #[test]
    fn pages_that_a_worker_may_still_use_are_never_used_again() {
        let mut m = Computer::running();
        let (counts, pages) = (m.counts(), m.pages());
        m.exit();
        assert_eq!(m.release(0, Gone::Perhaps), Ok(false));
        assert_eq!((m.counts(), m.pages()), (counts, pages));
        assert_eq!(m.ledger().quarantined_tasks, 1);
    }

    #[test]
    fn a_group_without_room_refuses_and_keeps_nothing() {
        let mut m = Computer::running();
        let pid = m.f.pid;
        let target = m.f.target(&grouped(3));
        // Metadata of the kernel itself.
        let (before, pages) = (m.ledger(), m.pages());
        let (mut refused, mut admitted) = (0, 0);
        for after in 0..24 {
            let held = crate::io_buffer::IO_MEMORY.usage().0;
            crate::prepared_map::fail_after_allocations(after);
            let result = m.reserve(target);
            crate::prepared_map::fail_after_allocations(usize::MAX);
            match result {
                Ok(place) => {
                    admitted += 1;
                    m.release(place.generation, Gone::Surely).unwrap();
                }
                Err(Errno::ENOMEM) => refused += 1,
                Err(error) => panic!("unexpected {error:?}"),
            }
            assert_eq!((m.ledger(), m.pages()), (before, pages));
            assert!(m.f.table.get(pid).unwrap().group_place.is_none());
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
        }
        assert!(refused > 0 && admitted > 0);
        // Tasks: the program that is replaced still has its three threads.
        for _ in 0..3 {
            m.f.table.create_thread(pid, pid, 0x8000, 0, 0).unwrap();
        }
        let before = m.ledger();
        assert!(matches!(m.reserve(target), Err(Errno::EAGAIN)));
        assert_eq!(m.ledger(), before);
        assert_eq!(m.f.table.exec_generation(pid), Ok(0));
    }

    #[test]
    fn a_thread_that_execs_becomes_the_main_thread_of_the_new_program() {
        let mut m = Computer::running();
        let pid = m.f.pid;
        let tid = m.f.table.create_thread(pid, pid, 0x8000, 0, 0).unwrap();
        let thread = m.f.table.memory_group_task(pid, tid).unwrap().unwrap();
        let groups = m.f.table.memory_groups();
        groups.prepare_storage_thread(thread, &mut m.host).unwrap();
        groups.start(thread).unwrap();
        groups.publish_storage(thread).unwrap();
        let target = m.f.target_for(&grouped(3), tid);
        m.reserve(target).unwrap();
        m.f.table.commit_exec_target(&mut m.host, pid, tid, target).unwrap();
        assert!(m.f.table.get(pid).unwrap().get_thread(tid).is_none());
        assert_eq!(m.open().unwrap().receipt.tid, pid);
        assert_eq!(m.release(0, Gone::Surely), Ok(true));
        assert_eq!(m.counts(), (1, 1, 1));
    }
}
