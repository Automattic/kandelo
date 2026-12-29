//! From a request to the program that will run.

use alloc::{format, string::String};

use wasm_posix_shared::Errno;

use crate::exec_target::{self, Admission, PreparedExecOwner};
use crate::process::HostIO;
use crate::process_table::ProcessTable;

impl ProcessTable {
    /// Find the program request `token` of `pid` asks for, read all of it, and
    /// decide that it can run here; for a script, do so for its interpreter.
    /// Returns the retained target. The request then holds the arguments that
    /// program gets.
    ///
    /// `EAGAIN` means that bytes are still arriving. Nothing is lost: the next
    /// call goes on from there. After any other error the request holds no
    /// file, and may say more in its refusal.
    pub fn resolve_exec_request(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        token: u32,
        expected_abi: u32,
    ) -> Result<u32, Errno> {
        loop {
            let admission = self.find_exec_target(host, pid, token).and_then(|target| {
                Ok((target, self.admit_exec_target(pid, target, expected_abi)?))
            });
            let mut errno = Errno::ENOEXEC;
            let refusal = match admission {
                Err(Errno::EAGAIN) => return Err(Errno::EAGAIN),
                Err(error) => {
                    let _ = self.release_exec_request_files(host, pid, token);
                    return Err(error);
                }
                Ok((target, Admission::Program)) => {
                    if let Err(error) = self.check_startup_budget(pid, token, target) {
                        let _ = self.release_exec_request_files(host, pid, token);
                        return Err(error);
                    }
                    return Ok(target);
                }
                Ok((target, Admission::Refused(reasons))) => {
                    match self.refusal_for_person(pid, token, target, expected_abi) {
                        Some(refusal) => {
                            self.tell_person(host, pid, &refusal);
                            // As for an image that was built for another version:
                            // the host can then say more than that a start failed.
                            if self.get_mut(pid).ok_or(Errno::ESRCH)?.exec_requests.get_mut(token)?.for_host {
                                errno = Errno::EPROTO;
                            }
                            refusal
                        }
                        None if self.needs_a_memory_group(pid, target) => {
                            "it is built for a memory group, and it was given none".into()
                        }
                        None => reasons.join("; "),
                    }
                }
                Ok((_, Admission::Script(script))) => {
                    // The script's own set-ID bits are never applied: its file
                    // is given up before the interpreter's is looked up.
                    self.release_exec_request_files(host, pid, token)?;
                    let proc = self.get_mut(pid).ok_or(Errno::ESRCH)?;
                    let pointer_width = proc.pointer_width;
                    let request = proc.exec_requests.get_mut(token)?;
                    if !request.interpreter {
                        request.follow(&script, pointer_width)?;
                        continue;
                    }
                    "the script's interpreter is itself a script".into()
                }
            };
            let _ = self.release_exec_request_files(host, pid, token);
            let proc = self.get_mut(pid).ok_or(Errno::ESRCH)?;
            proc.exec_requests.get_mut(token)?.refusal = refusal;
            return Err(errno);
        }
    }

    /// See [`super::ExecRequest::check_budget`], for program `target`.
    fn check_startup_budget(&self, pid: u32, token: u32, target: u32) -> Result<(), Errno> {
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        let width = wasm_artifact::detect_pointer_width(exec_target::artifact_bytes(proc, pid, target)?);
        proc.exec_requests.get(token)?.check_budget(width)
    }

    /// Whether program `target` can only run in a memory group, and `pid` has none.
    fn needs_a_memory_group(&self, pid: u32, target: u32) -> bool {
        self.launch_memory_group(pid) == Ok(crate::memgroup::LaunchTarget::None)
            && self.get(pid).and_then(|proc| exec_target::artifact_bytes(proc, pid, target).ok())
                .is_some_and(|bytes| crate::group_layout::Artifact::read(bytes).is_ok())
    }

