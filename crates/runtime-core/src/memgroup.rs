//! `kandelo.memgroup.v1`: a guest creates memory groups, opens them, selects
//! one for its next exec, inspects them and stops them.
//!
//! The ledger in [`crate::memory_group`] owns a group's budget, quotas and
//! members. This module owns what a guest can ask of it:
//!
//! - A **group descriptor** is a kernel-owned character-device OFD with the
//!   [`crate::ofd::MEMGROUP_FD_HOST_HANDLE`] sentinel and a
//!   [`crate::ofd::DriOfdState::MemGroup`] sidecar. It carries the rights its
//!   opener was granted, so passing it passes them. It has no read, write,
//!   seek or map operation.
//! - A process's **exec memory group** is where its next successful exec
//!   starts. `fork` and `posix_spawn` children inherit it. An exec applies
//!   and clears it.
//! - The **launch decision** answers, for every exec and spawn, which backend
//!   the new image uses. Hosts ask it; they do not choose.

use crate::memory_group::{GroupHold, MemoryGroupAttributes, MemoryGroupId};
use crate::process::{HostIO, Process};
use crate::process_table::ProcessTable;
use wasm_posix_shared::memgroup::*;
use wasm_posix_shared::Errno;

/// What an open group descriptor carries. The owner and mode are copied at
/// open: a group's attributes never change, and `fstat` needs no ledger.
#[derive(Clone, Debug)]
pub struct Descriptor {
    hold: GroupHold,
    rights: u32,
    uid: u32,
    gid: u32,
    mode: u32,
}

impl Descriptor {
    pub fn raw_group(&self) -> u32 {
        self.hold.raw_group()
    }
    pub fn rights(&self) -> u32 {
        self.rights
    }
    pub fn uid(&self) -> u32 {
        self.uid
    }
    pub fn gid(&self) -> u32 {
        self.gid
    }
    pub fn mode(&self) -> u32 {
        self.mode
    }

    /// The bytes fork carries for this descriptor.
    pub(crate) fn fork_record(&self) -> [u32; 5] {
        [self.raw_group(), self.rights, self.uid, self.gid, self.mode]
    }

    /// Rebuild a forked descriptor. The parent's descriptor is still open, so
    /// the group it names is still held.
    pub(crate) fn from_fork_record(record: [u32; 5]) -> Result<Self, Errno> {
        let hold = GroupHold::lookup(record[0]).ok_or(Errno::EINVAL)?;
        Ok(Self { hold, rights: record[1], uid: record[2], gid: record[3], mode: record[4] })
    }
}

/// Where a launch's image belongs, and whether the caller asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchTarget {
    /// No group: ordinary rules.
    None,
    /// The process's exec memory group names it. Membership is the request,
    /// so a program with no grouped build is refused.
    Requested(MemoryGroupId),
    /// The process's current image, or a spawn child's parent, is a member.
    /// A program with no grouped build runs ordinary instead.
    Inherited(MemoryGroupId),
}

/// The backend a retained exec target will run on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Ordinary,
    Grouped(MemoryGroupId),
}

/// Whether `proc` may allocate GPU-scanned storage: its image runs in the
/// group the computer's GPU device serves.
///
/// The DRM ioctl and `mmap` paths ask this with only the process in hand,
/// so it reads the kernel's ledger, as procfs does. A unit test builds a
/// table of its own, which that ledger knows nothing of; there the ledger's
/// rule is tested directly (`MemoryGroups::image_serves_gpu`) and this
/// answers only whether the process is in a group.
pub(crate) fn process_may_use_gpu(proc: &Process) -> bool {
    if proc.memory.group_virtual_extent().is_none() {
        return false;
    }
    #[cfg(not(test))]
    {
        crate::process_table::global_memory_groups().image_serves_gpu(proc.pid, proc.exec_generation)
    }
    #[cfg(test)]
    {
        true
    }
}

fn install_fd(proc: &mut Process, descriptor: Descriptor, cloexec: bool) -> Result<i32, Errno> {
    let path = crate::IoBuffer::formatted(format_args!("anon_inode:memgroup:{}", descriptor.raw_group()))?;
    let flags = if cloexec { wasm_posix_shared::fd_flags::FD_CLOEXEC } else { 0 };
    proc.open_descriptor(
        crate::ofd::FileType::CharDevice,
        wasm_posix_shared::flags::O_RDONLY,
        &path,
        flags,
        move |_, description| {
            description.dri_state =
                Some(crate::IoBox::try_new(crate::ofd::DriOfdState::MemGroup(descriptor))?);
            Ok(crate::ofd::MEMGROUP_FD_HOST_HANDLE)
        },
    )
}

/// The group descriptor behind `fd`: `EBADF` for a closed descriptor,
/// `EINVAL` for a descriptor of any other kind.
fn from_fd(proc: &Process, fd: i32) -> Result<Descriptor, Errno> {
    let entry = proc.fd_table.get(fd)?;
    match proc.ofd_table.get(entry.ofd_ref.0).ok_or(Errno::EBADF)?.dri_state.as_deref() {
        Some(crate::ofd::DriOfdState::MemGroup(descriptor)) => Ok(descriptor.clone()),
        _ => Err(Errno::EINVAL),
    }
}

fn read_record<T: Copy>(arg: &[u8]) -> Result<T, Errno> {
    if arg.len() != core::mem::size_of::<T>() {
        return Err(Errno::EINVAL);
    }
    // SAFETY: every op record is plain data and `arg` holds exactly one.
    Ok(unsafe { core::ptr::read_unaligned(arg.as_ptr().cast()) })
}

fn write_record<T: Copy>(arg: &mut [u8], value: T) {
    debug_assert_eq!(arg.len(), core::mem::size_of::<T>());
    // SAFETY: `read_record` proved the length for this same record type.
    unsafe { core::ptr::write_unaligned(arg.as_mut_ptr().cast(), value) };
}

impl ProcessTable {
    /// One `kandelo.memgroup.v1` op from process `pid`. A non-negative
    /// result is the op's answer.
    pub fn memgroup_request(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        op: i32,
        arg: &mut [u8],
    ) -> Result<i32, Errno> {
        match op {
            MEMGROUP_OP_CREATE => self.memgroup_create(host, pid, arg),
            MEMGROUP_OP_OPEN => self.memgroup_open(pid, arg),
            MEMGROUP_OP_SET_EXEC => self.memgroup_set_exec(pid, arg),
            MEMGROUP_OP_STAT => self.memgroup_stat(host, pid, arg),
            MEMGROUP_OP_KILL => self.memgroup_kill(host, pid, arg),
            _ => Err(Errno::EINVAL),
        }
    }

    fn memgroup_create(&mut self, host: &mut dyn HostIO, pid: u32, arg: &mut [u8]) -> Result<i32, Errno> {
        let request: MemgroupCreate = read_record(arg)?;
        if request.options & !MEMGROUP_CREATE_OPTIONS != 0 || request.fd_flags & !MEMGROUP_FD_FLAGS != 0 {
            return Err(Errno::EINVAL);
        }
        let cloexec = request.fd_flags & MEMGROUP_CLOEXEC != 0;
        if request.options & MEMGROUP_JOIN_EXISTING != 0 {
            let name = name_bytes(&request.name).ok_or(Errno::EINVAL)?;
            if name.is_empty() {
                return Err(Errno::EINVAL);
            }
            if let Some(existing) = self.joinable_group_named(name) {
                return self.open_group_for(pid, existing, None, cloexec);
            }
        }
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        let attributes = MemoryGroupAttributes {
            memory_bytes: request.memory_bytes,
            maximum_processes: request.maximum_processes,
            maximum_tasks: request.maximum_tasks,
            flags: request.flags,
            mode: request.mode,
            uid: proc.effective_uid(),
            gid: proc.effective_gid(),
            name: request.name,
        };
        let group = self.create_memory_group(attributes, host)?;
        // If the descriptor cannot be installed, this hold is the group's
        // only reference: dropping it lets the lifetime pass remove the
        // group and return its reservation.
        let hold = self.memory_groups().hold(group)?;
        let descriptor = Descriptor {
            hold,
            rights: MEMGROUP_RIGHTS,
            uid: attributes.uid,
            gid: attributes.gid,
            mode: attributes.mode,
        };
        let proc = self.get_mut(pid).ok_or(Errno::ESRCH)?;
        install_fd(proc, descriptor, cloexec)
    }

