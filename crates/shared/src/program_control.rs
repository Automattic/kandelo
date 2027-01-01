//! What the kernel and a host tell each other about the programs of a
//! computer and their memories.
//!
//! The host reports facts: what it saw, never what should follow. The kernel
//! answers with effects: what only the host can do, in the order to do it.
//! `docs/plans/2026-12-24-rust-program-control-design.md` has the design; the
//! rules are in `runtime_core::program_control`.
//!
//! A program is named by a number the host chooses and never reuses, because
//! exec gives a process a new image under the same pid. The kernel names the
//! ones it starts itself, from [`KERNEL_PROGRAMS`] on. A Worker is named by
//! its program and the task that runs on it: the pid for the main one. A
//! memory has a number of its own, in `program`, from the same row.

use crate::Errno;

/// The first number the kernel gives a program. A host's own stay below, and
/// both fit the integers a JavaScript number can hold.
pub const KERNEL_PROGRAMS: u64 = 1 << 40;

/// A fact or an effect on the wire: little-endian words.
pub const RECORD_BYTES: usize = 32;
/// Where each field of a [`Record`] is on the wire.
pub const RECORD_FIELDS: &[(&str, usize)] = &[
    ("kind", 0),
    ("task", 4),
    ("program", 8),
    ("a", 16),
    ("b", 20),
    ("c", 24),
];
const RESERVED: usize = 28;

/// The wire form both directions share. `a`, `b` and `c` mean what the
/// constant for `kind` says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Record {
    pub kind: u32,
    pub task: u32,
    pub program: u64,
    pub a: u32,
    pub b: u32,
    pub c: u32,
}

impl Record {
    pub fn encode(&self, out: &mut [u8]) -> Result<(), Errno> {
        if out.len() != RECORD_BYTES {
            return Err(Errno::EINVAL);
        }
        out[0..4].copy_from_slice(&self.kind.to_le_bytes());
        out[4..8].copy_from_slice(&self.task.to_le_bytes());
        out[8..16].copy_from_slice(&self.program.to_le_bytes());
        out[16..20].copy_from_slice(&self.a.to_le_bytes());
        out[20..24].copy_from_slice(&self.b.to_le_bytes());
        out[24..28].copy_from_slice(&self.c.to_le_bytes());
        out[RESERVED..].fill(0);
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() != RECORD_BYTES {
            return Err(Errno::EINVAL);
        }
        let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        if word(RESERVED) != 0 {
            return Err(Errno::EINVAL);
        }
        Ok(Self {
            kind: word(0),
            task: word(4),
            program: word(8) as u64 | (word(12) as u64) << 32,
            a: word(16),
            b: word(20),
            c: word(24),
        })
    }
}

/// Facts, host to kernel.
pub mod fact {
    /// A program ended, or must: `task` is its pid, `a` a [`super::reason`],
    /// `b` its exit status as a shell reports it, for `ABANDONED` a
    /// [`super::detach`]. For `FAILED`, `c` is the `HostProcessFailure` with
    /// the `WasmIndirectCallTrap`, if any, in bits 8 to 15.
    pub const ENDED: u32 = 1;
    /// One Worker the program of `ENDED` or `LIVE` has. It
    /// follows that fact in the same report. `a` is a [`super::fence`].
    pub const WORKER: u32 = 2;
    /// The Worker had not begun to run the program and now never will.
    pub const STARTUP_CANCELED: u32 = 3;
    /// `WAKE` was done. `a` is the number it carried.
    pub const WOKEN: u32 = 4;
    /// What is known of the Worker's fence changed: `a` is a
    /// [`super::fence`].
    pub const FENCE: u32 = 5;
    /// The Worker of `END_WORKER` was ended. `a` is 1 if the engine says that
    /// its thread has ended, which is as good as a fence.
    pub const WORKER_GONE: u32 = 6;
    /// `DETACH` was done: `a` is a [`super::detached`].
    pub const DETACHED: u32 = 7;
    /// `RELEASE_VIEWS` was done. `a` is 1 if nothing outside the program's
    /// Workers can still reach its memory.
    pub const VIEWS_RELEASED: u32 = 8;
    /// The timer of `SET_TIMER` ran out. `a` is the number it carried.
    pub const TIMER: u32 = 9;
    /// The computer is shutting down. No program can start any more.
    pub const SHUTDOWN: u32 = 10;
    /// A program that is alive at `SHUTDOWN`. It follows in the same report.
    pub const LIVE: u32 = 11;
    /// The image that replaces this one took over its pid.
    pub const SUCCEEDED: u32 = 12;
    /// What the computer has for programs: at most `a` memories with `b` pages
    /// together. It comes before any `MEMORY_WANTED`.
    pub const MEMORY_LIMITS: u32 = 13;
    /// The host wants to make a memory of `a` pages. All memories in use have
    /// `b` pages now. The answer, now or later, is `MAKE_MEMORY` or
    /// `REFUSE_MEMORY`.
    pub const MEMORY_WANTED: u32 = 14;
    /// `MAKE_MEMORY` was done. The memory has `a` pages.
    pub const MEMORY_MADE: u32 = 15;
    /// The engine had no room for the memory of `MAKE_MEMORY`.
    pub const MEMORY_REFUSED: u32 = 16;
    /// The memory is not wanted any more, or could not be made for a reason
    /// that has nothing to do with room.
    pub const MEMORY_UNWANTED: u32 = 17;
    /// No program uses the memory any more. It had `a` pages. `b` is 1 if
    /// they are free already; otherwise `MEMORY_COLLECTED` follows, if the
    /// host can tell.
    pub const MEMORY_ENDED: u32 = 18;
    pub const MEMORY_COLLECTED: u32 = 19;
    /// The bytes of `AWAIT_CONTENT` may be here. `a` is 1 if they were on
    /// their way, 0 if the host only waited a moment. `b` is the errno, if
    /// they will not come.
    pub const CONTENT: u32 = 20;
    /// `TRY_IMAGE` was done. `a` is the errno, if it failed. That there is no
    /// such build is no failure.
    pub const IMAGE_TRIED: u32 = 21;
    /// `PREPARE` or `FORK` was done. `a` is the errno, if it failed.
    pub const PREPARED: u32 = 22;
    /// The child of a `vfork` uses its parent's memory no more, because it
    /// ended or execed: `a` is 1. It is 0 if that cannot be told, and never
    /// will be.
    pub const RETURNED: u32 = 23;
    /// `RELEASE_MEMORY` was done. If that ended the memory, `MEMORY_ENDED`
    /// came before.
    pub const MEMORY_RELEASED: u32 = 24;
}

