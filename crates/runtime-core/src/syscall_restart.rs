//! Which interrupted calls run again after a caught SA_RESTART handler.
//!
//! POSIX makes every interruptible function restart when the interrupting
//! action has SA_RESTART "unless otherwise specified" (sigaction), and names
//! the exceptions in each function's page. This table is Kandelo's reading
//! of those pages for the calls whose interruption the kernel reports with
//! EINTR. The kernel applies it when an image that imports
//! `kandelo.syscall-submit.v2` returns from the handler (rt_sigreturn); older
//! images carry their own copy of the table in libc.
//!
//! Only zero-progress interruptions reach the table: a call that moved data
//! completes with its partial count, not EINTR.
//!
//! Calls left out, and why:
//!
//! - connect: POSIX requires EINTR with the connection still in progress
//!   ("shall fail and set errno to [EINTR], but the connection request
//!   shall not be aborted"); FreeBSD answers the same way, while Linux
//!   restarts it.
//! - pselect and select: whether they restart is implementation-defined;
//!   Kandelo returns EINTR, as Linux, FreeBSD and macOS do.
//! - sigsuspend, pause, sigtimedwait, nanosleep, clock_nanosleep: their
//!   pages specify EINTR. nanosleep reports the remaining time instead.
//! - epoll_pwait and the SysV IPC waits: Linux and the BSDs never restart
//!   them after a handler.
//! - Timed futex waits: the deadline belongs to the caller, which resubmits
//!   with the time it has left.
//!
//! ppoll is included: unlike pselect, its page lists no exception, so POSIX
//! requires the restart. Linux and FreeBSD return EINTR instead. The client
//! resubmits ppoll with the time remaining.

use wasm_posix_shared::Syscall;
use wasm_posix_shared::abi::extended_syscalls as ext;

/// The facts about an interrupted call that the table needs, as the client
/// reports them to rt_sigreturn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterruptedCall {
    pub nr: u32,
    /// The call's first argument (a psync operation).
    pub a1: i64,
    /// The call's second argument (an ioctl request, fcntl command, flock
    /// operation or futex operation).
    pub a2: i64,
    /// Whether the call's fourth argument is nonzero (a futex timeout).
    pub a4_nonzero: bool,
}

const FUTEX_WAIT: i64 = 0;
const FUTEX_WAIT_BITSET: i64 = 9;
const FUTEX_CMD_MASK: i64 = 0x7f;