    /// The live named group a `JOIN_EXISTING` create or launch joins instead
    /// of creating. A group that is stopping is not joinable: the caller
    /// gets a new group of that name once the old one has given it up.
    fn joinable_group_named(&mut self, name: &[u8]) -> Option<MemoryGroupId> {
        let groups = self.memory_groups();
        let group = groups.find_by_name(name)?;
        groups.snapshot(group).is_ok_and(|snapshot| snapshot.accepting).then_some(group)
    }

    /// Install a descriptor for `group` with the rights its mode grants the
    /// caller. `requested` limits them to what an `OPEN` asked for and makes
    /// a missing one `EACCES`; without it the caller gets every right it is
    /// entitled to, which must include the join right.
    fn open_group_for(
        &mut self,
        pid: u32,
        group: MemoryGroupId,
        requested: Option<u32>,
        cloexec: bool,
    ) -> Result<i32, Errno> {
        let identity = self.memory_groups().identity(group)?;
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        let granted = identity.rights_for(
            proc.effective_uid(),
            proc.effective_gid(),
            proc.supplementary_groups(),
        );
        let rights = match requested {
            Some(requested) if requested & !granted != 0 => return Err(Errno::EACCES),
            Some(requested) => requested,
            None if granted & MEMGROUP_RIGHT_JOIN == 0 => return Err(Errno::EACCES),
            None => granted,
        };
        let descriptor = Descriptor {
            hold: self.memory_groups().hold(group)?,
            rights,
            uid: identity.uid,
            gid: identity.gid,
            mode: identity.mode,
        };
        let proc = self.get_mut(pid).ok_or(Errno::ESRCH)?;
        install_fd(proc, descriptor, cloexec)
    }

    fn memgroup_open(&mut self, pid: u32, arg: &mut [u8]) -> Result<i32, Errno> {
        let request: MemgroupOpen = read_record(arg)?;
        if request.reserved != 0
            || request.fd_flags & !MEMGROUP_FD_FLAGS != 0
            || request.rights == 0
            || request.rights & !MEMGROUP_RIGHTS != 0
        {
            return Err(Errno::EINVAL);
        }
        let name = name_bytes(&request.name).ok_or(Errno::EINVAL)?;
        let group = if name.is_empty() {
            self.memory_groups().resolve_group(request.id)?
        } else {
            if request.id != 0 {
                return Err(Errno::EINVAL);
            }
            self.memory_groups().find_by_name(name).ok_or(Errno::ENOENT)?
        };
        self.open_group_for(pid, group, Some(request.rights), request.fd_flags & MEMGROUP_CLOEXEC != 0)
    }

    fn memgroup_set_exec(&mut self, pid: u32, arg: &mut [u8]) -> Result<i32, Errno> {
        let request: MemgroupSetExec = read_record(arg)?;
        if request.reserved != 0 {
            return Err(Errno::EINVAL);
        }
        if request.fd == MEMGROUP_NO_FD {
            self.get_mut(pid).ok_or(Errno::ESRCH)?.exec_memory_group = None;
            return Ok(0);
        }
        let descriptor = from_fd(self.get(pid).ok_or(Errno::ESRCH)?, request.fd)?;
        if descriptor.rights & MEMGROUP_RIGHT_JOIN == 0 {
            return Err(Errno::EACCES);
        }
        let group = self.memory_groups().resolve_group(descriptor.raw_group())?;
        if !self.memory_groups().snapshot(group)?.accepting {
            return Err(Errno::EBUSY);
        }
        // A running image never moves, and this plan has no exec that moves
        // between groups: say so now instead of failing the exec later.
        if self.process_memory_group(pid)?.is_some_and(|current| current != group) {
            return Err(Errno::EBUSY);
        }
        self.get_mut(pid).ok_or(Errno::ESRCH)?.exec_memory_group = Some(descriptor.hold);
        Ok(0)
    }

    fn memgroup_stat(&mut self, host: &mut dyn HostIO, pid: u32, arg: &mut [u8]) -> Result<i32, Errno> {
        let request: MemgroupStat = read_record(arg)?;
        let (group, rights) = if request.fd == MEMGROUP_NO_FD {
            (self.process_memory_group(pid)?.ok_or(Errno::ENOENT)?, MEMGROUP_RIGHTS)
        } else {
            let descriptor = from_fd(self.get(pid).ok_or(Errno::ESRCH)?, request.fd)?;
            if descriptor.rights & MEMGROUP_RIGHT_READ == 0 {
                return Err(Errno::EACCES);
            }
            (self.memory_groups().resolve_group(descriptor.raw_group())?, descriptor.rights)
        };
        let mut stat = self.memory_group_stat(host, group)?;
        stat.fd = request.fd;
        stat.rights = rights;
        write_record(arg, stat);
        Ok(0)
    }

    /// A group's attributes and counts, as `STAT` and procfs report them.
    /// `fd` and `rights` are left zero for the caller to fill.
    pub fn memory_group_stat(
        &mut self,
        host: &mut dyn HostIO,
        group: MemoryGroupId,
    ) -> Result<MemgroupStat, Errno> {
        self.memory_groups().stat(group, Some(host))
    }

    /// `/proc/kandelo/memgroups/<id>/procs`: one member pid per line, for a
    /// reader the group's mode grants the read right.
    pub fn render_memory_group_procs(
        &self,
        group: MemoryGroupId,
        reader: &Process,
    ) -> Result<crate::IoBuffer<u8>, Errno> {
        let identity = self.memory_groups_ref().identity(group)?;
        let granted = identity.rights_for(
            reader.effective_uid(),
            reader.effective_gid(),
            reader.supplementary_groups(),
        );
        if granted & MEMGROUP_RIGHT_READ == 0 {
            return Err(Errno::EACCES);
        }
        let mut out = crate::IoBuffer::try_with_capacity(64)?;
        let mut cursor = 0;
        while let Some((pid, process)) = self
            .live_processes_descending()
            .filter(|(pid, _)| *pid > cursor)
            .min_by_key(|(pid, _)| *pid)
        {
            cursor = pid;
            // The reader's own record is borrowed by its syscall; read its
            // generation from that borrow, not through the table.
            let generation = if pid == reader.pid { reader.exec_generation } else { process.exec_generation };
            if self.memory_groups_ref().image_group(pid, generation) == Some(group) {
                out.try_write_fmt(format_args!("{pid}\n"))?;
            }
        }
        Ok(out)
    }

    /// `/proc/<pid>/memgroup`: the group of the process's image and its exec
    /// memory group.
    pub fn render_process_memory_group(&self, target: &Process) -> Result<crate::IoBuffer<u8>, Errno> {
        let groups = self.memory_groups_ref();
        let mut out = crate::IoBuffer::try_with_capacity(96)?;
        match groups.image_group(target.pid, target.exec_generation) {
            Some(group) => {
                let identity = groups.identity(group)?;
                let name = core::str::from_utf8(identity.name()).map_err(|_| Errno::EIO)?;
                out.try_write_fmt(format_args!("image:\t{} {}\n", group.as_raw(), name))?;
            }
            None => out.try_write_fmt(format_args!("image:\tnone\n"))?,
        }
        match target.exec_memory_group.as_ref() {
            Some(hold) => out.try_write_fmt(format_args!("exec:\t{}\n", hold.raw_group()))?,
            None => out.try_write_fmt(format_args!("exec:\tnone\n"))?,
        }
        Ok(out)
    }