/// Effects, kernel to host.
pub mod effect {
    /// Record that the program died of what `c` says, as in `ENDED`.
    pub const RECORD_FAILURE: u32 = 1;
    /// Tell the embedder that process `task` ended with status `b`.
    pub const PUBLISH_EXIT: u32 = 2;
    /// Stop the Worker from starting the program, if it has not begun.
    pub const CANCEL_STARTUP: u32 = 3;
    /// Get the program's threads out of the guest. Program 0 means every
    /// program of the computer. Answer with `WOKEN`.
    pub const WAKE: u32 = 4;
    /// Report `TIMER` after `b` milliseconds. It replaces the program's
    /// timer.
    pub const SET_TIMER: u32 = 5;
    pub const CLEAR_TIMER: u32 = 6;
    /// End the Worker and answer with `WORKER_GONE`.
    pub const END_WORKER: u32 = 7;
    /// Take the program's image from the kernel's process `task`. `a` is a
    /// [`super::detach`]. Answer with `DETACHED`.
    pub const DETACH: u32 = 8;
    /// Drop what refers to the program's memory outside its Workers. Answer
    /// with `VIEWS_RELEASED`.
    pub const RELEASE_VIEWS: u32 = 9;
    /// Give up the program's memory. `a` is 1 if nothing can still use it.
    /// Answer with `MEMORY_RELEASED`.
    pub const RELEASE_MEMORY: u32 = 10;
    /// The program is gone. `a` is an [`super::outcome`]; `b` is 1 if
    /// another image has taken over its pid.
    pub const FINISHED: u32 = 12;
    /// Shutdown got further: `a` programs of `b` are gone. `c` is 1 once the
    /// kernel ends the rest by force.
    pub const SHUTDOWN_PROGRESS: u32 = 13;
    /// Every program is gone, except `a` that could not be detached.
    pub const SHUTDOWN_DONE: u32 = 14;
    /// Make the memory that was wanted. Answer with `MEMORY_MADE`,
    /// `MEMORY_REFUSED` or `MEMORY_UNWANTED`.
    pub const MAKE_MEMORY: u32 = 16;
    /// The memory that was wanted cannot be had: `a` is the errno.
    pub const REFUSE_MEMORY: u32 = 17;
    /// A program that starts needs bytes that are not here. Answer with
    /// `CONTENT` when that may have changed.
    pub const AWAIT_CONTENT: u32 = 18;
    /// The kernel made process `task` for a program that starts. `a` is its
    /// parent. `START` or `DROP` follows.
    pub const CHILD: u32 = 19;
    /// Look for a build of the exec target `a` that can run in a memory group,
    /// for the exec request `b`, and bind it. Answer with `IMAGE_TRIED`.
    pub const TRY_IMAGE: u32 = 20;
    /// Compile the exec target `a`, for the exec request `b` of process
    /// `task`, and make its memory. `c` is the memory group it will run in, or
    /// 0: there, reserve a place (`kernel_group_place_reserve`). Answer with
    /// `PREPARED`.
    pub const PREPARE: u32 = 21;
    /// Process `task` runs the program of `PREPARE` now: start its Worker. After
    /// `FORK` its Worker exists: let it leave the call it stopped in. `a`
    /// is the memory group, or 0. `b` is 1 if the program runs with more
    /// rights than its caller has (`AT_SECURE`). `c` is 1 after `REPLACE`: every
    /// Worker of the old program is gone. Answer with `SUCCEEDED` for that one,
    /// or with `ENDED` if the process dies instead. What goes wrong from here on
    /// ends the process.
    pub const START: u32 = 22;
    /// The program will not start. Give up what `PREPARE` made. `a` is one of
    /// [`super::drop`], for process `task`. `b` is the errno, if the launch
    /// failed.
    pub const DROP: u32 = 23;
    /// Process `task`, the child of the `CHILD` before this, goes on in its
    /// parent's program where its parent waits. `a` is a
    /// [`crate::fork_contract::Mode`]. Copy the parent's memory, or let the
    /// child use it, and start a Worker that builds the parent's stack again
    /// and stops there (`kernel_fork_launch` has the details). Answer with
    /// `PREPARED`; `START` or `DROP` follows. A `vfork` child may only fail
    /// while it cannot have touched the memory. After that `RETURNED` ends the
    /// launch, instead of `PREPARED` or later.
    pub const FORK: u32 = 24;
    /// Nobody can tell whether the `vfork` child `task` still uses its
    /// parent's memory: end it, and process `a` unless that is 0.
    pub const CONTAIN: u32 = 25;
    /// The program of `PREPARE` takes the place of the one that process `task`
    /// runs (`execve`), whose threads were told to leave. Report that one as
    /// `ENDED` with `REPLACED`. `START` follows when its Workers are gone, or
    /// `DROP` if the process ends before.
    pub const REPLACE: u32 = 26;
}

