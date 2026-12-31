//! Executable-target admission follows the current kernel-owned image group.
//! Where an admitted program gets its pages is in `group_place`.
use crate::{
    exec_target::{self, Admission, PreparedExecOwner},
    process_table::ProcessTable,
};
use wasm_posix_shared::Errno;

impl ProcessTable {
    pub fn admit_exec_target(
        &self,
        owner_pid: u32,
        token: u32,
        expected_abi: u32,
    ) -> Result<Admission, Errno> {
        let proc = self.get(owner_pid).ok_or(Errno::ESRCH)?;
        if self.process_memory_group(owner_pid)?.is_none() {
            return match self.launch_memory_group(owner_pid)? {
                crate::memgroup::LaunchTarget::None => {
                    exec_target::admit(proc, owner_pid, token, expected_abi)
                }
                // The image may start in a group. An ordinary program is
                // judged as ordinary; only a program ordinary rules refuse is
                // judged as a grouped build. Which of the two runs is the
                // launch decision's, at commit.
                crate::memgroup::LaunchTarget::Requested(_)
                | crate::memgroup::LaunchTarget::Inherited(_) => {
                    match exec_target::admit(proc, owner_pid, token, expected_abi)? {
                        Admission::Refused(_) => {
                            exec_target::admit_grouped(proc, owner_pid, token, expected_abi)
                        }
                        admission => Ok(admission),
                    }
                }
            };
        }
        match proc.prepared_exec_targets.get(token)?.owner() {
            PreparedExecOwner::Process { caller_tid, .. } => {
                self.validate_task(owner_pid, caller_tid)?;
                proc.prepared_exec_targets
                    .get(token)?
                    .owner()
                    .validate_process(owner_pid, caller_tid, proc.exec_generation)?;
            }
            PreparedExecOwner::Spawn { parent_pid, .. } => {
                if self.get(parent_pid).is_none() || proc.ppid != parent_pid {
                    return Err(Errno::ESRCH);
                }
                proc.prepared_exec_targets
                    .get(token)?
                    .owner()
                    .validate_spawn(parent_pid, owner_pid, proc.exec_generation)?;
            }
        }
        // A member's target is judged as an ordinary program first: a program
        // with no grouped build runs ordinary, outside the group. Only a
        // program ordinary rules refuse is judged as a grouped build. Which
        // of the two runs is the launch decision's, at commit.
        match exec_target::admit(proc, owner_pid, token, expected_abi)? {
            Admission::Refused(_) => exec_target::admit_grouped(proc, owner_pid, token, expected_abi),
            admission => Ok(admission),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{memory_group::MemoryGroupLimits, process::test_host::NoopHost, syscalls::*};
    use alloc::{format, vec, vec::Vec};
    use wasm_posix_shared::{ABI_VERSION, flags::*};

    pub(crate) struct Fixture {
        pub(crate) table: ProcessTable,
        pub(crate) pid: u32,
        enabled: (bool, bool),
    }
    impl Fixture {
        pub(crate) fn new() -> Self {
            let enabled = (
                crate::rootfs::set_enabled(true),
                crate::tmpfs::set_enabled(true),
            );
            crate::rootfs::reset();
            let _ = crate::tmpfs::unlink(b"/tmp/grouped-exec-admission");
            crate::rootfs::mkdir(b"/tmp", 0o1777, 0, 0).unwrap();
            let mut table = ProcessTable::new();
            let pid = table.create_process().unwrap();
            Self {
                table,
                pid,
                enabled,
            }
        }
        pub(crate) fn group(&mut self) {
            self.table.memory_groups().configure(2048, 1).unwrap();
            let group = self
                .table
                .memory_groups()
                .create(MemoryGroupLimits {
                    maximum_pages: 2048,
                    maximum_processes: 2,
                    maximum_tasks: 8,
                })
                .unwrap();
            self.table.join_memory_group_for_test(group, self.pid);
            let receipt = self
                .table
                .prepare_process_memory_group(group, self.pid)
                .unwrap();
            self.table.memory_groups().start(receipt).unwrap();
        }
        pub(crate) fn target(&mut self, bytes: &[u8]) -> u32 {
            self.target_for(bytes, self.pid)
        }
        pub(crate) fn target_for(&mut self, bytes: &[u8], caller_tid: u32) -> u32 {
            let generation = self.table.get(self.pid).unwrap().exec_generation;
            self.target_owned(bytes, PreparedExecOwner::Process { pid: self.pid, caller_tid, generation })
        }
        fn target_owned(&mut self, bytes: &[u8], owner: PreparedExecOwner) -> u32 {
            let pid = self.pid;
            let (proc, locks) = self.table.process_and_advisory_locks(pid).unwrap();
            let fd = sys_open(
                proc,
                &mut NoopHost,
                b"/tmp/grouped-exec-admission",
                O_CREAT | O_TRUNC | O_RDWR | O_CLOEXEC,
                0o755,
            )
            .unwrap();
            assert_eq!(
                sys_write(proc, &mut NoopHost, fd, bytes).unwrap(),
                bytes.len()
            );
            let token = exec_target::prepare(
                proc,
                locks,
                &mut NoopHost,
                owner,
                AT_FDCWD,
                b"/tmp/grouped-exec-admission",
                0,
            )
            .unwrap();
            let mut observed = vec![0; bytes.len()];
            let count =
                exec_target::read(proc, &mut NoopHost, pid, token, 0, &mut observed).unwrap();
            assert_eq!(count, bytes.len());
            assert_eq!(observed, bytes);
            sys_close(proc, &mut NoopHost, fd).unwrap();
            token
        }
        pub(crate) fn admission(&self, token: u32) -> Result<Admission, Errno> {
            self.table.admit_exec_target(self.pid, token, ABI_VERSION)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some((proc, locks)) = self.table.process_and_advisory_locks(self.pid) {
                exec_target::drain_prepared_exec_targets(proc, locks, &mut NoopHost);
            }
            crate::rootfs::reset();
            crate::rootfs::set_enabled(self.enabled.0);
            crate::tmpfs::set_enabled(self.enabled.1);
        }
    }
    pub(crate) fn grouped(version: u32) -> Vec<u8> {
        let mut bytes = wat::parse_str(format!(
            r#"(module
            (import "kandelo.memory-group.v3" "memory" (memory 1 65536 shared))
            (import "kandelo.memory-group-growth.v1" "__kandelo_memory_group_grow_v1" (func (param i32)(result i32)))
            (import "kandelo.memory-group-cow.v1" "__kandelo_memory_group_break_cow_v1" (func (param i32)(result i32)))
            (func(export "__abi_version")(result i32)i32.const {ABI_VERSION})
            (global(export "__vm_root")(mut i32)(i32.const 0))
            (global(export "__vm_scratch")(mut i32)(i32.const 0))
            (global(export "__vm_replica")(mut i32)(i32.const 0))
            (func(export "__vm_checkpoint")(param i32 i32))
            (func(export "__vm_worker_wait32")(param i32 i32 i64 i32 i32)(result i32)i32.const 0)
            (func(export "__vm_initialize")(param i32))
            (func(export "__vm_host_span")(param i32 i32 i32 i32)(result i32)i32.const 0))"#
        ))
        .unwrap();
        let data = format!(
            r#"{{"version":{version},"layout":3,"threadAttach":2,"cooperativeStop":3,"executionBarrier":2,"orderedWaitQueue":2,"kernelGrowth":1,"kernelCopyOnWrite":1,"initialPages":149,"maximumPages":65536,"accessProfile":"outlined","sourceSha256":"{}","helpersSha256":"{}"}}"#,
            "0".repeat(64),
            "a".repeat(64)
        );
        let name = wasm_posix_shared::program_extensions::memory_group_v3::SECTION;
        fn leb(mut n: usize, out: &mut Vec<u8>) {
            loop {
                let b = (n & 127) as u8;
                n >>= 7;
                out.push(b | if n > 0 { 128 } else { 0 });
                if n == 0 {
                    break;
                }
            }
        }
        let mut section = Vec::new();
        leb(name.len(), &mut section);
        section.extend_from_slice(name.as_bytes());
        section.extend_from_slice(data.as_bytes());
        bytes.push(0);
        leb(section.len(), &mut bytes);
        bytes.extend(section);
        bytes
    }
    #[test]
    fn admission_judges_the_fork_artifact_contract() {
        let mut f = Fixture::new();
        // Complete fork-instrumented programs are admitted, whether they carry
        // their resume code or have it generated on demand.
        for program in [
            &include_bytes!("../../../abi/program-fixtures/v56/echo.wasm")[..],
            include_bytes!("../../../abi/program-fixtures/v56/environment-lifecycle.wasm"),
        ] {
            let token = f.target(program);
            assert!(matches!(f.admission(token), Ok(Admission::Program)));
        }
        // A program that imports kernel.kernel_fork without instrumentation
        // is refused here, before the host compiles it.
        let token = f.target(include_bytes!("../../../abi/program-fixtures/v56/raw-fork.wasm"));
        let Ok(Admission::Refused(failures)) = f.admission(token) else {
            panic!("an uninstrumented fork caller was admitted");
        };
        assert!(failures.iter().any(|failure| failure.starts_with(
            "missing required kandelo.wpk_fork.capabilities capability"
        )), "{failures:?}");
    }

    #[test]
    fn only_current_group_members_admit_a_grouped_retained_executable() {
        let mut f = Fixture::new();
        let token = f.target(&grouped(3));
        assert!(matches!(f.admission(token), Ok(Admission::Refused(_))));
        f.group();
        assert!(matches!(f.admission(token), Ok(Admission::Program)));
        assert_eq!(f.table.exec_generation(f.pid), Ok(0));
        assert!(f.table.get(f.pid).unwrap().exe.is_none());
        // An old image's admission cannot enable an unrelated successor.
        f.table.get_mut(f.pid).unwrap().exec_generation = 1;
        let token = f.target(&grouped(3));
        assert!(matches!(f.admission(token), Ok(Admission::Refused(_))));
    }
    #[test]
    fn grouped_preflight_refuses_an_incompatible_grouped_build_without_committing() {
        let mut f = Fixture::new();
        f.group();
        // A grouped build whose layout this kernel does not speak is a bad
        // artifact. It is refused; it never falls back to an ordinary run.
        let token = f.target(&grouped(4));
        assert!(matches!(f.admission(token), Ok(Admission::Refused(_))));
        assert_eq!(f.table.exec_generation(f.pid), Ok(0));
        assert!(f.table.get(f.pid).unwrap().exe.is_none());
    }
    #[test]
    fn a_member_execs_a_program_with_no_grouped_build_as_an_ordinary_image() {
        use crate::memgroup::Backend;
        let mut f = Fixture::new();
        f.group();
        let group = f.table.process_memory_group(f.pid).unwrap().unwrap();
        let ordinary = include_bytes!("../../../abi/program-fixtures/v56/echo.wasm");
        let token = f.target(ordinary);
        // The program is judged as an ordinary program, and the launch
        // decision says the group does not continue through it.
        assert!(matches!(f.admission(token), Ok(Admission::Program)));
        assert_eq!(f.table.exec_target_backend(f.pid, token), Ok(Backend::Ordinary));
        let before = f.table.memory_groups().snapshot(group).unwrap();
        f.table.commit_exec_target(&mut NoopHost, f.pid, f.pid, token).unwrap();
        // Same process, next generation, no longer a member.
        assert_eq!(f.table.exec_generation(f.pid), Ok(1));
        assert_eq!(f.table.process_memory_group(f.pid), Ok(None));
        assert!(f.table.get(f.pid).unwrap().grouped_artifact.is_none());
        assert!(f.table.get(f.pid).unwrap().exe.is_some());
        // The superseded grouped image stays charged until its Workers are
        // proven stopped and the host retires it; commit proves neither.
        let after = f.table.memory_groups().snapshot(group).unwrap();
        assert_eq!((after.processes, after.tasks, after.images), (before.processes, before.tasks, before.images));
        // Its children are ordinary: a later exec has no target group.
        let later = f.target(ordinary);
        assert_eq!(f.table.exec_target_backend(f.pid, later), Ok(Backend::Ordinary));
        assert_eq!(f.table.launch_memory_group(f.pid), Ok(crate::memgroup::LaunchTarget::None));
    }
    #[test]
    fn a_member_that_asked_for_its_own_group_is_refused_a_program_with_no_grouped_build() {
        let mut f = Fixture::new();
        f.group();
        let group = f.table.process_memory_group(f.pid).unwrap().unwrap();
        // The request makes membership a requirement, as it is for a join.
        let hold = f.table.memory_groups().hold(group).unwrap();
        f.table.get_mut(f.pid).unwrap().exec_memory_group = Some(hold);
        let token = f.target(include_bytes!("../../../abi/program-fixtures/v56/echo.wasm"));
        assert_eq!(f.table.commit_exec_target(&mut NoopHost, f.pid, f.pid, token), Err(Errno::ENOEXEC));
        assert_eq!(f.table.exec_generation(f.pid), Ok(0));
        assert_eq!(f.table.process_memory_group(f.pid), Ok(Some(group)));
    }
    #[test]
    fn current_membership_cannot_admit_an_old_generations_retained_target() {
        let mut f = Fixture::new();
        f.group();
        let group = f.table.process_memory_group(f.pid).unwrap().unwrap();
        let token = f.target(&grouped(3));
        f.table.get_mut(f.pid).unwrap().exec_generation = 1;
        let pid = f.pid;
        f.table.join_memory_group_for_test(group, pid);
        f.table.prepare_process_memory_group(group, pid).unwrap();
        assert!(matches!(f.admission(token), Err(Errno::EINVAL)));
        assert!(
            f.table
                .get(f.pid)
                .unwrap()
                .prepared_exec_targets
                .get(token)
                .is_ok()
        );
        assert!(f.table.get(f.pid).unwrap().exe.is_none());
    }

    #[test]
    fn ordinary_control_and_grouped_shebang_resolution_stay_separate() {
        let mut f = Fixture::new();
        let token = f.target(include_bytes!(
            "../../../abi/program-fixtures/v56/echo.wasm"
        ));
        assert!(matches!(f.admission(token), Ok(Admission::Program)));
        f.group();
        let token = f.target(b"#!/bin/grouped-shell -e\n");
        assert!(matches!(f.admission(token), Ok(Admission::Script(_))));
        assert_eq!(f.table.exec_generation(f.pid), Ok(0));
    }
}