    fn memgroup_kill(&mut self, host: &mut dyn HostIO, pid: u32, arg: &mut [u8]) -> Result<i32, Errno> {
        let request: MemgroupKill = read_record(arg)?;
        if request.reserved != 0 {
            return Err(Errno::EINVAL);
        }
        let descriptor = from_fd(self.get(pid).ok_or(Errno::ESRCH)?, request.fd)?;
        if descriptor.rights & MEMGROUP_RIGHT_ADMIN == 0 {
            return Err(Errno::EACCES);
        }
        let group = self.memory_groups().resolve_group(descriptor.raw_group())?;
        self.kill_memory_group(host, group, pid)?;
        Ok(0)
    }

    /// Seal `group` and send `SIGKILL` to every member, as `cgroup.kill`
    /// does. The sender is killed last so its own request completes.
    pub fn kill_memory_group(
        &mut self,
        host: &mut dyn HostIO,
        group: MemoryGroupId,
        sender: u32,
    ) -> Result<(), Errno> {
        self.memory_groups().seal(group)?;
        let sender_uid = self.get(sender).map_or(0, Process::real_uid);
        let signal = wasm_posix_shared::signal::SIGKILL;
        let mut cursor = 0;
        let mut kill_sender = false;
        loop {
            let next = self
                .live_processes_descending()
                .map(|(member, _)| member)
                .filter(|member| *member > cursor)
                .min();
            let Some(member) = next else { break };
            cursor = member;
            if self.process_memory_group(member)? != Some(group) {
                continue;
            }
            if member == sender {
                kill_sender = true;
                continue;
            }
            self.raise_group_kill(host, member, sender, sender_uid, signal);
        }
        if kill_sender {
            self.raise_group_kill(host, sender, sender, sender_uid, signal);
        }
        Ok(())
    }

    fn raise_group_kill(&mut self, host: &mut dyn HostIO, member: u32, sender: u32, sender_uid: u32, signal: u32) {
        let Some((target, locks)) = self.process_and_advisory_locks(member) else { return };
        if !target.is_live_explicit_tid(target.pid) {
            return;
        }
        target.raise_signal_with_metadata(signal, 0, 0, sender, sender_uid);
        if member == sender {
            // The caller's own entry delivers it after publishing this result.
            return;
        }
        if let Some(tid) = target.pick_thread_for_shared_signal(signal) {
            let _ = crate::signal::deliver_pending_signals_for_tid_with_locks(target, locks, host, tid);
        }
    }

    /// Where the next image of `pid` belongs. A pending spawn child whose
    /// parent is a member inherits the parent's group, exactly as a fork
    /// child followed by an exec would.
    pub fn launch_memory_group(&self, pid: u32) -> Result<LaunchTarget, Errno> {
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        if let Some(hold) = proc.exec_memory_group.as_ref() {
            let group = self.memory_groups_ref().resolve_group(hold.raw_group())?;
            return Ok(LaunchTarget::Requested(group));
        }
        if let Some(group) = self.process_memory_group(pid)? {
            return Ok(LaunchTarget::Inherited(group));
        }
        if proc.spawn_publication_pending && proc.exec_generation == 0 {
            if let Some(group) = self.process_memory_group(proc.ppid).ok().flatten() {
                return Ok(LaunchTarget::Inherited(group));
            }
        }
        Ok(LaunchTarget::None)
    }

    /// Which backend the retained target `token` of `pid` runs on.
    ///
    /// - No target group: ordinary.
    /// - A grouped build in hand: that group, if it is accepting. Whether it
    ///   has room turns out when the program gets its place (`group_place`).
    /// - No grouped build: `ENOEXEC` when the group was requested, and
    ///   ordinary when it was only inherited.
    pub fn exec_target_backend(&self, pid: u32, token: u32) -> Result<Backend, Errno> {
        let target = self.launch_memory_group(pid)?;
        let (group, requested) = match target {
            LaunchTarget::None => return Ok(Backend::Ordinary),
            LaunchTarget::Requested(group) => (group, true),
            LaunchTarget::Inherited(group) => (group, false),
        };
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        let grouped_build = crate::group_layout::Artifact::read(
            crate::exec_target::artifact_bytes(proc, pid, token)?,
        )
        .is_ok();
        if !grouped_build {
            return if requested { Err(Errno::ENOEXEC) } else { Ok(Backend::Ordinary) };
        }
        self.check_group_admits(group, pid)?;
        Ok(Backend::Grouped(group))
    }

    /// Whether `group` takes programs of `pid` at all.
    fn check_group_admits(&self, group: MemoryGroupId, pid: u32) -> Result<(), Errno> {
        let groups = self.memory_groups_ref();
        let snapshot = groups.snapshot(group)?;
        if !snapshot.accepting {
            return Err(Errno::EBUSY);
        }
        // A vfork child still borrows its parent's address space, so no group
        // admits one. Refuse before commit, where the caller can still run.
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        if proc.vfork_child {
            return Err(Errno::EOPNOTSUPP);
        }
        Ok(())
    }

    /// Commit the program `target` of a spawn child.
    pub fn commit_spawn_target(
        &mut self,
        host: &mut dyn HostIO,
        parent: u32,
        child: u32,
        target: u32,
    ) -> Result<(), Errno> {
        self.commit_target(host, child, target, |proc, locks, host| {
            crate::exec_target::commit_spawn(proc, locks, host, parent, child, target)
        })
    }

    /// Commit the first program of a process that the host made.
    pub fn commit_initial_target(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        target: u32,
    ) -> Result<(), Errno> {
        self.commit_target(host, pid, target, |proc, locks, host| {
            crate::exec_target::commit_initial(proc, locks, host, pid, target)
        })
    }

    /// Commit a program in the place of the one that `pid` runs.
    pub fn commit_exec_target(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        tid: u32,
        target: u32,
    ) -> Result<(), Errno> {
        self.commit_target(host, pid, target, |proc, locks, host| {
            crate::exec_target::commit_process(proc, locks, host, pid, tid, target)
        })
    }

    /// The launch decision is made again here, so no host can commit a
    /// program in another place than the kernel chose. A refusal consumes the
    /// target, as a failed commit does.
    fn commit_target(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        target: u32,
        commit: impl FnOnce(
            &mut Process, &mut crate::lock::AdvisoryLockManager, &mut dyn HostIO,
        ) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let outgoing = self.check_commit(pid, target);
        let (proc, locks) = self.process_and_advisory_locks(pid).ok_or(Errno::ESRCH)?;
        let outgoing = match outgoing {
            Ok(outgoing) => outgoing,
            Err(error) => {
                let _ = crate::exec_target::cancel(proc, locks, host, pid, target);
                return Err(error);
            }
        };
        commit(proc, locks, host)?;
        proc.exec_memory_group = None;
        proc.first_limits = [0; 2];
        if let Some(generation) = outgoing {
            // The address space goes with the program that leaves the group.
            // The host gives its pages back once its Workers are gone.
            let mut memory = crate::memory::MemoryManager::new();
            memory.set_data_limit(proc.rlimits[2][0]);
            proc.memory = memory.into();
            self.note_group_completion_exec_retirement(pid, generation);
        }
        self.take_group_place(pid);
        Ok(())
    }

    /// Whether `target` can be committed now. Returns the generation of the
    /// program it replaces if that one runs in a memory group.
    fn check_commit(&self, pid: u32, target: u32) -> Result<Option<u64>, Errno> {
        if let Backend::Grouped(group) = self.exec_target_backend(pid, target)? {
            if !self.has_group_place(pid, target, group) {
                return Err(Errno::EBUSY);
            }
        }
        if self.process_memory_group(pid)?.is_none() {
            return Ok(None);
        }
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        // A mapping of another thread is being made.
        if proc.pending_group_memory_change.is_some() || crate::owned_resource::has_pending_mapping(proc) {
            return Err(Errno::EBUSY);
        }
        Ok(Some(proc.exec_generation))
    }