/// What became of the process whose program did not start.
pub mod drop {
    /// It ended. Its parent waits for it.
    pub const ENDED: u32 = 0;
    /// The kernel has removed it.
    pub const REMOVED: u32 = 1;
    /// It stays as it is, with the program that it has, if it has one.
    pub const STAYS: u32 = 2;
}

/// Why a program ends.
pub mod reason {
    /// The kernel recorded its exit or its death by a signal.
    pub const EXITED: u32 = 1;
    /// The host saw it fail, or its embedder ends it (`HostTeardown`).
    pub const FAILED: u32 = 2;
    /// It never started: its launch failed.
    pub const ABANDONED: u32 = 3;
    /// Exec committed another image. The kernel told its threads to leave.
    pub const REPLACED: u32 = 4;
}

/// A Worker's fence: its own word that it can no longer reach the program's
/// memory.
pub mod fence {
    pub const NONE_YET: u32 = 0;
    /// It came, or there never was a Worker to send one.
    pub const PROVEN: u32 = 1;
    /// It will not come.
    pub const NEVER: u32 = 2;
}

pub mod detach {
    /// Leave the process for its parent to reap.
    pub const KEEP_PROCESS: u32 = 0;
    pub const REMOVE_PROCESS: u32 = 1;
}

pub mod detached {
    pub const DONE: u32 = 0;
    /// The pid belongs to another image by now.
    pub const SUPERSEDED: u32 = 1;
    pub const FAILED: u32 = 2;
}

pub mod outcome {
    /// Every Worker proved that it was done with the memory.
    pub const EXACT: u32 = 0;
    /// Some Worker was ended without that proof.
    pub const FORCED: u32 = 1;
    /// It could not be detached and keeps its memory. Shutdown tries again.
    pub const RETAINED: u32 = 2;
    /// As `FORCED`, but every Worker without that proof ran the program's own
    /// code when it was told to leave, and made no call to the kernel since,
    /// where it would have learned that the program ended. Most often that is a
    /// loop, which nothing else can stop. It can also be a crash that the host
    /// had not reported when the kernel ended the Worker. `FORCED` leaves the
    /// reason open.
    pub const NO_MORE_CALLS: u32 = 3;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_survives_the_wire() {
        let record = Record { kind: 7, task: 0x8000_0001, program: 0x1_0000_0002, a: 3, b: u32::MAX, c: 5 };
        let mut wire = [0xff; RECORD_BYTES];
        record.encode(&mut wire).unwrap();
        assert_eq!(Record::decode(&wire), Ok(record));
        for (name, at) in RECORD_FIELDS {
            let mut changed = wire;
            changed[*at] ^= 1;
            assert_ne!(Record::decode(&changed), Ok(record), "{name}");
        }
    }

    #[test]
    fn a_malformed_record_is_refused() {
        let mut wire = [0; RECORD_BYTES];
        wire[RESERVED] = 1;
        assert_eq!(Record::decode(&wire), Err(Errno::EINVAL));
        assert_eq!(Record::decode(&wire[1..]), Err(Errno::EINVAL));
        assert_eq!(Record::default().encode(&mut wire[1..]), Err(Errno::EINVAL));
    }
}