    /// What a person should know about a program that was built for another
    /// version of Kandelo, or asks for what this one cannot give, or `None`
    /// for any other.
    fn refusal_for_person(&self, pid: u32, token: u32, target: u32, expected_abi: u32) -> Option<String> {
        let proc = self.get(pid)?;
        let bytes = exec_target::artifact_bytes(proc, pid, target).ok()?;
        let why = if let Some(built_for) = wasm_artifact::read_abi_version(bytes)
            && i64::from(built_for) != i64::from(expected_abi)
        {
            format!(
                "was built for another version of Kandelo (program ABI {built_for}, this one has \
                 {expected_abi}). Build it again, or install a current copy."
            )
        } else if exec_target::program_contract().is_some_and(|contract| {
            wasm_artifact::read_custom_section(bytes, wasm_artifact::ABI_CONTRACT_SECTION)
                .is_some_and(|stamp| stamp != &contract[..])
        }) {
            wasm_artifact::policy::OTHER_CONTRACT.into()
        } else {
            wasm_artifact::host_imports::refusal(&wasm_artifact::read_artifact_facts(bytes).ok()?)?
        };
        // The name of a file, or of an import, may hold what a terminal takes
        // for a command.
        let name = String::from_utf8_lossy(&proc.exec_requests.get(token).ok()?.name);
        Some(format!("{name} {why}").replace(char::is_control, "?"))
    }

    /// Write `text` to the kernel log and to the terminal of `pid`.
    ///
    /// WHY the kernel writes to a terminal: `ENOEXEC` is all that a program
    /// learns, and shells make "Exec format error" of it, or run the file as a
    /// script. The BSDs' kernels tell the person the same way (`uprintf`).
    fn tell_person(&self, host: &mut dyn HostIO, pid: u32, text: &str) {
        crate::kmsg::klog(host, crate::kmsg::KlogSite::ProgramOfOtherVersion, format_args!("pid {pid}: {text}"));
        let terminal = self.get(pid).and_then(crate::syscalls::terminal_of);
        if let Some(pty) = terminal.and_then(crate::pty::get_pty)
            && pty.master_refs != 0
        {
            pty.tell_person(&format!("Kandelo: {text}"));
        }
    }

    /// Retain and read all of the file at `path`, a possible memory-group
    /// build of the program the request found. `EAGAIN` is as for
    /// [`Self::resolve_exec_request`]. The caller cancels the returned target.
    pub fn resolve_exec_image(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        token: u32,
        path: &[u8],
    ) -> Result<u32, Errno> {
        let (proc, locks) = self.process_and_advisory_locks(pid).ok_or(Errno::ESRCH)?;
        let request = proc.exec_requests.get(token)?;
        // Bytes that the host has are no installed file, and only such a file
        // can have an image beside it.
        if let Some(target) = request.target && proc.prepared_exec_targets.get(target)?.stat().st_ino == 0 {
            return Err(Errno::ENOENT);
        }
        let image = match request.image {
            Some(image) => image,
            None => {
                let owner = request.owner;
                let at = wasm_posix_shared::flags::AT_FDCWD;
                let image = exec_target::prepare(proc, locks, host, owner, at, path, 0)?;
                proc.exec_requests.get_mut(token)?.image = Some(image);
                image
            }
        };
        let result = exec_target::observe(proc, host, pid, image);
        if result == Err(Errno::EAGAIN) {
            return Err(Errno::EAGAIN);
        }
        proc.exec_requests.get_mut(token)?.image = None;
        if let Err(error) = result {
            let _ = exec_target::cancel(proc, locks, host, pid, image);
            return Err(error);
        }
        Ok(image)
    }

    /// Say why the program of request `token` cannot run.
    pub fn explain_refusal(&mut self, pid: u32, token: u32, why: &str) {
        if let Some(request) = self.get_mut(pid).and_then(|proc| proc.exec_requests.get_mut(token).ok()) {
            request.refusal = why.into();
        }
    }