    /// Bind the SDK-prepared grouped build `image` to the retained target of
    /// `pid`, for the group the launch decision names. A process with no
    /// target group has no use for one.
    pub fn bind_launch_memory_group_image(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        target: u32,
        image: u32,
    ) -> Result<(), Errno> {
        if self.launch_memory_group(pid)? == LaunchTarget::None {
            return Err(Errno::EPERM);
        }
        if self.get(pid).ok_or(Errno::ESRCH)?.group_place.is_some() {
            return Err(Errno::EBUSY);
        }
        if self.process_memory_group(pid)?.is_some() {
            // A member's exec: its calling thread asks.
            let owner = self.get(pid).ok_or(Errno::ESRCH)?.prepared_exec_targets.get(target)?.owner();
            let crate::exec_target::PreparedExecOwner::Process { caller_tid, .. } = owner else {
                return Err(Errno::EINVAL);
            };
            let receipt = self.memory_group_task(pid, caller_tid)?.ok_or(Errno::ESRCH)?;
            self.memory_group_running_admission(receipt)?;
        } else if !matches!(
            self.admit_exec_target(pid, target, wasm_posix_shared::ABI_VERSION)?,
            crate::exec_target::Admission::Program
        ) {
            return Err(Errno::ENOEXEC);
        }
        let (proc, locks) = self.process_and_advisory_locks(pid).ok_or(Errno::ESRCH)?;
        crate::exec_target::bind_memory_group_image(proc, locks, host, pid, target, image)
    }

    /// Whether the computer's GPU device serves the group this process's
    /// image runs in. The device has one backing to address, so it serves
    /// one group; a process in another group, or in none, is refused.
    pub fn process_group_serves_gpu(&self, pid: u32) -> Result<bool, Errno> {
        match self.process_memory_group(pid)? {
            Some(group) => self.memory_groups_ref().serves_gpu(group),
            None => Ok(false),
        }
    }

    /// Whether `pid`, which the host attached a program to, may join `group`:
    /// its exec memory group names it. Every other program is admitted by its
    /// commit.
    pub(crate) fn validate_memory_group_admission(
        &self,
        group: MemoryGroupId,
        pid: u32,
    ) -> Result<(), Errno> {
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        match proc.exec_memory_group.as_ref() {
            Some(hold) if hold.raw_group() == group.as_raw() => Ok(()),
            _ => Err(Errno::EPERM),
        }
    }

    /// Create a group for a root the host is about to launch and make it
    /// that root's exec memory group, with the root's own credentials. The
    /// same operations a guest performs with `CREATE` and `SET_EXEC`. `EAGAIN`
    /// when it must wait for a group that is ending
    /// (`crate::owner_program::group_ended`).
    pub fn launch_create_memory_group(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        mut attributes: MemoryGroupAttributes,
        join_existing: bool,
    ) -> Result<MemoryGroupId, Errno> {
        if join_existing {
            let name = name_bytes(&attributes.name).ok_or(Errno::EINVAL)?;
            if name.is_empty() {
                return Err(Errno::EINVAL);
            }
            if self.joinable_group_named(name).is_some() {
                let name = attributes.name;
                return self.launch_join_memory_group(pid, name_bytes(&name).unwrap_or(&[]));
            }
        }
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        attributes.uid = proc.effective_uid();
        attributes.gid = proc.effective_gid();
        let group = self.create_memory_group(attributes, host)?;
        let hold = self.memory_groups().hold(group)?;
        self.get_mut(pid).ok_or(Errno::ESRCH)?.exec_memory_group = Some(hold);
        Ok(group)
    }

