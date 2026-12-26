//! From a request to the program that will run.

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
            let refusal = match admission {
                Err(Errno::EAGAIN) => return Err(Errno::EAGAIN),
                Err(error) => {
                    let _ = self.release_exec_request_files(host, pid, token);
                    return Err(error);
                }
                Ok((target, Admission::Program)) => return Ok(target),
                Ok((_, Admission::Refused(reasons))) => reasons.join("; "),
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
            return Err(Errno::ENOEXEC);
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