    /// End a request that starts no program.
    pub fn end_exec_request(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        token: u32,
    ) -> Result<(), Errno> {
        let proc = self.get(pid).ok_or(Errno::ESRCH)?;
        proc.exec_requests.get(token)?;
        let released = self.release_exec_request_files(host, pid, token);
        if let Some(proc) = self.get_mut(pid) {
            proc.exec_requests.entries.remove(&token);
        }
        released
    }

    /// Ask for the program of a new `posix_spawn` child. Returns the request.
    pub fn request_spawn_program(
        &mut self,
        parent_pid: u32,
        child_pid: u32,
        path: &[u8],
    ) -> Result<u32, Errno> {
        let child = self.get_mut(child_pid).ok_or(Errno::ESRCH)?;
        let launch = child.exec_generation;
        let owner = PreparedExecOwner::Spawn { parent_pid, child_pid, launch };
        let request = super::ExecRequest::first_program(child, owner, path)?;
        Ok(child.exec_requests.insert(request))
    }

    /// Ask for the first program of `pid`, which the host starts: the file
    /// `path`, or the bytes behind its `image` under that name. The program gets
    /// the arguments and environment the process has. Returns the request.
    pub fn request_owner_program(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        path: &[u8],
        image: Option<i64>,
    ) -> Result<u32, Errno> {
        let Some((proc, locks)) = self.process_and_advisory_locks(pid) else {
            if let Some(handle) = image { let _ = host.host_close(handle); }
            return Err(Errno::ESRCH);
        };
        let owner = super::process_owner(proc, pid);
        let target = match image {
            Some(handle) => Some(exec_target::prepare_host_image(proc, locks, host, owner, handle, path)?),
            None => None,
        };
        // Without one, a target ends with its process.
        let mut request = super::ExecRequest::first_program(proc, owner, path)?.for_host();
        request.target = target;
        Ok(proc.exec_requests.insert(request))
    }

    fn find_exec_target(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        token: u32,
    ) -> Result<u32, Errno> {
        let request = self.get(pid).ok_or(Errno::ESRCH)?.exec_requests.get(token)?;
        let (owner, found) = (request.owner, request.target);
        let asker_lives = match owner {
            PreparedExecOwner::Process { caller_tid, .. } => {
                self.get(pid).is_some_and(|proc| proc.is_live_explicit_tid(caller_tid))
            }
            PreparedExecOwner::Spawn { parent_pid, .. } => {
                self.get(parent_pid).is_some()
                    && self.get(pid).is_some_and(|child| child.ppid == parent_pid)
            }
        };
        if !asker_lives {
            return Err(Errno::ESRCH);
        }
        let (proc, locks) = self.process_and_advisory_locks(pid).ok_or(Errno::ESRCH)?;
        let target = match found {
            Some(target) => target,
            None => {
                let request = proc.exec_requests.get(token)?;
                let (dirfd, path, flags) = (request.dirfd, request.path.clone(), request.flags);
                let target = exec_target::prepare(proc, locks, host, owner, dirfd, &path, flags)?;
                proc.exec_requests.get_mut(token)?.target = Some(target);
                target
            }
        };
        exec_target::observe(proc, host, pid, target)?;
        Ok(target)
    }

    fn release_exec_request_files(
        &mut self,
        host: &mut dyn HostIO,
        pid: u32,
        token: u32,
    ) -> Result<(), Errno> {
        let (proc, locks) = self.process_and_advisory_locks(pid).ok_or(Errno::ESRCH)?;
        let request = proc.exec_requests.get_mut(token)?;
        let (target, image) = (request.target.take(), request.image.take());
        let mut released = Ok(());
        for file in [target, image].into_iter().flatten() {
            released = released.and(exec_target::cancel(proc, locks, host, pid, file));
        }
        released
    }
}

#[cfg(test)]
mod tests;