/// Whether `call`, interrupted with no progress by a caught handler whose
/// action has SA_RESTART, runs again when the handler returns.
pub fn restartable_after_handler(call: InterruptedCall) -> bool {
    use wasm_posix_shared::fcntl_cmd::{F_OFD_SETLKW, F_SETLKW};
    use wasm_posix_shared::flock_op::LOCK_NB;
    use wasm_posix_shared::program_extensions::psync_v1::{SEM_TIMEDWAIT, SEM_WAIT};

    match Syscall::from_u32(call.nr) {
        Some(
            Syscall::Open
            | Syscall::Openat
            | Syscall::Wait4
            | Syscall::Read
            | Syscall::Write
            | Syscall::Pread
            | Syscall::Pwrite
            | Syscall::Readv
            | Syscall::Writev
            | Syscall::Accept
            | Syscall::Send
            | Syscall::Recv
            | Syscall::Sendto
            | Syscall::Recvfrom
            | Syscall::Sendmsg
            | Syscall::Recvmsg,
        ) => true,
        // OSS output drain is a zero-progress slow-device wait.
        Some(Syscall::Ioctl) => call.a2 as u32 == wasm_posix_shared::oss::SNDCTL_DSP_SYNC,
        Some(Syscall::Fcntl) => {
            call.a2 == i64::from(F_SETLKW) || call.a2 == i64::from(F_OFD_SETLKW)
        }
        Some(_) => false,
        None => match call.nr {
            ext::SYS_WAITID
            | ext::SYS_PPOLL
            | ext::SYS_PREADV
            | ext::SYS_PWRITEV
            | ext::SYS_PREADV2
            | ext::SYS_PWRITEV2
            | ext::SYS_ACCEPT4
            | ext::SYS_MQ_TIMEDSEND
            | ext::SYS_MQ_TIMEDRECEIVE => true,
            ext::SYS_FLOCK => call.a2 & i64::from(LOCK_NB) == 0,
            ext::SYS_FUTEX => {
                let command = call.a2 & FUTEX_CMD_MASK;
                !call.a4_nonzero && (command == FUTEX_WAIT || command == FUTEX_WAIT_BITSET)
            }
            wasm_posix_shared::extension_requests::PSYNC_V1 => {
                call.a1 == i64::from(SEM_WAIT) || call.a1 == i64::from(SEM_TIMEDWAIT)
            }
            _ => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(nr: u32, a1: i64, a2: i64, a4_nonzero: bool) -> InterruptedCall {
        InterruptedCall { nr, a1, a2, a4_nonzero }
    }

    #[test]
    fn transfers_opens_and_waits_restart() {
        for nr in [
            Syscall::Read as u32,
            Syscall::Write as u32,
            Syscall::Openat as u32,
            Syscall::Wait4 as u32,
            Syscall::Recvmsg as u32,
            Syscall::Accept as u32,
            ext::SYS_ACCEPT4,
            ext::SYS_WAITID,
            ext::SYS_PPOLL,
            ext::SYS_PREADV2,
            ext::SYS_MQ_TIMEDRECEIVE,
        ] {
            assert!(restartable_after_handler(call(nr, 0, 0, false)), "{nr}");
        }
    }

    #[test]
    fn calls_posix_answers_with_eintr_do_not_restart() {
        for nr in [
            Syscall::Connect as u32,
            Syscall::Nanosleep as u32,
            ext::SYS_PSELECT6,
            Syscall::Sigsuspend as u32,
            ext::SYS_EPOLL_PWAIT,
        ] {
            assert!(!restartable_after_handler(call(nr, 0, 0, false)), "{nr}");
        }
    }

    #[test]
    fn argument_dependent_calls_follow_their_operation() {
        use wasm_posix_shared::fcntl_cmd::{F_GETFL, F_OFD_SETLKW, F_SETLK, F_SETLKW};
        use wasm_posix_shared::flock_op::{LOCK_EX, LOCK_NB};
        use wasm_posix_shared::program_extensions::psync_v1::{SEM_POST, SEM_TIMEDWAIT, SEM_WAIT};
        let fcntl = Syscall::Fcntl as u32;
        assert!(restartable_after_handler(call(fcntl, 3, F_SETLKW.into(), false)));
        assert!(restartable_after_handler(call(fcntl, 3, F_OFD_SETLKW.into(), false)));
        assert!(!restartable_after_handler(call(fcntl, 3, F_SETLK.into(), false)));
        assert!(!restartable_after_handler(call(fcntl, 3, F_GETFL.into(), false)));

        assert!(restartable_after_handler(call(ext::SYS_FLOCK, 3, LOCK_EX.into(), false)));
        assert!(!restartable_after_handler(call(ext::SYS_FLOCK, 3, (LOCK_EX | LOCK_NB).into(), false)));

        let ioctl = Syscall::Ioctl as u32;
        let drain = i64::from(wasm_posix_shared::oss::SNDCTL_DSP_SYNC);
        assert!(restartable_after_handler(call(ioctl, 3, drain, false)));
        assert!(!restartable_after_handler(call(ioctl, 3, drain + 1, false)));

        // FUTEX_WAIT | FUTEX_PRIVATE_FLAG without a timeout restarts; a
        // timed wait keeps its own deadline and returns EINTR.
        assert!(restartable_after_handler(call(ext::SYS_FUTEX, 0, 128, false)));
        assert!(restartable_after_handler(call(ext::SYS_FUTEX, 0, FUTEX_WAIT_BITSET, false)));
        assert!(!restartable_after_handler(call(ext::SYS_FUTEX, 0, 128, true)));
        assert!(!restartable_after_handler(call(ext::SYS_FUTEX, 0, 1, false)));

        let psync = wasm_posix_shared::extension_requests::PSYNC_V1;
        assert!(restartable_after_handler(call(psync, SEM_WAIT.into(), 0, false)));
        assert!(restartable_after_handler(call(psync, SEM_TIMEDWAIT.into(), 0, false)));
        assert!(!restartable_after_handler(call(psync, SEM_POST.into(), 0, false)));
    }
}