    /// Make the live group called `name` the exec memory group of a root the
    /// host is about to launch, if the root's credentials may join it. The
    /// same checks a guest's `OPEN` and `SET_EXEC` make.
    pub fn launch_join_memory_group(&mut self, pid: u32, name: &[u8]) -> Result<MemoryGroupId, Errno> {
        let group = self.memory_groups().find_by_name(name).ok_or(Errno::ENOENT)?;
        let identity = self.memory_groups().identity(group)?;
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        let granted = identity.rights_for(
            proc.effective_uid(),
            proc.effective_gid(),
            proc.supplementary_groups(),
        );
        if granted & MEMGROUP_RIGHT_JOIN == 0 {
            return Err(Errno::EACCES);
        }
        if !self.memory_groups().snapshot(group)?.accepting {
            return Err(Errno::EBUSY);
        }
        let hold = self.memory_groups().hold(group)?;
        self.get_mut(pid).ok_or(Errno::ESRCH)?.exec_memory_group = Some(hold);
        Ok(group)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::Credentials;
    use crate::grouped_exec::tests::{Fixture, grouped};
    use crate::memory_group::{take_settle_request, GRANULE_BYTES};
    use crate::process::test_host::NoopHost;
    use crate::syscalls::{sys_close, sys_dup, sys_fstat, sys_ioctl_local, sys_lseek, sys_read};
    use core::mem::size_of;

    const ORDINARY: &[u8] = include_bytes!("../../../abi/program-fixtures/v56/echo.wasm");
    const SIZE: u64 = 4 * GRANULE_BYTES;

    fn bytes_of<T: Copy>(value: T) -> alloc::vec::Vec<u8> {
        let mut bytes = alloc::vec![0u8; size_of::<T>()];
        write_record(&mut bytes, value);
        bytes
    }

    fn name_field(name: &[u8]) -> [u8; MEMGROUP_NAME_BYTES] {
        let mut field = [0u8; MEMGROUP_NAME_BYTES];
        field[..name.len()].copy_from_slice(name);
        field
    }

    fn create_request(name: &[u8], mode: u32) -> MemgroupCreate {
        MemgroupCreate {
            memory_bytes: SIZE,
            maximum_processes: 0,
            maximum_tasks: 0,
            flags: 0,
            mode,
            fd_flags: MEMGROUP_CLOEXEC,
            options: 0,
            name: name_field(name),
        }
    }

    fn fixture() -> Fixture {
        let mut f = Fixture::new();
        f.table.memory_groups().configure_computer(64 * GRANULE_BYTES, 4, 0).unwrap();
        let _ = take_settle_request();
        f
    }

    /// A computer with room for programs, and `pid`'s new group in it.
    fn roomy(names: &[&[u8]]) -> (Fixture, alloc::vec::Vec<i32>) {
        let mut f = Fixture::new();
        f.table.memory_groups().configure_computer(4096 * GRANULE_BYTES, 4, 0).unwrap();
        let _ = take_settle_request();
        let pid = f.pid;
        let fds = names.iter().map(|name| {
            let mut wanted = create_request(name, 0o700);
            wanted.memory_bytes = 1024 * GRANULE_BYTES;
            request(&mut f, pid, MEMGROUP_OP_CREATE, wanted).0.unwrap()
        }).collect();
        (f, fds)
    }

    /// Commit `target` in `group`, as a host does. Returns a host that has
    /// the group's memory.
    fn commit_in(f: &mut Fixture, group: MemoryGroupId, target: u32) -> crate::group_test_host::Host {
        let mut host = crate::group_test_host::storage_host();
        let pid = f.pid;
        f.table.reserve_group_place(pid, target, group.as_raw(), 2048, 8, &mut host).unwrap();
        f.table.commit_exec_target(&mut host, pid, pid, target).unwrap();
        host
    }

    fn request<T: Copy>(f: &mut Fixture, pid: u32, op: i32, record: T) -> (Result<i32, Errno>, T) {
        let mut bytes = bytes_of(record);
        let result = f.table.memgroup_request(&mut NoopHost, pid, op, &mut bytes);
        (result, read_record(&bytes).unwrap())
    }

    fn create(f: &mut Fixture, pid: u32, name: &[u8], mode: u32) -> i32 {
        request(f, pid, MEMGROUP_OP_CREATE, create_request(name, mode)).0.unwrap()
    }

    fn open(f: &mut Fixture, pid: u32, name: &[u8], rights: u32) -> Result<i32, Errno> {
        request(f, pid, MEMGROUP_OP_OPEN, MemgroupOpen {
            id: 0,
            rights,
            fd_flags: 0,
            reserved: 0,
            name: name_field(name),
        })
        .0
    }

    fn set_exec(f: &mut Fixture, pid: u32, fd: i32) -> Result<i32, Errno> {
        request(f, pid, MEMGROUP_OP_SET_EXEC, MemgroupSetExec { fd, reserved: 0 }).0
    }

    fn stat(f: &mut Fixture, pid: u32, fd: i32) -> Result<MemgroupStat, Errno> {
        let blank: MemgroupStat = read_record(&alloc::vec![0u8; size_of::<MemgroupStat>()]).unwrap();
        let (result, stat) = request(f, pid, MEMGROUP_OP_STAT, MemgroupStat { fd, ..blank });
        result.map(|_| stat)
    }

    fn settle(f: &mut Fixture) {
        f.table.memory_groups().settle_lifetimes(&mut NoopHost);
    }

    fn user(f: &mut Fixture, uid: u32, gid: u32, supplementary: &[u32]) -> u32 {
        let pid = f.table.create_process().unwrap();
        let mut credentials = Credentials::from_ids(uid, gid);
        credentials.supplementary_groups = supplementary.iter().copied().collect();
        f.table.get_mut(pid).unwrap().install_credentials(credentials);
        pid
    }

    #[test]
    fn create_returns_a_descriptor_and_stat_reports_the_reserved_budget() {
        let mut f = fixture();
        let pid = f.pid;
        let mut record = create_request(b"build", 0o750);
        record.memory_bytes = 3 * GRANULE_BYTES + 1;
        record.maximum_processes = 5;
        let (result, _) = request(&mut f, pid, MEMGROUP_OP_CREATE, record);
        let fd = result.unwrap();
        let stat = stat(&mut f, pid, fd).unwrap();
        assert_eq!(stat.fd, fd);
        assert_eq!(stat.memory_bytes, 4 * GRANULE_BYTES);
        assert_eq!(stat.allocated_bytes, 0);
        assert_eq!((stat.state, stat.rights), (MEMGROUP_STATE_OPEN, MEMGROUP_RIGHTS));
        assert_eq!((stat.uid, stat.gid, stat.mode), (0, 0, 0o750));
        assert_eq!((stat.processes, stat.maximum_processes), (0, 5));
        assert_eq!((stat.tasks, stat.maximum_tasks), (0, 0));
        assert_eq!(name_bytes(&stat.name), Some(&b"build"[..]));
        assert_eq!(f.table.memory_groups().computer().reserved_bytes, 4 * GRANULE_BYTES);
    }

    #[test]
    fn every_op_checks_its_record() {
        let mut f = fixture();
        let pid = f.pid;
        let mut short = alloc::vec![0u8; size_of::<MemgroupCreate>() - 1];
        assert_eq!(f.table.memgroup_request(&mut NoopHost, pid, MEMGROUP_OP_CREATE, &mut short), Err(Errno::EINVAL));
        assert_eq!(f.table.memgroup_request(&mut NoopHost, pid, 99, &mut [0u8; 8]), Err(Errno::EINVAL));
        let mut options = create_request(b"", 0o700);
        options.options = 1 << 3;
        assert_eq!(request(&mut f, pid, MEMGROUP_OP_CREATE, options).0, Err(Errno::EINVAL));
        // Joining an existing group needs a name to find it by.
        let mut unnamed = create_request(b"", 0o700);
        unnamed.options = MEMGROUP_JOIN_EXISTING;
        assert_eq!(request(&mut f, pid, MEMGROUP_OP_CREATE, unnamed).0, Err(Errno::EINVAL));
        let mut flags = create_request(b"", 0o700);
        flags.fd_flags = 1 << 4;
        assert_eq!(request(&mut f, pid, MEMGROUP_OP_CREATE, flags).0, Err(Errno::EINVAL));
        let mut zero = create_request(b"", 0o700);
        zero.memory_bytes = 0;
        assert_eq!(request(&mut f, pid, MEMGROUP_OP_CREATE, zero).0, Err(Errno::EINVAL));
        assert_eq!(open(&mut f, pid, b"missing", MEMGROUP_RIGHT_READ), Err(Errno::ENOENT));
        assert_eq!(open(&mut f, pid, b"missing", 0), Err(Errno::EINVAL));
        assert_eq!(open(&mut f, pid, b"missing", 1 << 5), Err(Errno::EINVAL));
        assert_eq!(set_exec(&mut f, pid, 77), Err(Errno::EBADF));
        // Descriptor 0 is the process's stdin, not a group.
        assert_eq!(set_exec(&mut f, pid, 0), Err(Errno::EINVAL));
        assert_eq!(stat(&mut f, pid, MEMGROUP_NO_FD).err(), Some(Errno::ENOENT));
        assert_eq!(f.table.memory_groups().computer().groups, 0);
    }

    #[test]
    fn open_grants_rights_by_owner_group_and_other_bits() {
        let mut f = fixture();
        let owner = user(&mut f, 1000, 100, &[]);
        let _fd = create(&mut f, owner, b"desktop", 0o750);
        let same_owner = user(&mut f, 1000, 7, &[]);
        let same_group = user(&mut f, 2000, 100, &[]);
        let supplementary = user(&mut f, 2000, 7, &[100]);
        let stranger = user(&mut f, 3000, 8, &[]);
        let root = f.pid;

        assert!(open(&mut f, same_owner, b"desktop", MEMGROUP_RIGHTS).is_ok());
        assert!(open(&mut f, root, b"desktop", MEMGROUP_RIGHTS).is_ok());
        let read_join = MEMGROUP_RIGHT_READ | MEMGROUP_RIGHT_JOIN;
        for pid in [same_group, supplementary] {
            assert!(open(&mut f, pid, b"desktop", read_join).is_ok());
            assert_eq!(open(&mut f, pid, b"desktop", MEMGROUP_RIGHT_ADMIN), Err(Errno::EACCES));
        }
        for rights in [MEMGROUP_RIGHT_READ, MEMGROUP_RIGHT_JOIN, MEMGROUP_RIGHT_ADMIN] {
            assert_eq!(open(&mut f, stranger, b"desktop", rights), Err(Errno::EACCES));
        }

        // The descriptor carries what was granted, not what the mode allows.
        let read_only = open(&mut f, same_owner, b"desktop", MEMGROUP_RIGHT_READ).unwrap();
        assert_eq!(set_exec(&mut f, same_owner, read_only), Err(Errno::EACCES));
        assert_eq!(stat(&mut f, same_owner, read_only).unwrap().rights, MEMGROUP_RIGHT_READ);
        let join_only = open(&mut f, same_owner, b"desktop", MEMGROUP_RIGHT_JOIN).unwrap();
        assert_eq!(stat(&mut f, same_owner, join_only).err(), Some(Errno::EACCES));
        assert_eq!(
            request(&mut f, same_owner, MEMGROUP_OP_KILL, MemgroupKill { fd: join_only, reserved: 0 }).0,
            Err(Errno::EACCES),
        );
        assert_eq!(set_exec(&mut f, same_owner, join_only), Ok(0));
    }

    #[test]
    fn a_group_ends_when_its_last_descriptor_closes() {
        let mut f = fixture();
        let pid = f.pid;
        let fd = create(&mut f, pid, b"temp", 0o700);
        let by_id = stat(&mut f, pid, fd).unwrap().id;
        let (proc, _) = f.table.process_and_advisory_locks(pid).unwrap();
        let copy = sys_dup(proc, fd).unwrap();
        sys_close(proc, &mut NoopHost, fd).unwrap();
        settle(&mut f);
        // The duplicate still holds the group.
        let reopened = open(&mut f, pid, b"temp", MEMGROUP_RIGHT_READ).unwrap();
        let (proc, _) = f.table.process_and_advisory_locks(pid).unwrap();
        for fd in [copy, reopened] {
            sys_close(proc, &mut NoopHost, fd).unwrap();
        }
        assert!(take_settle_request());
        settle(&mut f);
        assert_eq!(open(&mut f, pid, b"temp", MEMGROUP_RIGHT_READ), Err(Errno::ENOENT));
        assert_eq!(f.table.memory_groups().resolve_group(by_id), Err(Errno::ENOENT));
        assert_eq!(f.table.memory_groups().computer().reserved_bytes, 0);
    }

    #[test]
    fn create_can_join_a_live_group_of_the_same_name() {
        let mut f = fixture();
        let owner = user(&mut f, 1000, 100, &[]);
        let peer = user(&mut f, 1001, 100, &[]);
        let stranger = user(&mut f, 1002, 200, &[]);
        let join = |name: &[u8], mode: u32| MemgroupCreate {
            options: MEMGROUP_JOIN_EXISTING,
            memory_bytes: 2 * SIZE,
            ..create_request(name, mode)
        };

        // The first caller creates the group; it gets every right.
        let first = request(&mut f, owner, MEMGROUP_OP_CREATE, join(b"desktop", 0o750)).0.unwrap();
        let created = stat(&mut f, owner, first).unwrap();
        assert_eq!((created.rights, created.memory_bytes), (MEMGROUP_RIGHTS, 2 * SIZE));

        // A second caller joins it. The group's attributes do not change,
        // and the descriptor carries what the mode grants that caller.
        let mut other = join(b"desktop", 0o700);
        other.memory_bytes = SIZE;
        let second = request(&mut f, peer, MEMGROUP_OP_CREATE, other).0.unwrap();
        let joined = stat(&mut f, peer, second).unwrap();
        assert_eq!(joined.id, created.id);
        assert_eq!((joined.memory_bytes, joined.mode), (2 * SIZE, 0o750));
        assert_eq!(joined.rights, MEMGROUP_RIGHT_JOIN | MEMGROUP_RIGHT_READ);
        assert_eq!(f.table.memory_groups().computer().groups, 1);

        // Joining needs the join right, and a name to join by.
        assert_eq!(request(&mut f, stranger, MEMGROUP_OP_CREATE, join(b"desktop", 0o750)).0, Err(Errno::EACCES));
        assert_eq!(request(&mut f, owner, MEMGROUP_OP_CREATE, join(b"", 0o750)).0, Err(Errno::EINVAL));
        // Without the option, an existing name is still an error.
        assert_eq!(
            request(&mut f, owner, MEMGROUP_OP_CREATE, create_request(b"desktop", 0o750)).0,
            Err(Errno::EEXIST),
        );
        let mut unknown = join(b"desktop", 0o750);
        unknown.options |= 1 << 5;
        assert_eq!(request(&mut f, owner, MEMGROUP_OP_CREATE, unknown).0, Err(Errno::EINVAL));
    }

    #[test]
    fn create_reclaims_a_group_that_has_ended_before_using_its_name() {
        let mut f = fixture();
        let pid = f.pid;
        let mut gpu = create_request(b"display", 0o700);
        gpu.flags = MEMGROUP_GPU;
        let (first, _) = request(&mut f, pid, MEMGROUP_OP_CREATE, gpu);
        // A second GPU group is refused while the first is live.
        let mut second = create_request(b"other", 0o700);
        second.flags = MEMGROUP_GPU;
        assert_eq!(request(&mut f, pid, MEMGROUP_OP_CREATE, second).0, Err(Errno::EBUSY));

        // Its last reference closes. No lifetime pass has run yet, but the
        // next create runs one, so the name and the GPU are free at once.
        let (proc, _) = f.table.process_and_advisory_locks(pid).unwrap();
        sys_close(proc, &mut NoopHost, first.unwrap()).unwrap();
        gpu.options = MEMGROUP_JOIN_EXISTING;
        let again = request(&mut f, pid, MEMGROUP_OP_CREATE, gpu).0.unwrap();
        let again = stat(&mut f, pid, again).unwrap();
        // It is a new group: this caller created it, so it has every right.
        assert_eq!(again.rights, MEMGROUP_RIGHTS);
        assert_eq!(again.flags & MEMGROUP_GPU, MEMGROUP_GPU);
        assert_eq!(f.table.memory_groups().computer().groups, 1);
    }

    #[test]
    fn the_gpu_serves_only_the_group_created_with_it() {
        let mut f = fixture();
        let pid = f.pid;
        let plain = create(&mut f, pid, b"build", 0o700);
        let mut gpu = create_request(b"display", 0o700);
        gpu.flags = MEMGROUP_GPU;
        let display = request(&mut f, pid, MEMGROUP_OP_CREATE, gpu).0.unwrap();
        let plain = group_of(&mut f, pid, plain);
        let display = group_of(&mut f, pid, display);
        let groups = f.table.memory_groups();
        assert_eq!(groups.serves_gpu(plain), Ok(false));
        assert_eq!(groups.serves_gpu(display), Ok(true));
        assert_eq!(groups.gpu_group(), Some(display));
        // An image no group admitted is not served.
        assert!(!groups.image_serves_gpu(pid, 0));
        // A process outside every group is not served either.
        assert_eq!(f.table.process_group_serves_gpu(pid), Ok(false));
    }

    #[test]
    fn a_group_descriptor_has_no_file_operations() {
        let mut f = fixture();
        let owner = user(&mut f, 1000, 100, &[]);
        let fd = create(&mut f, owner, b"", 0o710);
        let (proc, _) = f.table.process_and_advisory_locks(owner).unwrap();
        assert_eq!(sys_read(proc, &mut NoopHost, fd, &mut [0u8; 8]), Err(Errno::EINVAL));
        assert_eq!(sys_lseek(proc, &mut NoopHost, fd, 0, 0), Err(Errno::ESPIPE));
        assert_eq!(
            sys_ioctl_local(proc, &mut NoopHost, fd, 0x5401, &mut [0u8; 64], &mut Default::default()),
            Err(Errno::ENOTTY),
        );
        let stat = sys_fstat(proc, &mut NoopHost, fd).unwrap();
        assert_eq!((stat.st_uid, stat.st_gid, stat.st_mode), (1000, 100, 0o710));
        assert!(proc.fd_table.get(fd).unwrap().fd_flags & wasm_posix_shared::fd_flags::FD_CLOEXEC != 0);
    }

    fn group_of(f: &mut Fixture, pid: u32, fd: i32) -> MemoryGroupId {
        let id = stat(f, pid, fd).unwrap().id;
        f.table.memory_groups().resolve_group(id).unwrap()
    }

    fn cancel_target(f: &mut Fixture, pid: u32, token: u32) {
        let (proc, locks) = f.table.process_and_advisory_locks(pid).unwrap();
        crate::exec_target::cancel(proc, locks, &mut NoopHost, pid, token).unwrap();
    }

    #[test]
    fn the_launch_decision_follows_the_exec_group_and_the_build() {
        use crate::exec_target::Admission;
        let mut f = fixture();
        let pid = f.pid;
        assert_eq!(f.table.launch_memory_group(pid), Ok(LaunchTarget::None));
        let fd = create(&mut f, pid, b"g", 0o700);
        let group = group_of(&mut f, pid, fd);

        // No target group: an ordinary program is ordinary, and a bare
        // grouped build is refused as before.
        let ordinary = f.target(ORDINARY);
        assert_eq!(f.table.exec_target_backend(pid, ordinary), Ok(Backend::Ordinary));
        cancel_target(&mut f, pid, ordinary);
        let bare = f.target(&grouped(3));
        assert!(matches!(f.admission(bare), Ok(Admission::Refused(_))));
        cancel_target(&mut f, pid, bare);

        assert_eq!(set_exec(&mut f, pid, fd), Ok(0));
        assert_eq!(f.table.launch_memory_group(pid), Ok(LaunchTarget::Requested(group)));
        // Membership was requested: no grouped build is ENOEXEC.
        let ordinary = f.target(ORDINARY);
        assert!(matches!(f.admission(ordinary), Ok(Admission::Program)));
        assert_eq!(f.table.exec_target_backend(pid, ordinary), Err(Errno::ENOEXEC));
        cancel_target(&mut f, pid, ordinary);
        let build = f.target(&grouped(3));
        assert!(matches!(f.admission(build), Ok(Admission::Program)));
        assert_eq!(f.table.exec_target_backend(pid, build), Ok(Backend::Grouped(group)));

        // A sealed group refuses before commit.
        f.table.memory_groups().seal(group).unwrap();
        assert_eq!(f.table.exec_target_backend(pid, build), Err(Errno::EBUSY));
        cancel_target(&mut f, pid, build);

        assert_eq!(set_exec(&mut f, pid, MEMGROUP_NO_FD), Ok(0));
        assert_eq!(f.table.launch_memory_group(pid), Ok(LaunchTarget::None));
    }

    #[test]
    fn a_full_group_refuses_a_join_with_eagain() {
        let mut f = fixture();
        let pid = f.pid;
        let mut record = create_request(b"small", 0o700);
        record.maximum_processes = 1;
        let fd = request(&mut f, pid, MEMGROUP_OP_CREATE, record).0.unwrap();
        let group = group_of(&mut f, pid, fd);
        let member = f.table.create_process().unwrap();
        f.table.join_memory_group_for_test(group, member);
        f.table.prepare_process_memory_group(group, member).unwrap();
        set_exec(&mut f, pid, fd).unwrap();
        let build = f.target(&grouped(3));
        let mut host = crate::group_test_host::storage_host();
        let place = f.table.reserve_group_place(pid, build, group.as_raw(), 2048, 8, &mut host);
        assert_eq!(place.map(drop), Err(Errno::EAGAIN));
        cancel_target(&mut f, pid, build);
    }

    #[test]
    fn a_committed_exec_applies_and_clears_the_exec_group() {
        let (mut f, fds) = roomy(&[b"g", b"other"]);
        let (pid, fd) = (f.pid, fds[0]);
        let group = group_of(&mut f, pid, fd);
        let other = group_of(&mut f, pid, fds[1]);
        set_exec(&mut f, pid, fd).unwrap();

        // A fork child has the same exec memory group.
        let child = f.table.fork_process_for_caller(pid, pid).unwrap();
        assert_eq!(f.table.launch_memory_group(child), Ok(LaunchTarget::Requested(group)));

        // A refused exec keeps it and leaves the image running.
        let ordinary = f.target(ORDINARY);
        assert_eq!(f.table.commit_exec_target(&mut NoopHost, pid, pid, ordinary), Err(Errno::ENOEXEC));
        assert_eq!(f.table.get(pid).unwrap().exec_generation, 0);
        assert_eq!(f.table.launch_memory_group(pid), Ok(LaunchTarget::Requested(group)));

        // Only that group has a place for the program.
        let build = f.target(&grouped(3));
        let refused = f.table.reserve_group_place(pid, build, other.as_raw(), 2048, 8, &mut NoopHost);
        assert_eq!(refused.err(), Some(Errno::EPERM));

        // A committed exec applies it. Its close-on-exec descriptors are
        // gone, and the committed image itself now holds the group.
        let mut host = commit_in(&mut f, group, build);
        let proc = f.table.get(pid).unwrap();
        assert_eq!(proc.exec_generation, 1);
        assert!(proc.exec_memory_group.is_none());
        assert!(proc.fd_table.get(fd).is_err());
        settle(&mut f);
        assert_eq!(f.table.memory_groups().state(group), Ok(MEMGROUP_STATE_OPEN));
        assert_eq!(f.table.process_memory_group(pid), Ok(Some(group)));
        assert_eq!(f.table.launch_memory_group(pid), Ok(LaunchTarget::Inherited(group)));
        // A member cannot select a different group for its next exec.
        f.table.open_group_place(pid, &mut host).unwrap();
        let reopened = open(&mut f, pid, b"other", MEMGROUP_RIGHT_JOIN).unwrap();
        assert_eq!(set_exec(&mut f, pid, reopened), Err(Errno::EBUSY));
        let own = open(&mut f, pid, b"g", MEMGROUP_RIGHT_JOIN).unwrap();
        assert_eq!(set_exec(&mut f, pid, own), Ok(0));
        assert_eq!(f.table.launch_memory_group(pid), Ok(LaunchTarget::Requested(group)));
    }

    /// A set-user-ID root file holding `bytes`, prepared for exec by `f.pid`
    /// running as an unprivileged user.
    fn set_id_target(f: &mut Fixture, bytes: &[u8]) -> u32 {
        use crate::exec_target::{self, PreparedExecOwner};
        use crate::syscalls::{sys_fchmod, sys_open, sys_write};
        use wasm_posix_shared::flags::{AT_FDCWD, O_CLOEXEC, O_CREAT, O_RDWR, O_TRUNC};
        // On the root filesystem: `/tmp` is mounted `nosuid`.
        const PATH: &[u8] = b"/memgroup-set-id";
        let pid = f.pid;
        let (proc, locks) = f.table.process_and_advisory_locks(pid).unwrap();
        let fd = sys_open(proc, &mut NoopHost, PATH, O_CREAT | O_TRUNC | O_RDWR | O_CLOEXEC, 0o755).unwrap();
        assert_eq!(sys_write(proc, &mut NoopHost, fd, bytes).unwrap(), bytes.len());
        sys_fchmod(proc, &mut NoopHost, fd, 0o4755).unwrap();
        sys_close(proc, &mut NoopHost, fd).unwrap();
        proc.install_credentials(Credentials::from_ids(1000, 1000));
        let generation = proc.exec_generation;
        let owner = PreparedExecOwner::Process { pid, caller_tid: pid, generation };
        let token = exec_target::prepare(proc, locks, &mut NoopHost, owner, AT_FDCWD, PATH, 0).unwrap();
        let mut observed = alloc::vec![0; bytes.len()];
        assert_eq!(exec_target::read(proc, &mut NoopHost, pid, token, 0, &mut observed).unwrap(), bytes.len());
        token
    }

    #[test]
    fn a_grouped_image_ignores_set_id_bits() {
        // Every member of a group can read and write a grouped image's
        // memory, so credentials it gained from a set-user-ID bit would be
        // the whole group's. The bit is honored for an ordinary image and
        // ignored for a grouped one.
        let mut f = fixture();
        let pid = f.pid;
        let ordinary = set_id_target(&mut f, ORDINARY);
        f.table.commit_exec_target(&mut NoopHost, pid, pid, ordinary).unwrap();
        assert_eq!(f.table.get(pid).unwrap().effective_uid(), 0, "an ordinary set-user-ID image gains its owner");

        let (mut f, _) = roomy(&[]);
        let pid = f.pid;
        let build = set_id_target(&mut f, &grouped(3));
        let mut wanted = create_request(b"g", 0o700);
        wanted.memory_bytes = 1024 * GRANULE_BYTES;
        let fd = request(&mut f, pid, MEMGROUP_OP_CREATE, wanted).0.unwrap();
        set_exec(&mut f, pid, fd).unwrap();
        let group = group_of(&mut f, pid, fd);
        commit_in(&mut f, group, build);
        let proc = f.table.get(pid).unwrap();
        assert_eq!(proc.exec_generation, 1);
        assert_eq!(proc.effective_uid(), 1000, "a grouped image keeps the caller's credentials");
    }

    #[test]
    fn a_group_ends_after_its_joined_image_retires() {
        let (mut f, fds) = roomy(&[b"g"]);
        let (pid, fd) = (f.pid, fds[0]);
        let group = group_of(&mut f, pid, fd);
        set_exec(&mut f, pid, fd).unwrap();
        let build = f.target(&grouped(3));
        let mut host = commit_in(&mut f, group, build);
        f.table.open_group_place(pid, &mut host).unwrap();
        f.table.memory_groups().settle_lifetimes(&mut host);
        assert_eq!(f.table.memory_groups().state(group), Ok(MEMGROUP_STATE_OPEN));
        let gone = crate::group_place::Gone::Surely;
        assert_eq!(f.table.release_group_place(pid, 1, gone, &mut host), Ok(true));
        assert!(take_settle_request());
        f.table.memory_groups().settle_lifetimes(&mut host);
        // Nothing held the group but its one member.
        assert_eq!(f.table.memory_groups().snapshot(group), Err(Errno::ENOENT));
        assert_eq!(f.table.memory_groups().computer().reserved_bytes, 0);
    }

    #[test]
    fn create_waits_for_a_group_that_is_ending() {
        let (mut f, _) = roomy(&[]);
        let (pid, other) = (f.pid, f.table.create_process().unwrap());
        let wanted = |name, memory_bytes, flags| {
            let mut wanted = create_request(name, 0o700);
            (wanted.memory_bytes, wanted.flags) = (memory_bytes, flags);
            wanted
        };
        let first = wanted(b"desktop", 2048 * GRANULE_BYTES, MEMGROUP_GPU);
        let fd = request(&mut f, pid, MEMGROUP_OP_CREATE, first).0.unwrap();
        let group = group_of(&mut f, pid, fd);
        set_exec(&mut f, pid, fd).unwrap();
        let build = f.target(&grouped(3));
        let mut host = commit_in(&mut f, group, build);
        f.table.open_group_place(pid, &mut host).unwrap();

        // Its name, the GPU or its memory.
        let claims = [
            (first, Errno::EEXIST),
            (wanted(b"other", 64 * GRANULE_BYTES, MEMGROUP_GPU), Errno::EBUSY),
            (wanted(b"other", 4096 * GRANULE_BYTES, 0), Errno::ENOMEM),
        ];
        for (claim, refusal) in claims {
            assert_eq!(request(&mut f, other, MEMGROUP_OP_CREATE, claim).0, Err(refusal));
        }
        crate::syscalls::sys_exit(f.table.get_mut(pid).unwrap(), &mut NoopHost, 0);
        // So does the first program of a new group.
        let launch = |f: &mut Fixture, pid, host: &mut dyn HostIO, claim: MemgroupCreate| {
            let MemgroupCreate { memory_bytes, maximum_processes, maximum_tasks, flags, mode, name, .. } = claim;
            let attributes =
                MemoryGroupAttributes { memory_bytes, maximum_processes, maximum_tasks, flags, mode, uid: 0, gid: 0, name };
            f.table.launch_create_memory_group(host, pid, attributes, false)
        };
        for (claim, _) in claims {
            assert_eq!(request(&mut f, other, MEMGROUP_OP_CREATE, claim).0, Err(Errno::EAGAIN));
            assert_eq!(launch(&mut f, other, &mut NoopHost, claim), Err(Errno::EAGAIN));
        }
        let larger = wanted(b"other", 8192 * GRANULE_BYTES, 0);
        assert_eq!(request(&mut f, other, MEMGROUP_OP_CREATE, larger).0, Err(Errno::ENOMEM), "no computer has room for it");
        crate::wakeup::take_pushed();
        f.table.release_group_place(pid, 1, crate::group_place::Gone::Surely, &mut host).unwrap();
        assert!(!crate::wakeup::take_pushed().is_empty(), "who waits for the group looks again");
        let mut bytes = bytes_of(first);
        assert!(f.table.memgroup_request(&mut host, other, MEMGROUP_OP_CREATE, &mut bytes).is_ok());
    }

    #[test]
    fn a_spawn_child_of_a_member_inherits_the_group_only_for_a_grouped_build() {
        let mut f = fixture();
        let pid = f.pid;
        let fd = create(&mut f, pid, b"g", 0o700);
        let group = group_of(&mut f, pid, fd);
        f.table.join_memory_group_for_test(group, pid);
        let admission = f.table.prepare_process_memory_group(group, pid).unwrap();
        f.table.memory_groups().start(admission).unwrap();

        let child = f.table.create_process().unwrap();
        {
            let record = f.table.get_mut(child).unwrap();
            record.ppid = pid;
            record.spawn_publication_pending = true;
        }
        assert_eq!(f.table.launch_memory_group(child), Ok(LaunchTarget::Inherited(group)));
        // An ordinary parent's pending child has no target group.
        let orphan = f.table.create_process().unwrap();
        f.table.get_mut(orphan).unwrap().spawn_publication_pending = true;
        assert_eq!(f.table.launch_memory_group(orphan), Ok(LaunchTarget::None));
    }

    #[test]
    fn kill_seals_the_group_and_signals_every_member() {
        use crate::process::ProcessState;
        use wasm_posix_shared::signal::SIGKILL;
        let mut f = fixture();
        let pid = f.pid;
        let fd = create(&mut f, pid, b"g", 0o700);
        let group = group_of(&mut f, pid, fd);
        let mut members = alloc::vec::Vec::new();
        for _ in 0..2 {
            let member = f.table.create_process().unwrap();
            f.table.join_memory_group_for_test(group, member);
            let admission = f.table.prepare_process_memory_group(group, member).unwrap();
            f.table.memory_groups().start(admission).unwrap();
            members.push(member);
        }
        let bystander = f.table.create_process().unwrap();
        assert_eq!(request(&mut f, pid, MEMGROUP_OP_KILL, MemgroupKill { fd, reserved: 0 }).0, Ok(0));
        for member in members {
            let record = f.table.get(member).unwrap();
            assert_eq!((record.state, record.exit_signal), (ProcessState::Exited, SIGKILL));
        }
        assert_eq!(f.table.get(bystander).unwrap().state, ProcessState::Running);
        assert_eq!(f.table.get(pid).unwrap().state, ProcessState::Running);
        assert_eq!(stat(&mut f, pid, fd).unwrap().state, MEMGROUP_STATE_SEALED);
        // A sealed group cannot be selected for an exec.
        assert_eq!(set_exec(&mut f, pid, fd), Err(Errno::EBUSY));
    }

    #[test]
    fn procfs_views_come_from_the_ledger() {
        let mut f = fixture();
        let owner = user(&mut f, 1000, 100, &[]);
        let fd = create(&mut f, owner, b"desktop", 0o700);
        let group = group_of(&mut f, owner, fd);
        let member = f.table.create_process().unwrap();
        f.table.join_memory_group_for_test(group, member);
        f.table.prepare_process_memory_group(group, member).unwrap();
        let text = |buffer: crate::IoBuffer<u8>| alloc::string::String::from_utf8(buffer.to_vec()).unwrap();

        let computer = text(f.table.memory_groups().render_computer().unwrap());
        assert!(computer.contains(&alloc::format!("TotalBytes:\t{}\n", 64 * GRANULE_BYTES)), "{computer}");
        assert!(computer.contains(&alloc::format!("ReservedBytes:\t{SIZE}\n")), "{computer}");
        assert!(computer.contains("Groups:\t1\nMaxGroups:\t4\n"), "{computer}");

        let status = text(f.table.memory_groups().render_status(group, Some(&mut NoopHost)).unwrap());
        for line in [
            alloc::format!("Id:\t{}\n", group.as_raw()),
            "Name:\tdesktop\n".into(),
            "Uid:\t1000\nGid:\t100\nMode:\t0700\n".into(),
            "State:\topen\n".into(),
            alloc::format!("MemoryBytes:\t{SIZE}\n"),
            "Processes:\t1\nMaxProcesses:\t0\n".into(),
        ] {
            assert!(status.contains(&line), "missing {line:?} in {status}");
        }

        let reader = f.table.get(owner).unwrap();
        assert_eq!(text(f.table.render_memory_group_procs(group, reader).unwrap()), alloc::format!("{member}\n"));
        let stranger = user(&mut f, 2000, 7, &[]);
        let reader = f.table.get(stranger).unwrap();
        assert_eq!(f.table.render_memory_group_procs(group, reader).err(), Some(Errno::EACCES));

        let own = text(f.table.render_process_memory_group(f.table.get(member).unwrap()).unwrap());
        assert_eq!(own, alloc::format!("image:\t{} desktop\nexec:\tnone\n", group.as_raw()));
        set_exec(&mut f, owner, fd).unwrap();
        let outside = text(f.table.render_process_memory_group(f.table.get(owner).unwrap()).unwrap());
        assert_eq!(outside, alloc::format!("image:\tnone\nexec:\t{}\n", group.as_raw()));
    }
}
