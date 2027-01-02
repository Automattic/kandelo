//! What a host-observed process failure means for the guest.
//!
//! A host sometimes learns that a process is gone before the kernel does:
//! its Worker could not be constructed or started, its engine trapped, or
//! the host had to end it. The host reports what it observed as a
//! [`HostProcessFailure`]; this module decides which signal the process
//! dies of, so every host gives a parent the same `waitpid` status for the
//! same observation.
//!
//! The signals follow what Unix kernels report for the nearest native
//! event:
//!
//! - A refused Worker start is the system declining resources to a
//!   process, which is what the out-of-memory killers of Linux, macOS
//!   (jetsam) and the BSDs report, with `SIGKILL`. No guest instruction of
//!   the image ran, so no fault signal would be true.
//! - Engine traps map to the hardware fault a native program would take:
//!   memory, table and stack faults to `SIGSEGV`, integer division to
//!   `SIGFPE`, `unreachable` and failed indirect calls to `SIGILL`.
//! - Failures the host cannot attribute to a guest trap keep `SIGSEGV`,
//!   the signal these paths have always reported.
//! - Computer teardown ends a process the way an administrator's
//!   `kill -KILL` would.
use wasm_posix_shared::abi::{HostProcessFailure, WasmIndirectCallTrap};
use wasm_posix_shared::signal::{SIGFPE, SIGILL, SIGKILL, SIGSEGV};

/// What the kernel log says about a signal death the host reported, beyond
/// the signal itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignalDeathDetail {
    /// The engine reported a failed indirect call.
    IndirectCallTrap(WasmIndirectCallTrap),
    /// The host reported this failure.
    HostFailure(HostProcessFailure),
}

impl SignalDeathDetail {
    /// The detail for a host report: an observed trap names the death more
    /// precisely than the cause does.
    pub const fn for_report(cause: HostProcessFailure, trap: Option<WasmIndirectCallTrap>) -> Self {
        match trap {
            Some(trap) => Self::IndirectCallTrap(trap),
            None => Self::HostFailure(cause),
        }
    }
}

/// The signal a process dies of for `cause`. An engine indirect-call trap
/// observation is `SIGILL` whatever the cause, as the trap records it.
pub const fn signal(cause: HostProcessFailure, trap: Option<WasmIndirectCallTrap>) -> u32 {
    if trap.is_some() {
        return SIGILL;
    }
    match cause {
        HostProcessFailure::WorkerStartRefused | HostProcessFailure::HostTeardown => SIGKILL,
        HostProcessFailure::ArithmeticTrap => SIGFPE,
        HostProcessFailure::IllegalInstruction => SIGILL,
        HostProcessFailure::WorkerStartupFailed
        | HostProcessFailure::WorkerLost
        | HostProcessFailure::MemoryFault
        | HostProcessFailure::AddressSpaceContained
        | HostProcessFailure::ExecTransitionFailed
        | HostProcessFailure::ProtocolFailure => SIGSEGV,
    }
}

/// The kernel log's account of why the host ended the process, or `None`
/// when the signal alone says it (an engine trap names its own fault).
pub const fn log_reason(cause: HostProcessFailure) -> Option<&'static str> {
    match cause {
        HostProcessFailure::WorkerStartRefused => Some("the host could not start its Worker"),
        HostProcessFailure::WorkerStartupFailed => {
            Some("its Worker failed before the program could run")
        }
        HostProcessFailure::WorkerLost => Some("its Worker ended without an exit"),
        HostProcessFailure::AddressSpaceContained => {
            Some("the host contained its shared vfork address space")
        }
        HostProcessFailure::ExecTransitionFailed => Some("exec failed after its commit point"),
        HostProcessFailure::ProtocolFailure => Some("a host/kernel protocol invariant failed"),
        HostProcessFailure::HostTeardown => Some("its computer is being torn down"),
        HostProcessFailure::MemoryFault
        | HostProcessFailure::ArithmeticTrap
        | HostProcessFailure::IllegalInstruction => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_worker_start_is_sigkill() {
        assert_eq!(signal(HostProcessFailure::WorkerStartRefused, None), SIGKILL);
    }

    #[test]
    fn host_teardown_is_sigkill() {
        assert_eq!(signal(HostProcessFailure::HostTeardown, None), SIGKILL);
    }

    #[test]
    fn engine_traps_take_their_native_fault_signal() {
        assert_eq!(signal(HostProcessFailure::MemoryFault, None), SIGSEGV);
        assert_eq!(signal(HostProcessFailure::ArithmeticTrap, None), SIGFPE);
        assert_eq!(signal(HostProcessFailure::IllegalInstruction, None), SIGILL);
    }

    #[test]
    fn unattributed_host_failures_keep_sigsegv() {
        for cause in [
            HostProcessFailure::WorkerStartupFailed,
            HostProcessFailure::WorkerLost,
            HostProcessFailure::AddressSpaceContained,
            HostProcessFailure::ExecTransitionFailed,
            HostProcessFailure::ProtocolFailure,
        ] {
            assert_eq!(signal(cause, None), SIGSEGV, "{cause:?}");
        }
    }

    #[test]
    fn an_indirect_call_trap_is_sigill_for_every_cause() {
        for cause in HostProcessFailure::ALL {
            for trap in [
                WasmIndirectCallTrap::SignatureMismatch,
                WasmIndirectCallTrap::NullOrSignatureMismatch,
            ] {
                assert_eq!(signal(cause, Some(trap)), SIGILL, "{cause:?} {trap:?}");
            }
        }
    }

    #[test]
    fn every_cause_round_trips_its_wire_value() {
        for (index, cause) in HostProcessFailure::ALL.into_iter().enumerate() {
            assert_eq!(cause as u32 as usize, index + 1);
            assert_eq!(HostProcessFailure::from_u32(cause as u32), Some(cause));
        }
        assert_eq!(HostProcessFailure::from_u32(0), None);
        assert_eq!(
            HostProcessFailure::from_u32(HostProcessFailure::ALL.len() as u32 + 1),
            None,
        );
    }

    #[test]
    fn only_engine_traps_leave_the_reason_to_the_signal() {
        for cause in HostProcessFailure::ALL {
            let trap = matches!(
                cause,
                HostProcessFailure::MemoryFault
                    | HostProcessFailure::ArithmeticTrap
                    | HostProcessFailure::IllegalInstruction
            );
            assert_eq!(log_reason(cause).is_none(), trap, "{cause:?}");
        }
    }
}
