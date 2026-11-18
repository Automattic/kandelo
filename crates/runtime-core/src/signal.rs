use wasm_posix_shared::{
    Errno,
    signal::NSIG,
};
extern crate alloc;

use alloc::{collections::VecDeque, vec::Vec};

use crate::host_process_failure::SignalDeathDetail;
use crate::process::{HostIO, Process, ProcessState};

/// First real-time signal number.
pub const SIGRTMIN: u32 = 32;
/// Last real-time signal number (exclusive upper bound for iteration).
pub const SIGRTMAX_PLUS1: u32 = 65;

/// Convert a 1-based signal number to its bitmask position.
/// musl uses 0-based bit positions: signal N maps to bit (N-1).
/// Returns 0 for invalid signal numbers (0 or >= 64).
#[inline]
pub fn sig_bit(signum: u32) -> u64 {
    if signum == 0 || signum >= 65 {
        0
    } else {
        1u64 << (signum - 1)
    }
}

/// Per-signal handler configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalHandler {
    Default,
    Ignore,
    Handler(u32), // Function pointer (index) in guest Wasm -- for future use
}

/// Full sigaction information: handler + flags + mask.
#[derive(Debug, Clone, Copy)]
pub struct SignalAction {
    pub handler: SignalHandler,
    pub flags: u32,
    pub mask: u64,
}

impl SignalAction {
    pub const fn default() -> Self {
        SignalAction {
            handler: SignalHandler::Default,
            flags: 0,
            mask: 0,
        }
    }
}

const SA_ONSTACK: u32 = 0x08000000;
const SA_NODEFER: u32 = 0x40000000;
const SA_RESETHAND: u32 = 0x80000000;
const SS_ONSTACK: u32 = 1;

/// One task's alternate stack. A nested handler that didn't switch stacks
/// must not clear SS_ONSTACK when it returns.
#[derive(Debug, Clone, Default)]
pub struct AlternateSignalStack {
    pub sp: u64,
    pub size: u64,
    active_handler_depth: Option<u32>,
}

impl AlternateSignalStack {
    pub fn flags(&self) -> u32 {
        if self.sp == 0 {
            crate::process_wire::SIGALTSTACK_SS_DISABLE
        } else if self.active_handler_depth.is_some() {
            SS_ONSTACK
        } else {
            0
        }
    }

    pub fn replace(&mut self, stack: crate::process_wire::NativeSigaltstack) {
        if stack.flags & crate::process_wire::SIGALTSTACK_SS_DISABLE != 0 {
            *self = Self::default();
        } else {
            self.sp = stack.sp;
            self.size = stack.size;
        }
    }

    pub fn is_active(&self) -> bool {
        self.active_handler_depth.is_some()
    }

    fn can_enter(&self) -> bool {
        self.sp != 0 && self.size != 0 && !self.is_active()
    }

    fn enter(&mut self, handler_depth: u32, flags: u32) -> (u64, u64) {
        if flags & SA_ONSTACK == 0 || !self.can_enter() {
            return (0, 0);
        }
        self.active_handler_depth = Some(handler_depth);
        (self.sp, self.size)
    }

    pub fn leave_handler(&mut self, handler_depth: u32) {
        if self.active_handler_depth == Some(handler_depth) {
            self.active_handler_depth = None;
        }
    }
}

/// Default action for each signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultAction {
    Terminate,
    Ignore,
    CoreDump, // Treated as terminate in Wasm
    Stop,
    Continue,
}

/// Get the POSIX default action for a signal number.
pub fn default_action(signum: u32) -> DefaultAction {
    use wasm_posix_shared::signal::*;
    match signum {
        SIGHUP | SIGINT | SIGQUIT | SIGILL | SIGTRAP | SIGABRT | SIGBUS | SIGFPE | SIGKILL
        | SIGUSR1 | SIGUSR2 | SIGPIPE | SIGALRM | SIGTERM => DefaultAction::Terminate,
        SIGCHLD | SIGWINCH => DefaultAction::Ignore,
        SIGCONT => DefaultAction::Continue,
        SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU => DefaultAction::Stop,
        // Unrecognized signals default to terminate
        _ if signum >= 1 && signum < NSIG => DefaultAction::Terminate,
        _ => DefaultAction::Terminate,
    }
}

/// Whether a signal reports a fault in the program itself (an illegal
/// instruction, a bad access, an arithmetic error, a bad system call), as
/// opposed to one a person, another process or a timer sent. The kernel log
/// treats a death by one of these as a warning and everything else as
/// information.
///
/// `SIGABRT` is not here: a program that calls `abort` chose to die.
///
/// `SIGSEGV` and `SIGSYS` have no constants in `wasm_posix_shared::signal`,
/// so they are spelled as their numbers, which are the ones musl uses.
pub fn is_fault_signal(signum: u32) -> bool {
    use wasm_posix_shared::signal::{SIGBUS, SIGFPE, SIGILL, SIGTRAP};
    const SIGSEGV: u32 = 11;
    const SIGSYS: u32 = 31;
    matches!(signum, SIGILL | SIGTRAP | SIGBUS | SIGFPE | SIGSEGV | SIGSYS)
}

/// The conventional name of a standard signal, for messages a person reads.
/// Real-time signals and unassigned numbers have none.
pub fn signal_name(signum: u32) -> Option<&'static str> {
    const NAMES: [&str; 31] = [
        "SIGHUP", "SIGINT", "SIGQUIT", "SIGILL", "SIGTRAP", "SIGABRT", "SIGBUS", "SIGFPE",
        "SIGKILL", "SIGUSR1", "SIGSEGV", "SIGUSR2", "SIGPIPE", "SIGALRM", "SIGTERM",
        "SIGSTKFLT", "SIGCHLD", "SIGCONT", "SIGSTOP", "SIGTSTP", "SIGTTIN", "SIGTTOU",
        "SIGURG", "SIGXCPU", "SIGXFSZ", "SIGVTALRM", "SIGPROF", "SIGWINCH", "SIGIO",
        "SIGPWR", "SIGSYS",
    ];
    NAMES.get((signum as usize).checked_sub(1)?).copied()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultSignalOutcome {
    Continue,
    Stopped,
    Exited,
}

/// Internal delivery disposition. A process whose prepared exec target has an
/// uncertain native close is contained: termination must not consume its
/// signal or tear it down while that target's custody is unresolved.
#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub enum SignalProgress<T> {
    Complete(T),
    ProtocolFaultOwned,
}

impl<T> SignalProgress<T> {
    /// Callers without a containment path stop before signal consumption or
    /// handler/mask mutation instead of reporting success.
    pub fn require_complete(self) -> T {
        match self {
            Self::Complete(value) => value,
            Self::ProtocolFaultOwned => {
                panic!("signal delivery requires exec target containment")
            }
        }
    }
}

/// Run before consuming a terminating default signal.
pub fn preflight_default_signal_action(proc: &Process, signum: u32) -> SignalProgress<()> {
    if matches!(
        default_action(signum),
        DefaultAction::Terminate | DefaultAction::CoreDump
    ) {
        preflight_signal_termination(proc)
    } else {
        SignalProgress::Complete(())
    }
}

fn preflight_signal_termination(proc: &Process) -> SignalProgress<()> {
    if proc.prepared_exec_targets.has_retiring() {
        return SignalProgress::ProtocolFaultOwned;
    }
    SignalProgress::Complete(())
}

/// Finish a signal-caused process exit, including resource cleanup, before
/// publishing the parent-visible exit record.
pub fn terminate_process_by_signal(proc: &mut Process, host: &mut dyn HostIO, signum: u32) {
    try_terminate_process_by_signal(proc, host, signum).require_complete();
}

pub fn try_terminate_process_by_signal(
    proc: &mut Process,
    host: &mut dyn HostIO,
    signum: u32,
) -> SignalProgress<()> {
    try_terminate_process_by_signal_impl(proc, None, host, signum, None)
}

pub fn terminate_process_by_signal_with_locks(
    proc: &mut Process,
    locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
    signum: u32,
    detail: Option<SignalDeathDetail>,
) {
    try_terminate_process_by_signal_impl(proc, Some(locks), host, signum, detail).require_complete();
}

pub fn try_terminate_process_by_signal_with_locks(
    proc: &mut Process,
    locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
    signum: u32,
) -> SignalProgress<()> {
    try_terminate_process_by_signal_impl(proc, Some(locks), host, signum, None)
}

fn try_terminate_process_by_signal_impl(
    proc: &mut Process,
    locks: Option<&mut crate::lock::AdvisoryLockManager>,
    host: &mut dyn HostIO,
    signum: u32,
    detail: Option<SignalDeathDetail>,
) -> SignalProgress<()> {
    match preflight_signal_termination(proc) {
        SignalProgress::Complete(()) => (),
        pending => return pending,
    }
    terminate_process_by_signal_impl(proc, locks, host, signum, detail);
    SignalProgress::Complete(())
}

fn terminate_process_by_signal_impl(
    proc: &mut Process,
    locks: Option<&mut crate::lock::AdvisoryLockManager>,
    host: &mut dyn HostIO,
    signum: u32,
    detail: Option<SignalDeathDetail>,
) {
    proc.mask_waits.clear();
    proc.caught_handler_depth = 0;
    proc.returned_handler_depths.clear();
    proc.main_thread_signals.handler_frames.clear();
    for thread in proc.thread_states_mut() {
        thread.signals.mask_waits.clear();
        thread.signals.caught_handler_depth = 0;
        thread.signals.returned_handler_depths.clear();
        thread.signals.handler_frames.clear();
    }
    crate::syscalls::sys_exit_by_signal_impl(proc, locks, host, signum, detail);
}

/// Apply a signal's default action after its pending instance has been
/// consumed. SIGCONT's mandatory resume already happened at generation time.
pub fn apply_default_signal_action(
    proc: &mut Process,
    host: &mut dyn HostIO,
    signum: u32,
) -> DefaultSignalOutcome {
    try_apply_default_signal_action(proc, host, signum).require_complete()
}

pub fn try_apply_default_signal_action(
    proc: &mut Process,
    host: &mut dyn HostIO,
    signum: u32,
) -> SignalProgress<DefaultSignalOutcome> {
    try_apply_default_signal_action_impl(proc, None, host, signum)
}

pub fn apply_default_signal_action_with_locks(
    proc: &mut Process,
    locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
    signum: u32,
) -> DefaultSignalOutcome {
    try_apply_default_signal_action_with_locks(proc, locks, host, signum).require_complete()
}

pub fn try_apply_default_signal_action_with_locks(
    proc: &mut Process,
    locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
    signum: u32,
) -> SignalProgress<DefaultSignalOutcome> {
    try_apply_default_signal_action_impl(proc, Some(locks), host, signum)
}

fn try_apply_default_signal_action_impl(
    proc: &mut Process,
    locks: Option<&mut crate::lock::AdvisoryLockManager>,
    host: &mut dyn HostIO,
    signum: u32,
) -> SignalProgress<DefaultSignalOutcome> {
    match preflight_default_signal_action(proc, signum) {
        SignalProgress::Complete(()) => (),
        SignalProgress::ProtocolFaultOwned => return SignalProgress::ProtocolFaultOwned,
    }
    SignalProgress::Complete(apply_default_signal_action_impl(proc, locks, host, signum))
}

fn apply_default_signal_action_impl(
    proc: &mut Process,
    locks: Option<&mut crate::lock::AdvisoryLockManager>,
    host: &mut dyn HostIO,
    signum: u32,
) -> DefaultSignalOutcome {
    match default_action(signum) {
        DefaultAction::Terminate | DefaultAction::CoreDump => {
            terminate_process_by_signal_impl(proc, locks, host, signum, None);
            DefaultSignalOutcome::Exited
        }
        DefaultAction::Stop => {
            if proc.record_stop(signum) {
                DefaultSignalOutcome::Stopped
            } else {
                DefaultSignalOutcome::Continue
            }
        }
        DefaultAction::Continue | DefaultAction::Ignore => DefaultSignalOutcome::Continue,
    }
}

/// Consume a selected stop signal and apply its default action without host I/O.
/// The caller selects a pending, unblocked signal for `tid`.
pub(crate) fn deliver_default_stop(proc: &mut Process, tid: u32, signum: u32) -> bool {
    if proc.state != ProcessState::Running
        || proc.signals.get_handler(signum) != SignalHandler::Default
        || default_action(signum) != DefaultAction::Stop
    {
        return false;
    }
    dequeue_signal_for(proc, tid, signum);
    proc.record_stop(signum)
}

/// Consume one pending instance for `tid`, preferring its directed queue.
pub fn dequeue_signal_for(proc: &mut Process, tid: u32, signum: u32) -> (u32, u64, i32, i32, i32) {
    // The kernel's separate caught-signal dequeue path also handles defaults.
    // It must preflight BEFORE this host-free consumer: a later exit guard is
    // too late to preserve the pending signal or timer notification metadata.
    assert!(
        proc.signals.get_handler(signum) != SignalHandler::Default
            || !matches!(
                default_action(signum),
                DefaultAction::Terminate | DefaultAction::CoreDump
            )
            || !proc.prepared_exec_targets.has_retiring(),
        "terminating signal dequeue requires exec target containment"
    );
    if proc.state == ProcessState::Stopped && signum == wasm_posix_shared::signal::SIGKILL {
        proc.clear_signal_everywhere(signum);
        return (signum, 0, 0, proc.pid as i32, proc.real_uid() as i32);
    }
    let info = proc.consume_signal_for(tid, signum).unwrap_or_default();
    let (word_1, word_2) = match info.timer_id {
        Some(timer_id) => (
            timer_id as i32,
            proc.accept_posix_timer_notification(timer_id).unwrap_or(0),
        ),
        None => (info.sender_pid as i32, info.sender_uid as i32),
    };
    (signum, info.si_value_bits, info.si_code, word_1, word_2)
}

fn prepare_caught_signal(
    proc: &mut Process,
    tid: u32,
    action: SignalAction,
    mut record: crate::process_wire::SignalDeliveryRecord,
) -> crate::process_wire::SignalDeliveryRecord {
    let signum = record.signum;
    if action.flags & SA_RESETHAND != 0 {
        let _ = proc.signals.set_action(signum, SignalAction::default());
    }
    let defer = action.flags & SA_NODEFER == 0;
    record.old_mask = proc.install_handler_mask_with_defer(tid, action.mask, signum, defer);
    let depth = proc.caught_handler_depth_for(tid);
    proc.push_handler_frame_for(tid, HandlerFrame {
        depth,
        restore_mask: record.old_mask,
        restart: action.flags & wasm_posix_shared::signal::SA_RESTART != 0,
    });
    (record.alt_sp, record.alt_size) = proc
        .thread_signals_mut(tid)
        .expect("caught signal has a live task")
        .alt_stack
        .enter(depth, action.flags);
    record
}

/// Synchronous stack faults belong to the calling task and have priority over
/// pending asynchronous signals. Fix the disposition and alternate stack
/// under the kernel lock, then hand the record to the normal completion.
pub fn request_stack_fault(
    proc: &mut Process,
    locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
    tid: u32,
    addr: u64,
    may_catch: bool,
) {
    use wasm_posix_shared::signal::SIGSEGV;

    let action = proc.signals.get_action(SIGSEGV);
    if let SignalHandler::Handler(handler) = action.handler {
        if may_catch
            && action.flags & SA_ONSTACK != 0
            && proc.blocked_for(tid) & sig_bit(SIGSEGV) == 0
            && proc.thread_signals(tid).is_some_and(|state| state.alt_stack.can_enter())
        {
            let record = prepare_caught_signal(proc, tid, action, crate::process_wire::SignalDeliveryRecord {
                signum: SIGSEGV, handler, flags: action.flags,
                si_code: 1, // SEGV_MAPERR
                siginfo_word_1: addr as i32,
                siginfo_word_2: (addr >> 32) as i32,
                si_value_bits: 0, old_mask: 0, alt_sp: 0, alt_size: 0,
            });
            proc.thread_signals_mut(tid).expect("stack fault has a live task")
                .stack_fault = Some(record);
            return;
        }
    }
    crate::syscalls::sys_exit_by_signal_with_locks(proc, locks, host, SIGSEGV);
}

/// Whether [`dequeue_caught_signal_for_task`] has anything to do for a live
/// `tid`. When this is false, that call would return `Ok(None)` without
/// changing any state: it has no stack fault to report and its loop finds
/// no deliverable signal. Hosts ask this after every syscall so that they
/// set up the dequeue, which needs a scratch buffer for its record, only in
/// the rare case that a signal or fault is waiting.
pub fn caught_signal_dequeue_has_work(proc: &Process, tid: u32) -> bool {
    proc.thread_signals(tid).is_some_and(|state| state.stack_fault.is_some())
        || proc.next_deliverable_signal(tid).is_some()
}

/// Prepare one caught signal for an exact live task. The caller owns the
/// returned value and its destination; no host scratch or publication policy
/// participates in selecting the signal or applying its default action.
pub fn dequeue_caught_signal_for_task(
    proc: &mut Process,
    advisory_locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
    tid: u32,
) -> Result<Option<crate::process_wire::SignalDeliveryRecord>, Errno> {
    if !proc.is_live_explicit_tid(tid) { return Err(Errno::ESRCH); }
    if let Some(record) = proc.thread_signals_mut(tid).and_then(|state| state.stack_fault.take()) {
        return Ok(Some(record));
    }
    loop {
        let Some(signum) = proc.next_deliverable_signal(tid) else { return Ok(None); };
        let action = proc.signals.get_action(signum);
        match action.handler {
            SignalHandler::Handler(handler) => {
                if crate::dri::atomic::waits_uninterruptibly(proc, tid) {
                    return Ok(None);
                }
                let (_, si_value_bits, si_code, siginfo_word_1, siginfo_word_2) =
                    dequeue_signal_for(proc, tid, signum);
                crate::dri::forget_vblank_waits(proc, tid);
                crate::dri::syncobj::forget_task(proc.pid, tid);
                return Ok(Some(prepare_caught_signal(proc, tid, action, crate::process_wire::SignalDeliveryRecord {
                    signum, handler, flags: action.flags, si_value_bits, old_mask: 0,
                    si_code, siginfo_word_1, siginfo_word_2,
                    alt_sp: 0, alt_size: 0,
                })));
            }
            SignalHandler::Default => {
                let _ = dequeue_signal_for(proc, tid, signum);
                match apply_default_signal_action_with_locks(proc, advisory_locks, host, signum) {
                    DefaultSignalOutcome::Continue => {},
                    DefaultSignalOutcome::Stopped | DefaultSignalOutcome::Exited => return Ok(None),
                }
            }
            SignalHandler::Ignore => { let _ = dequeue_signal_for(proc, tid, signum); }
        }
    }
}

/// Consume default/ignored pending signals at a syscall boundary. Caught
/// signals stay queued for the guest glue. While stopped, Process selection
/// exposes only SIGKILL; SIGCONT has already resumed at generation time.
pub fn deliver_pending_signals(proc: &mut Process, host: &mut dyn HostIO) {
    try_deliver_pending_signals(proc, host).require_complete();
}

pub fn try_deliver_pending_signals(
    proc: &mut Process,
    host: &mut dyn HostIO,
) -> SignalProgress<()> {
    let tid = crate::syscalls::current_tid_for_process(proc);
    deliver_pending_signals_impl(proc, None, host, tid)
}

pub fn deliver_pending_signals_with_locks(
    proc: &mut Process,
    locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
) {
    try_deliver_pending_signals_with_locks(proc, locks, host).require_complete();
}

pub fn try_deliver_pending_signals_with_locks(
    proc: &mut Process,
    locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
) -> SignalProgress<()> {
    let tid = crate::syscalls::current_tid_for_process(proc);
    deliver_pending_signals_impl(proc, Some(locks), host, tid)
}

/// Consume default/ignored signals for one exact kernel-owned task.
///
/// Cross-process generation must not interpret the sender's ambient TID in
/// the target process. Callers select a target from the target Process and
/// pass it here; stale, foreign, synthetic, or exited task IDs fail without
/// consuming pending state.
pub fn deliver_pending_signals_for_tid_with_locks(
    proc: &mut Process,
    locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
    tid: u32,
) -> Result<(), Errno> {
    try_deliver_pending_signals_for_tid_with_locks(proc, locks, host, tid)
        .map(SignalProgress::require_complete)
}

pub fn try_deliver_pending_signals_for_tid_with_locks(
    proc: &mut Process,
    locks: &mut crate::lock::AdvisoryLockManager,
    host: &mut dyn HostIO,
    tid: u32,
) -> Result<SignalProgress<()>, Errno> {
    if !proc.is_live_explicit_tid(tid) {
        return Err(Errno::ESRCH);
    }
    Ok(deliver_pending_signals_impl(proc, Some(locks), host, tid))
}

fn deliver_pending_signals_impl(
    proc: &mut Process,
    mut locks: Option<&mut crate::lock::AdvisoryLockManager>,
    host: &mut dyn HostIO,
    tid: u32,
) -> SignalProgress<()> {
    loop {
        let Some(signum) = proc.next_deliverable_signal(tid) else {
            break;
        };
        let action = proc.signals.get_action(signum);
        match action.handler {
            SignalHandler::Handler(_) => break,
            SignalHandler::Default => {
                match preflight_default_signal_action(proc, signum) {
                    SignalProgress::Complete(()) => (),
                    pending => return pending,
                }
                let _ = dequeue_signal_for(proc, tid, signum);
                if apply_default_signal_action_impl(proc, locks.as_deref_mut(), host, signum)
                    != DefaultSignalOutcome::Continue
                {
                    break;
                }
            }
            SignalHandler::Ignore => {
                let _ = dequeue_signal_for(proc, tid, signum);
            }
        }
        if matches!(proc.state, ProcessState::Stopped | ProcessState::Exited) {
            break;
        }
    }
    SignalProgress::Complete(())
}

/// Check whether setting this handler should discard pending signals.
/// POSIX: "Setting a signal action to SIG_IGN for a signal that is pending shall
/// cause the pending signal to be discarded." Also: "Setting a signal action to
/// SIG_DFL for a signal that is pending and whose default action is to ignore the
/// signal (for example, SIGCHLD), shall cause the pending signal to be discarded."
pub fn should_discard_pending(signum: u32, handler: &SignalHandler) -> bool {
    match handler {
        SignalHandler::Ignore => true,
        SignalHandler::Default => default_action(signum) == DefaultAction::Ignore,
        SignalHandler::Handler(_) => false,
    }
}

/// Queued signal instance and its siginfo metadata.
#[derive(Debug, Clone, Copy)]
pub struct RtSigEntry {
    pub signum: u32,
    /// Raw `union sigval` bits, zero-extended when supplied by wasm32.
    pub si_value_bits: u64,
    /// SI_QUEUE (-1) if sent via sigqueue(), SI_USER (0) if via kill()/raise().
    pub si_code: i32,
    /// Authoritative kernel-derived sender credentials for non-timer signals.
    pub sender_pid: u32,
    pub sender_uid: u32,
    /// Owning POSIX timer for SI_TIMER notifications.
    pub timer_id: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingSignalInfo {
    /// Raw `union sigval` bits, zero-extended when supplied by wasm32.
    pub si_value_bits: u64,
    pub si_code: i32,
    /// Authoritative kernel-derived sender credentials for non-timer signals.
    pub sender_pid: u32,
    pub sender_uid: u32,
    pub timer_id: Option<u32>,
}

fn consume_pending_info(
    pending: &mut u64,
    queue: &mut VecDeque<RtSigEntry>,
    signum: u32,
) -> PendingSignalInfo {
    if signum == 0 || signum >= NSIG {
        return PendingSignalInfo::default();
    }

    let info = if let Some(pos) = queue.iter().position(|entry| entry.signum == signum) {
        let entry = queue
            .remove(pos)
            .expect("queued signal index remains valid");
        PendingSignalInfo {
            si_value_bits: entry.si_value_bits,
            si_code: entry.si_code,
            sender_pid: entry.sender_pid,
            sender_uid: entry.sender_uid,
            timer_id: entry.timer_id,
        }
    } else {
        PendingSignalInfo::default()
    };

    if !queue.iter().any(|entry| entry.signum == signum) {
        *pending &= !sig_bit(signum);
    }
    info
}

fn remove_timer_info(pending: &mut u64, queue: &mut VecDeque<RtSigEntry>, timer_id: u32) -> bool {
    let signum = match queue
        .iter()
        .find(|entry| entry.timer_id == Some(timer_id))
        .map(|entry| entry.signum)
    {
        Some(signum) => signum,
        None => return false,
    };
    queue.retain(|entry| entry.timer_id != Some(timer_id));
    if !queue.iter().any(|entry| entry.signum == signum) {
        *pending &= !sig_bit(signum);
    }
    true
}

/// Per-thread signal state: pending signals + blocked mask + RT queue.
///
/// POSIX distinguishes "directed" signals (sent via `pthread_kill` / `tkill` /
/// `tgkill`) from "shared" signals (sent via `kill` / `sigqueue`). Directed
/// signals target one specific thread and must be delivered to that thread
/// even if other threads have the signal unblocked. Shared signals can be
/// delivered to any thread that does not block them.
///
/// Handlers are process-wide (POSIX) so they live on [`SignalState`], not here.
/// Each thread has its own `blocked` mask (manipulated by `pthread_sigmask`),
/// and its own `pending` / `rt_queue` for directed deliveries.
#[derive(Debug, Clone)]
pub struct PerThreadSignalState {
    pub alt_stack: AlternateSignalStack,
    pub stack_fault: Option<crate::process_wire::SignalDeliveryRecord>,
    pub readiness_generation: u64,
    /// Bitmask of signals currently blocked by this thread.
    pub blocked: u64,
    /// Bitmask of signals directed to this thread but not yet delivered.
    /// Standard signals (1-31) coalesce; RT signals (32-63) set the bit and
    /// queue one entry per raise in [`rt_queue`].
    pub pending: u64,
    /// Queue of RT-signal and metadata-bearing standard-signal entries
    /// directed at this thread. Parallel bookkeeping to [`SignalState::rt_queue`].
    pub rt_queue: VecDeque<RtSigEntry>,
    /// Nested signal-mask-swapping waits owned by this exact task.
    pub mask_waits: Vec<SignalMaskWaitContext>,
    /// Number of caught signal handlers whose control frames are active.
    pub caught_handler_depth: u32,
    /// Handler depths retired by rt_sigreturn but not yet classified as a
    /// normal mask restore or a nonlocal unwind.
    pub returned_handler_depths: Vec<u32>,
    /// One entry per caught handler this task is running, innermost last:
    /// what its return must restore and whether SA_RESTART applies to the
    /// call it interrupted. Kept for the main thread too, though its depth
    /// counter lives on the process.
    pub handler_frames: Vec<HandlerFrame>,
}

/// What the kernel recorded when it delivered one caught signal.
///
/// For an image that imports `kandelo.syscall-submit.v2`, the handler's
/// rt_sigreturn consumes this frame: a normal return restores
/// `restore_mask` ("If and when the user's signal handler returns
/// normally, the original signal mask is restored", POSIX sigaction), and
/// `restart` says whether the interrupted call may run again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandlerFrame {
    /// The caught-handler depth this delivery entered.
    pub depth: u32,
    /// The mask before the handler's mask was installed.
    pub restore_mask: u64,
    /// The action had SA_RESTART and the interrupted operation did not
    /// suppress it (a timed wait, or a socket with SO_RCVTIMEO/SO_SNDTIMEO).
    pub restart: bool,
}

/// How a caught handler's frame ended, as an image importing
/// `kandelo.syscall-submit.v2` reports it with rt_sigreturn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandlerEnding {
    /// The handler returned normally. `Some` names the call it interrupted
    /// when that call completed with EINTR; `None` when the signal arrived
    /// at the end of a call that completed otherwise.
    Returned(Option<crate::syscall_restart::InterruptedCall>),
    /// The handler left by longjmp, siglongjmp or an exception.
    Abandoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalMaskWaitKind {
    Ppoll,
    Pselect,
    Sigsuspend,
    Pause,
    EpollPwait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalMaskWaitState {
    Active,
    Interrupted { handler_depth: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignalMaskWaitContext {
    pub saved_mask: u64,
    pub replacement_mask: u64,
    pub kind: SignalMaskWaitKind,
    pub state: SignalMaskWaitState,
}

impl PerThreadSignalState {
    pub fn new() -> Self {
        PerThreadSignalState {
            alt_stack: AlternateSignalStack::default(),
            stack_fault: None,
            readiness_generation: 0,
            blocked: 0,
            pending: 0,
            rt_queue: VecDeque::new(),
            mask_waits: Vec::new(),
            caught_handler_depth: 0,
            returned_handler_depths: Vec::new(),
            handler_frames: Vec::new(),
        }
    }

    /// Mark a signal as pending on this thread (via tkill/tgkill/pthread_kill).
    /// Returns true on success, false for invalid signal numbers.
    pub fn raise(&mut self, signum: u32) -> bool {
        self.raise_internal(signum, 0, 0, 0, 0) // kernel-originated SI_USER
    }

    /// Mark a signal as pending with an si_value (sigqueue-style).
    pub fn raise_with_value(&mut self, signum: u32, si_value_bits: u64) -> bool {
        self.raise_internal(signum, si_value_bits, -1, 0, 0) // SI_QUEUE
    }

    pub fn raise_with_metadata(
        &mut self,
        signum: u32,
        si_value_bits: u64,
        si_code: i32,
        sender_pid: u32,
        sender_uid: u32,
    ) -> bool {
        self.raise_internal(
            signum,
            si_value_bits,
            si_code,
            sender_pid,
            sender_uid,
        )
    }

    fn raise_internal(
        &mut self,
        signum: u32,
        si_value_bits: u64,
        si_code: i32,
        sender_pid: u32,
        sender_uid: u32,
    ) -> bool {
        if signum == 0 || signum >= NSIG {
            return false;
        }
        self.readiness_generation = self.readiness_generation.wrapping_add(1);
        // In-thread kernel: a thread sleeping inside a direct syscall must
        // observe a new signal (EINTR, default action). Signals are rare, so
        // waking every sleeper and letting each re-check is simpler than
        // mapping this signal state back to its task.
        #[cfg(feature = "direct-entry")]
        crate::sleepq::wake_all();
        if signum >= SIGRTMIN {
            // RT signals: always queue (multiple instances allowed)
            self.rt_queue.push_back(RtSigEntry {
                signum,
                si_value_bits,
                si_code,
                sender_pid,
                sender_uid,
                timer_id: None,
            });
        } else if let Some(entry) = self
            .rt_queue
            .iter_mut()
            .find(|entry| entry.signum == signum && entry.timer_id.is_none())
        {
            // Standard non-timer signals coalesce independently of timer
            // notifications using the same signal number.
            if si_code != 0 {
                entry.si_value_bits = si_value_bits;
                entry.si_code = si_code;
                entry.sender_pid = sender_pid;
                entry.sender_uid = sender_uid;
            }
        } else {
            self.rt_queue.push_back(RtSigEntry {
                signum,
                si_value_bits,
                si_code,
                sender_pid,
                sender_uid,
                timer_id: None,
            });
        }
        self.pending |= sig_bit(signum);
        true
    }

    pub fn raise_timer(
        &mut self,
        signum: u32,
        si_value_bits: u64,
        timer_id: u32,
    ) -> bool {
        if signum == 0 || signum >= NSIG {
            return false;
        }
        self.readiness_generation = self.readiness_generation.wrapping_add(1);
        // In-thread kernel: a thread sleeping inside a direct syscall must
        // observe a new signal (EINTR, default action). Signals are rare, so
        // waking every sleeper and letting each re-check is simpler than
        // mapping this signal state back to its task.
        #[cfg(feature = "direct-entry")]
        crate::sleepq::wake_all();
        if signum < SIGRTMIN
            && (self.pending & sig_bit(signum)) != 0
            && !self.rt_queue.iter().any(|entry| entry.signum == signum)
        {
            self.rt_queue.push_back(RtSigEntry {
                signum,
                si_value_bits: 0,
                si_code: 0,
                sender_pid: 0,
                sender_uid: 0,
                timer_id: None,
            });
        }
        self.pending |= sig_bit(signum);
        self.rt_queue.push_back(RtSigEntry {
            signum,
            si_value_bits,
            si_code: -2,
            sender_pid: 0,
            sender_uid: 0,
            timer_id: Some(timer_id),
        });
        true
    }

    pub fn consume_one_info(&mut self, signum: u32) -> PendingSignalInfo {
        consume_pending_info(&mut self.pending, &mut self.rt_queue, signum)
    }

    pub fn remove_timer_notification(&mut self, timer_id: u32) -> bool {
        remove_timer_info(&mut self.pending, &mut self.rt_queue, timer_id)
    }

    /// Clear all pending instances of a signal from this thread's pending set.
    pub fn clear_pending(&mut self, signum: u32) {
        if signum > 0 && signum < NSIG {
            self.pending &= !sig_bit(signum);
            self.rt_queue.retain(|e| e.signum != signum);
        }
    }

    /// Consume one directed instance of `signum` regardless of its blocked
    /// state. Standard signals coalesce; RT signals retain the pending bit
    /// until their final queued instance is consumed.
    pub fn consume_one(&mut self, signum: u32) -> Option<(u64, i32)> {
        if signum == 0 || signum >= NSIG || self.pending & sig_bit(signum) == 0 {
            return None;
        }
        let info = self.consume_one_info(signum);
        Some((info.si_value_bits, info.si_code))
    }

    pub fn is_pending(&self, signum: u32) -> bool {
        signum > 0 && signum < NSIG && (self.pending & sig_bit(signum)) != 0
    }

    /// Check whether a signal is blocked by this thread.
    pub fn is_blocked(&self, signum: u32) -> bool {
        if signum >= NSIG {
            return false;
        }
        (self.blocked & sig_bit(signum)) != 0
    }

    /// Dequeue the lowest-numbered deliverable signal on this thread.
    /// Returns (signum, si_value, si_code) or None.
    pub fn dequeue(&mut self) -> Option<(u32, u64, i32)> {
        let deliverable = self.pending & !self.blocked;
        if deliverable == 0 {
            return None;
        }
        let signum = deliverable.trailing_zeros() + 1;
        if signum >= NSIG {
            return None;
        }
        let (si_value, si_code) = self.consume_one(signum)?;
        Some((signum, si_value, si_code))
    }
}

/// Per-process signal state.
pub struct SignalState {
    pub readiness_generation: u64,
    /// Full action for each signal (indexed by signal number, 0 unused).
    actions: [SignalAction; 65],
    /// Bitmask of blocked signals.
    pub blocked: u64,
    /// Bitmask of pending signals (standard signals 1-31 are coalesced here;
    /// RT signals 32-63 also set a bit here but are queued in `rt_queue`).
    pub pending: u64,
    /// Queue for real-time signals (32-63). RT signals are queued, not coalesced.
    /// Each entry stores the signal number and optional si_value (from sigqueue).
    rt_queue: VecDeque<RtSigEntry>,
}

impl SignalState {
    pub fn new() -> Self {
        SignalState {
            readiness_generation: 0,
            actions: [SignalAction::default(); 65],
            blocked: 0,
            pending: 0,
            rt_queue: VecDeque::new(),
        }
    }

    /// Get the handler for a signal.
    pub fn get_handler(&self, signum: u32) -> SignalHandler {
        if signum == 0 || signum >= 65 {
            return SignalHandler::Default;
        }
        self.actions[signum as usize].handler
    }

    /// Set the handler for a signal. Returns the old handler.
    /// SIGKILL and SIGSTOP cannot have their handlers changed (POSIX).
    /// Per POSIX: setting SIG_IGN discards pending signals; setting SIG_DFL
    /// for signals whose default action is "ignore" also discards pending signals.
    pub fn set_handler(
        &mut self,
        signum: u32,
        handler: SignalHandler,
    ) -> Result<SignalHandler, ()> {
        use wasm_posix_shared::signal::*;
        if signum == 0 || signum >= 65 {
            return Err(());
        }
        if signum == SIGKILL || signum == SIGSTOP {
            return Err(());
        }
        let old = self.actions[signum as usize].handler;
        self.actions[signum as usize].handler = handler;
        // POSIX: discard pending signals when disposition becomes "ignore"
        if should_discard_pending(signum, &handler) {
            self.clear_pending(signum);
        }
        Ok(old)
    }

    /// Get the full action for a signal.
    pub fn get_action(&self, signum: u32) -> SignalAction {
        if signum == 0 || signum >= 65 {
            return SignalAction::default();
        }
        self.actions[signum as usize]
    }

    /// Set the full action for a signal. Returns the old action.
    /// Per POSIX: setting SIG_IGN discards pending signals; setting SIG_DFL
    /// for signals whose default action is "ignore" also discards pending signals.
    pub fn set_action(&mut self, signum: u32, action: SignalAction) -> Result<SignalAction, ()> {
        use wasm_posix_shared::signal::*;
        if signum == 0 || signum >= 65 {
            return Err(());
        }
        if signum == SIGKILL || signum == SIGSTOP {
            return Err(());
        }
        let old = self.actions[signum as usize];
        self.actions[signum as usize] = action;
        // POSIX: discard pending signals when disposition becomes "ignore"
        if should_discard_pending(signum, &action.handler) {
            self.clear_pending(signum);
        }
        Ok(old)
    }

    /// Apply exec disposition rules without rebuilding pending-signal state.
    ///
    /// Caught dispositions reset to default and ignored dispositions remain
    /// ignored. All per-action flags and masks belong to the old image and are
    /// cleared, including metadata attached to SIG_DFL and SIG_IGN entries.
    /// The process blocked mask, pending bitset, RT queue multiplicity, and
    /// queued siginfo metadata deliberately remain untouched.
    pub fn reset_dispositions_for_exec(&mut self) {
        for action in self.actions.iter_mut().skip(1) {
            let handler = if matches!(action.handler, SignalHandler::Ignore) {
                SignalHandler::Ignore
            } else {
                SignalHandler::Default
            };
            *action = SignalAction {
                handler,
                flags: 0,
                mask: 0,
            };
        }
    }

    /// Mark a signal as pending (via kill/raise — SI_USER).
    /// Standard signals (1-31) are coalesced. RT signals (32-63) are queued.
    /// Bit position = signum - 1 (musl convention: signal N uses bit N-1).
    pub fn raise(&mut self, signum: u32) -> bool {
        self.raise_internal(signum, 0, 0, 0, 0) // kernel-originated SI_USER
    }

    /// Mark a signal as pending with an si_value (for sigqueue — SI_QUEUE).
    pub fn raise_with_value(&mut self, signum: u32, si_value_bits: u64) -> bool {
        self.raise_internal(signum, si_value_bits, -1, 0, 0) // SI_QUEUE
    }

    pub fn raise_with_metadata(
        &mut self,
        signum: u32,
        si_value_bits: u64,
        si_code: i32,
        sender_pid: u32,
        sender_uid: u32,
    ) -> bool {
        self.raise_internal(
            signum,
            si_value_bits,
            si_code,
            sender_pid,
            sender_uid,
        )
    }

    fn raise_internal(
        &mut self,
        signum: u32,
        si_value_bits: u64,
        si_code: i32,
        sender_pid: u32,
        sender_uid: u32,
    ) -> bool {
        if signum == 0 || signum >= 65 {
            return false;
        }
        // A blocked signal whose default action is to ignore it stays
        // pending, so sigwait() and a signalfd read it while it is blocked
        // (libwayland's SIGCHLD source does). POSIX leaves this choice
        // unspecified. SIG_IGN still discards it here.
        let handler = self.actions[signum as usize].handler;
        let blocked_default = matches!(handler, SignalHandler::Default)
            && self.blocked & sig_bit(signum) != 0;
        if should_discard_pending(signum, &handler) && !blocked_default {
            return true;
        }
        self.readiness_generation = self.readiness_generation.wrapping_add(1);
        // In-thread kernel: a thread sleeping inside a direct syscall must
        // observe a new signal (EINTR, default action). Signals are rare, so
        // waking every sleeper and letting each re-check is simpler than
        // mapping this signal state back to its task.
        #[cfg(feature = "direct-entry")]
        crate::sleepq::wake_all();
        if signum >= SIGRTMIN {
            // RT signals: always queue (multiple instances allowed)
            self.rt_queue.push_back(RtSigEntry {
                signum,
                si_value_bits,
                si_code,
                sender_pid,
                sender_uid,
                timer_id: None,
            });
        } else if let Some(entry) = self
            .rt_queue
            .iter_mut()
            .find(|entry| entry.signum == signum && entry.timer_id.is_none())
        {
            // Standard non-timer signals coalesce independently of timer
            // notifications using the same signal number.
            if si_code != 0 {
                entry.si_value_bits = si_value_bits;
                entry.si_code = si_code;
                entry.sender_pid = sender_pid;
                entry.sender_uid = sender_uid;
            }
        } else {
            self.rt_queue.push_back(RtSigEntry {
                signum,
                si_value_bits,
                si_code,
                sender_pid,
                sender_uid,
                timer_id: None,
            });
        }
        self.pending |= sig_bit(signum);
        true
    }

    pub fn raise_timer(
        &mut self,
        signum: u32,
        si_value_bits: u64,
        timer_id: u32,
    ) -> bool {
        if signum == 0 || signum >= NSIG {
            return false;
        }
        self.readiness_generation = self.readiness_generation.wrapping_add(1);
        // In-thread kernel: a thread sleeping inside a direct syscall must
        // observe a new signal (EINTR, default action). Signals are rare, so
        // waking every sleeper and letting each re-check is simpler than
        // mapping this signal state back to its task.
        #[cfg(feature = "direct-entry")]
        crate::sleepq::wake_all();
        if signum < SIGRTMIN
            && (self.pending & sig_bit(signum)) != 0
            && !self.rt_queue.iter().any(|entry| entry.signum == signum)
        {
            self.rt_queue.push_back(RtSigEntry {
                signum,
                si_value_bits: 0,
                si_code: 0,
                sender_pid: 0,
                sender_uid: 0,
                timer_id: None,
            });
        }
        self.pending |= sig_bit(signum);
        self.rt_queue.push_back(RtSigEntry {
            signum,
            si_value_bits,
            si_code: -2,
            sender_pid: 0,
            sender_uid: 0,
            timer_id: Some(timer_id),
        });
        true
    }

    /// Clear a pending signal.
    /// Removes all queued instances (RT or standard sigqueue metadata) and clears the pending bit.
    pub fn clear(&mut self, signum: u32) {
        if signum > 0 && signum < NSIG {
            self.pending &= !sig_bit(signum);
            self.rt_queue.retain(|e| e.signum != signum);
        }
    }

    /// Check if a signal is pending.
    pub fn is_pending(&self, signum: u32) -> bool {
        if signum >= 65 {
            return false;
        }
        (self.pending & sig_bit(signum)) != 0
    }

    /// Return the raw pending signal bitmask.
    pub fn pending_mask(&self) -> u64 {
        self.pending
    }

    pub fn pending_timer_ids(&self, signum: u32) -> impl Iterator<Item = u32> + '_ {
        self.rt_queue
            .iter()
            .filter(move |entry| entry.signum == signum)
            .filter_map(|entry| entry.timer_id)
    }

    pub fn remove_timer_notification(&mut self, timer_id: u32) -> bool {
        remove_timer_info(&mut self.pending, &mut self.rt_queue, timer_id)
    }

    /// Clear a signal from the pending set.
    /// Removes all queued instances (RT or standard sigqueue metadata).
    pub fn clear_pending(&mut self, signum: u32) {
        if signum > 0 && signum < NSIG {
            self.pending &= !sig_bit(signum);
            self.rt_queue.retain(|e| e.signum != signum);
        }
    }

    /// Consume one instance of a pending signal (for sigwaitinfo/sigtimedwait).
    /// Unlike dequeue(), this works on any pending signal regardless of blocked mask.
    /// For RT signals, removes one queued instance; clears pending bit only when
    /// no more instances remain. For standard signals, clears the pending bit.
    /// Returns (si_value, si_code) of the consumed signal instance.
    pub fn consume_one(&mut self, signum: u32) -> PendingSignalInfo {
        consume_pending_info(&mut self.pending, &mut self.rt_queue, signum)
    }

    /// Check if a signal is blocked.
    pub fn is_blocked(&self, signum: u32) -> bool {
        if signum >= 65 {
            return false;
        }
        (self.blocked & sig_bit(signum)) != 0
    }

    /// Get the set of pending, unblocked signals.
    pub fn deliverable(&self) -> u64 {
        self.pending & !self.blocked
    }

    /// Peek at the lowest-numbered deliverable signal without removing it.
    pub fn peek_deliverable(&self) -> Option<u32> {
        let deliverable = self.pending & !self.blocked;
        if deliverable == 0 {
            return None;
        }
        let signum = deliverable.trailing_zeros() + 1;
        if signum >= 65 { None } else { Some(signum) }
    }

    /// Dequeue the lowest-numbered deliverable signal.
    /// Standard signals (1-31) are cleared from the pending bitmask.
    /// RT signals (32-63) are dequeued from the queue; the pending bit is
    /// only cleared when no more instances of that signal remain in the queue.
    /// Returns (signum, si_value, si_code). si_value and si_code are 0 for standard signals.
    pub fn dequeue(&mut self) -> Option<(u32, u64, i32)> {
        let deliverable = self.pending & !self.blocked;
        if deliverable == 0 {
            return None;
        }
        // trailing_zeros gives 0-based bit position; signal number = bit + 1
        let signum = deliverable.trailing_zeros() + 1;
        let info = self.consume_one(signum);
        Some((signum, info.si_value_bits, info.si_code))
    }

    /// Check if the next deliverable signal has SA_RESTART set.
    pub fn should_restart(&self) -> bool {
        use wasm_posix_shared::signal::SA_RESTART;
        let deliverable = self.pending & !self.blocked;
        if deliverable == 0 {
            return false;
        }
        let signum = deliverable.trailing_zeros() + 1; // 0-based bit → 1-based signal
        if signum >= 65 {
            return false;
        }
        (self.actions[signum as usize].flags & SA_RESTART) != 0
    }

    /// Reconstruct signal state from parts. Used by fork deserialization.
    /// Pending signals are cleared (per POSIX, child starts with no pending signals).
    pub fn from_parts(handlers: [SignalHandler; 65], blocked: u64) -> Self {
        let mut actions = [SignalAction::default(); 65];
        for (i, h) in handlers.iter().enumerate() {
            actions[i].handler = *h;
        }
        SignalState {
            readiness_generation: 0,
            actions,
            blocked,
            pending: 0,
            rt_queue: VecDeque::new(),
        }
    }

    /// Reconstruct signal state from full actions array (preserves flags/mask).
    pub fn from_actions(actions: [SignalAction; 65], blocked: u64) -> Self {
        SignalState {
            readiness_generation: 0,
            actions,
            blocked,
            pending: 0,
            rt_queue: VecDeque::new(),
        }
    }

    /// Reconstruct signal state for exec. Preserves pending signals (POSIX).
    pub fn from_parts_with_pending(
        handlers: [SignalHandler; 65],
        blocked: u64,
        pending: u64,
    ) -> Self {
        let mut actions = [SignalAction::default(); 65];
        for (i, h) in handlers.iter().enumerate() {
            actions[i].handler = *h;
        }
        // Reconstruct one queued instance for each preserved pending signal.
        let mut rt_queue = VecDeque::new();
        for sig in 1..SIGRTMAX_PLUS1 {
            if (pending & sig_bit(sig)) != 0 {
                rt_queue.push_back(RtSigEntry {
                    signum: sig,
                    si_value_bits: 0,
                    si_code: 0,
                    sender_pid: 0,
                    sender_uid: 0,
                    timer_id: None,
                });
            }
        }
        SignalState {
            readiness_generation: 0,
            actions,
            blocked,
            pending,
            rt_queue,
        }
    }

    /// Get the raw handlers array for serialization.
    pub fn handlers(&self) -> [SignalHandler; 65] {
        let mut handlers = [SignalHandler::Default; 65];
        for (i, a) in self.actions.iter().enumerate() {
            handlers[i] = a.handler;
        }
        handlers
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_posix_shared::signal::*;

    #[test]
    fn test_new_signal_state_all_default() {
        let state = SignalState::new();
        assert_eq!(state.get_handler(SIGINT), SignalHandler::Default);
        assert_eq!(state.pending, 0);
        assert_eq!(state.blocked, 0);
    }

    #[test]
    fn test_set_handler() {
        let mut state = SignalState::new();
        let old = state.set_handler(SIGINT, SignalHandler::Ignore).unwrap();
        assert_eq!(old, SignalHandler::Default);
        assert_eq!(state.get_handler(SIGINT), SignalHandler::Ignore);
    }

    #[test]
    fn test_cannot_change_sigkill_handler() {
        let mut state = SignalState::new();
        assert!(state.set_handler(SIGKILL, SignalHandler::Ignore).is_err());
    }

    #[test]
    fn test_cannot_change_sigstop_handler() {
        let mut state = SignalState::new();
        assert!(state.set_handler(SIGSTOP, SignalHandler::Ignore).is_err());
    }

    #[test]
    fn test_raise_and_pending() {
        let mut state = SignalState::new();
        assert!(!state.is_pending(SIGINT));
        state.raise(SIGINT);
        assert!(state.is_pending(SIGINT));
    }

    #[test]
    fn test_blocked_signals() {
        let mut state = SignalState::new();
        state.blocked = sig_bit(SIGINT);
        assert!(state.is_blocked(SIGINT));
        assert!(!state.is_blocked(SIGTERM));
    }

    #[test]
    fn test_deliverable_excludes_blocked() {
        let mut state = SignalState::new();
        state.raise(SIGINT);
        state.raise(SIGTERM);
        state.blocked = sig_bit(SIGINT);
        let d = state.deliverable();
        assert_eq!(d & sig_bit(SIGINT), 0); // blocked
        assert_ne!(d & sig_bit(SIGTERM), 0); // not blocked
    }

    #[test]
    fn test_default_actions() {
        assert_eq!(default_action(SIGINT), DefaultAction::Terminate);
        assert_eq!(default_action(SIGCHLD), DefaultAction::Ignore);
        assert_eq!(default_action(SIGCONT), DefaultAction::Continue);
        assert_eq!(default_action(SIGSTOP), DefaultAction::Stop);
        assert_eq!(default_action(SIGTSTP), DefaultAction::Stop);
        assert_eq!(default_action(SIGTTIN), DefaultAction::Stop);
        assert_eq!(default_action(SIGTTOU), DefaultAction::Stop);
    }

    #[test]
    fn stopped_process_retains_non_kill_signals_pending() {
        use crate::process::{Process, ProcessState, test_host::NoopHost};
        use wasm_posix_shared::wait::EVENT_STOPPED;

        let mut proc = Process::new(51);
        let mut host = NoopHost;
        assert!(proc.record_stop(SIGTSTP));
        assert!(proc.raise_signal(SIGTERM));

        deliver_pending_signals(&mut proc, &mut host);

        assert_eq!(proc.state, ProcessState::Stopped);
        assert!(proc.signals.is_pending(SIGTERM));
        assert_eq!(proc.wait_event.unwrap().event_mask, EVENT_STOPPED);
    }

    /// The calling thread's kernel log as `(level, ts_nsec, text)`.
    fn kernel_log() -> Vec<(u8, u64, alloc::string::String)> {
        crate::kmsg::with_ring(|ring| {
            (ring.oldest_seq()..ring.head_seq())
                .map(|seq| {
                    let record = ring.read_at(seq).unwrap();
                    (record.level, record.ts_nsec, alloc::string::String::from_utf8_lossy(record.text).into_owned())
                })
                .collect()
        })
    }

    #[test]
    fn process_death_by_signal_records_pid_and_signal() {
        use crate::kmsg::{reset_test_ring, LOG_INFO, LOG_WARNING};
        use crate::process::{Process, ProcessState};
        use crate::test_fixtures::ClockHost;

        // An ordinary termination is informational.
        reset_test_ring();
        crate::kmsg::with_ring(|ring| ring.set_clock_baseline(1_000_000_000));
        let mut proc = Process::new(52);
        let mut host = ClockHost::at(7, 250_000_000);
        assert!(proc.raise_signal(SIGTERM));
        deliver_pending_signals(&mut proc, &mut host);
        assert_eq!(proc.state, ProcessState::Exited);
        assert_eq!(kernel_log(), [(LOG_INFO, 6_250_000_000, "process 52 killed by signal 15 (SIGTERM)".into())]);

        // A fault in the program is a warning, and has its own rate limit.
        reset_test_ring();
        crate::kmsg::with_ring(|ring| ring.set_clock_baseline(1_000_000_000));
        let mut proc = Process::new(53);
        assert!(proc.raise_signal(11));
        deliver_pending_signals(&mut proc, &mut host);
        assert_eq!(kernel_log(), [(LOG_WARNING, 6_250_000_000, "process 53 killed by signal 11 (SIGSEGV)".into())]);

        // A real-time signal has a number and no name.
        reset_test_ring();
        let mut proc = Process::new(54);
        terminate_process_by_signal(&mut proc, &mut host, 40);
        assert_eq!(kernel_log()[0].2, "process 54 killed by signal 40");
    }

    #[test]
    fn a_host_reported_death_records_why_the_host_ended_the_process() {
        use crate::host_process_failure::{signal, SignalDeathDetail};
        use crate::kmsg::{reset_test_ring, LOG_INFO, LOG_WARNING};
        use crate::lock::AdvisoryLockManager;
        use crate::process::{Process, ProcessState};
        use crate::test_fixtures::ClockHost;
        use wasm_posix_shared::abi::HostProcessFailure;

        let mut host = ClockHost::at(7, 250_000_000);
        let mut locks = AdvisoryLockManager::new();

        // A refused Worker start dies of SIGKILL, and the log says why.
        reset_test_ring();
        crate::kmsg::with_ring(|ring| ring.set_clock_baseline(1_000_000_000));
        let mut proc = Process::new(61);
        let cause = HostProcessFailure::WorkerStartRefused;
        terminate_process_by_signal_with_locks(
            &mut proc, &mut locks, &mut host, signal(cause, None),
            Some(SignalDeathDetail::for_report(cause, None)),
        );
        assert_eq!(proc.state, ProcessState::Exited);
        assert_eq!(proc.exit_signal, SIGKILL);
        assert_eq!(kernel_log(), [(
            LOG_INFO,
            6_250_000_000,
            "process 61 killed by signal 9 (SIGKILL): the host could not start its Worker".into(),
        )]);

        // An engine trap names its own fault; the signal says it all.
        reset_test_ring();
        crate::kmsg::with_ring(|ring| ring.set_clock_baseline(1_000_000_000));
        let mut proc = Process::new(62);
        let cause = HostProcessFailure::MemoryFault;
        terminate_process_by_signal_with_locks(
            &mut proc, &mut locks, &mut host, signal(cause, None),
            Some(SignalDeathDetail::for_report(cause, None)),
        );
        assert_eq!(kernel_log(), [(LOG_WARNING, 6_250_000_000, "process 62 killed by signal 11 (SIGSEGV)".into())]);

        // A process that already exited keeps the status it recorded.
        let mut proc = Process::new(63);
        terminate_process_by_signal(&mut proc, &mut host, SIGTERM);
        let cause = HostProcessFailure::WorkerLost;
        terminate_process_by_signal_with_locks(
            &mut proc, &mut locks, &mut host, signal(cause, None),
            Some(SignalDeathDetail::for_report(cause, None)),
        );
        assert_eq!(proc.exit_signal, SIGTERM);
    }

    #[test]
    fn signal_names_and_fault_signals_match_the_numbers_programs_see() {
        // The shared constants where there are any, musl's numbers where not.
        assert_eq!(signal_name(SIGHUP), Some("SIGHUP"));
        assert_eq!(signal_name(SIGKILL), Some("SIGKILL"));
        assert_eq!(signal_name(SIGTERM), Some("SIGTERM"));
        assert_eq!(signal_name(SIGCHLD), Some("SIGCHLD"));
        assert_eq!(signal_name(SIGWINCH), Some("SIGWINCH"));
        assert_eq!(signal_name(11), Some("SIGSEGV"));
        assert_eq!(signal_name(31), Some("SIGSYS"));
        assert_eq!((signal_name(0), signal_name(32), signal_name(64)), (None, None, None));
        for signum in [SIGILL, SIGTRAP, SIGBUS, SIGFPE, 11, 31] {
            assert!(is_fault_signal(signum), "{signum}");
        }
        for signum in [SIGHUP, SIGINT, SIGABRT, SIGKILL, SIGPIPE, SIGTERM, 40] {
            assert!(!is_fault_signal(signum), "{signum}");
        }
    }

    #[test]
    fn a_death_by_sigpipe_is_not_recorded_so_it_cannot_hide_a_real_kill() {
        use crate::process::{Process, ProcessState};
        use crate::test_fixtures::ClockHost;

        // `yes | head` ends in SIGPIPE every time: routine, and not worth a
        // record. The reason it must be excluded is the rate limiter: the
        // "other signals" site has a burst of KMSG_RATE_BURST per window, and
        // routine deaths would spend it, after which a real SIGTERM or SIGKILL
        // from the same site would be dropped.
        crate::kmsg::reset_test_ring();
        let mut host = ClockHost::at(1, 0);
        for pid in 0..(crate::kmsg::KMSG_RATE_BURST * 3) {
            let mut proc = Process::new(100 + pid);
            terminate_process_by_signal(&mut proc, &mut host, SIGPIPE);
            assert_eq!(proc.state, ProcessState::Exited);
            assert_eq!(proc.exit_signal, SIGPIPE, "the death itself is untouched");
        }
        assert!(kernel_log().is_empty());

        let mut victim = Process::new(7);
        terminate_process_by_signal(&mut victim, &mut host, SIGTERM);
        terminate_process_by_signal(&mut Process::new(8), &mut host, SIGKILL);
        let log = kernel_log();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(log[0].2.starts_with("process 7 killed by signal 15"));
    }

    #[test]
    fn a_signal_that_does_not_kill_records_nothing_and_a_death_is_recorded_once() {
        use crate::process::Process;
        use crate::test_fixtures::ClockHost;

        crate::kmsg::reset_test_ring();
        let mut host = ClockHost::at(1, 0);
        // Ignored by default, stopped, and caught signals do not end the process.
        let mut proc = Process::new(55);
        assert!(proc.raise_signal(SIGCHLD));
        deliver_pending_signals(&mut proc, &mut host);
        assert!(proc.record_stop(SIGTSTP));
        deliver_pending_signals(&mut proc, &mut host);
        assert!(kernel_log().is_empty());
        // Killing a process that is already dead is not a second death.
        let mut dead = Process::new(56);
        terminate_process_by_signal(&mut dead, &mut host, SIGKILL);
        terminate_process_by_signal(&mut dead, &mut host, SIGKILL);
        assert_eq!(kernel_log().len(), 1);
    }

    #[test]
    fn a_death_is_still_a_death_when_the_clock_cannot_be_read() {
        use crate::process::{Process, ProcessState};
        use crate::test_fixtures::ClockHost;

        crate::kmsg::reset_test_ring();
        let mut host = ClockHost { monotonic: Err(wasm_posix_shared::Errno::EIO), clock_reads: 0 };
        let mut proc = Process::new(57);
        terminate_process_by_signal(&mut proc, &mut host, SIGKILL);
        assert_eq!(proc.state, ProcessState::Exited);
        assert_eq!(proc.exit_signal, SIGKILL);
        assert!(kernel_log().is_empty(), "no timestamp, so no record");
    }

    #[test]
    fn sigkill_terminates_a_stopped_process() {
        use crate::process::{Process, ProcessState, ThreadInfo, test_host::NoopHost};
        use wasm_posix_shared::wait::{CLD_KILLED, EVENT_EXITED};

        let mut proc = Process::new(52);
        let mut host = NoopHost;
        assert!(proc.record_stop(SIGTSTP));
        proc.add_thread(ThreadInfo::new(99, 0, 0, 0));
        assert!(proc.raise_for_thread(99, SIGKILL));

        deliver_pending_signals(&mut proc, &mut host);

        assert_eq!(proc.state, ProcessState::Exited);
        assert!(!proc.signal_pending_anywhere(SIGKILL));
        let event = proc.wait_event.unwrap();
        assert_eq!(event.event_mask, EVENT_EXITED);
        assert_eq!(event.si_code, CLD_KILLED);
        assert_eq!(event.si_status, SIGKILL as i32);
    }

    #[test]
    fn exact_target_delivery_never_uses_a_foreign_ambient_tid() {
        use crate::lock::AdvisoryLockManager;
        use crate::process::{Process, ProcessState, ThreadInfo, test_host::NoopHost};

        let mut proc = Process::new(60);
        proc.signals.blocked = sig_bit(SIGTERM);
        proc.add_thread(ThreadInfo::new(61, 0, 0, 0));
        assert_eq!(proc.pick_thread_for_shared_signal(SIGTERM), Some(61));
        assert!(proc.raise_signal(SIGTERM));

        let mut locks = AdvisoryLockManager::new();
        let mut host = NoopHost;
        assert_eq!(
            deliver_pending_signals_for_tid_with_locks(&mut proc, &mut locks, &mut host, 70,),
            Err(Errno::ESRCH),
        );
        assert_eq!(proc.state, ProcessState::Running);
        assert!(proc.signals.is_pending(SIGTERM));

        deliver_pending_signals_for_tid_with_locks(&mut proc, &mut locks, &mut host, 61).unwrap();
        assert_eq!(proc.state, ProcessState::Exited);
    }

    #[test]
    fn test_from_parts_clears_pending() {
        let handlers = [SignalHandler::Default; 65];
        let state = SignalState::from_parts(handlers, 0x0000_0004);
        assert_eq!(state.blocked, 0x0000_0004);
        assert_eq!(state.pending, 0); // always cleared for fork
    }

    #[test]
    fn test_from_parts_with_pending_preserves_pending() {
        let handlers = [SignalHandler::Default; 65];
        let state = SignalState::from_parts_with_pending(handlers, 0x0000_0004, 0x0000_0008);
        assert_eq!(state.blocked, 0x0000_0004);
        assert_eq!(state.pending, 0x0000_0008);
    }

    #[test]
    fn test_dequeue_returns_lowest_signal() {
        let mut state = SignalState::new();
        state.raise(SIGTERM); // 15
        state.raise(SIGINT); // 2
        state.raise(SIGUSR1); // 10
        // Should dequeue lowest first (SIGINT=2)
        assert_eq!(state.dequeue(), Some((SIGINT, 0, 0)));
        assert_eq!(state.dequeue(), Some((SIGUSR1, 0, 0)));
        assert_eq!(state.dequeue(), Some((SIGTERM, 0, 0)));
        assert_eq!(state.dequeue(), None);
    }

    #[test]
    fn test_dequeue_returns_none_when_empty() {
        let mut state = SignalState::new();
        assert_eq!(state.dequeue(), None);
    }

    #[test]
    fn test_dequeue_clears_from_pending() {
        let mut state = SignalState::new();
        state.raise(SIGINT);
        assert!(state.is_pending(SIGINT));
        let sig = state.dequeue();
        assert_eq!(sig, Some((SIGINT, 0, 0)));
        assert!(!state.is_pending(SIGINT));
    }

    #[test]
    fn test_dequeue_skips_blocked_signals() {
        let mut state = SignalState::new();
        state.raise(SIGINT); // 2 - blocked
        state.raise(SIGTERM); // 15 - not blocked
        state.blocked = sig_bit(SIGINT);
        // Should skip SIGINT and return SIGTERM
        assert_eq!(state.dequeue(), Some((SIGTERM, 0, 0)));
        // SIGINT is still pending
        assert!(state.is_pending(SIGINT));
        // No more deliverable
        assert_eq!(state.dequeue(), None);
    }

    #[test]
    fn test_handlers_accessor() {
        let mut state = SignalState::new();
        state.set_handler(SIGINT, SignalHandler::Ignore).unwrap();
        let handlers = state.handlers();
        assert_eq!(handlers[SIGINT as usize], SignalHandler::Ignore);
        assert_eq!(handlers[SIGTERM as usize], SignalHandler::Default);
    }

    #[test]
    fn test_set_action() {
        let mut state = SignalState::new();
        let action = SignalAction {
            handler: SignalHandler::Handler(42),
            flags: wasm_posix_shared::signal::SA_RESTART,
            mask: 0x04,
        };
        let old = state.set_action(SIGINT, action).unwrap();
        assert_eq!(old.handler, SignalHandler::Default);
        assert_eq!(old.flags, 0);

        let current = state.get_action(SIGINT);
        assert_eq!(current.flags, wasm_posix_shared::signal::SA_RESTART);
        assert_eq!(current.mask, 0x04);
    }

    #[test]
    fn test_exec_resets_action_metadata_and_preserves_only_ignore() {
        let mut state = SignalState::new();
        state
            .set_action(
                SIGINT,
                SignalAction {
                    handler: SignalHandler::Handler(42),
                    flags: wasm_posix_shared::signal::SA_RESTART,
                    mask: 0x04,
                },
            )
            .unwrap();
        state
            .set_action(
                SIGTERM,
                SignalAction {
                    handler: SignalHandler::Ignore,
                    flags: wasm_posix_shared::signal::SA_RESTART,
                    mask: 0x08,
                },
            )
            .unwrap();
        state.actions[wasm_posix_shared::signal::SIGCHLD as usize] = SignalAction {
            handler: SignalHandler::Default,
            flags: wasm_posix_shared::signal::SA_NOCLDWAIT,
            mask: 0x10,
        };

        state.reset_dispositions_for_exec();

        let caught = state.get_action(SIGINT);
        assert!(matches!(caught.handler, SignalHandler::Default));
        assert_eq!(caught.flags, 0);
        assert_eq!(caught.mask, 0);

        let ignored = state.get_action(SIGTERM);
        assert!(matches!(ignored.handler, SignalHandler::Ignore));
        assert_eq!(ignored.flags, 0);
        assert_eq!(ignored.mask, 0);

        let defaulted = state.get_action(wasm_posix_shared::signal::SIGCHLD);
        assert!(matches!(defaulted.handler, SignalHandler::Default));
        assert_eq!(defaulted.flags, 0);
        assert_eq!(defaulted.mask, 0);
    }

    #[test]
    fn test_set_action_cannot_change_sigkill() {
        let mut state = SignalState::new();
        let action = SignalAction {
            handler: SignalHandler::Ignore,
            flags: 0,
            mask: 0,
        };
        assert!(state.set_action(SIGKILL, action).is_err());
    }

    #[test]
    fn test_should_restart() {
        let mut state = SignalState::new();
        let action = SignalAction {
            handler: SignalHandler::Handler(10),
            flags: wasm_posix_shared::signal::SA_RESTART,
            mask: 0,
        };
        state.set_action(SIGINT, action).unwrap();
        state.raise(SIGINT);
        assert!(state.should_restart());
    }

    #[test]
    fn test_should_not_restart_without_flag() {
        let mut state = SignalState::new();
        state
            .set_handler(SIGINT, SignalHandler::Handler(10))
            .unwrap();
        state.raise(SIGINT);
        assert!(!state.should_restart());
    }

    #[test]
    fn test_should_restart_no_pending() {
        let state = SignalState::new();
        assert!(!state.should_restart());
    }

    #[test]
    fn test_sig_ign_discards_pending() {
        let mut state = SignalState::new();
        state.raise(SIGUSR1);
        assert!(state.is_pending(SIGUSR1));
        state.set_handler(SIGUSR1, SignalHandler::Ignore).unwrap();
        assert!(!state.is_pending(SIGUSR1));
    }

    #[test]
    fn test_sig_ign_discards_new_generation_even_while_blocked() {
        let mut state = SignalState::new();
        state.blocked = sig_bit(SIGUSR1);
        state.set_handler(SIGUSR1, SignalHandler::Ignore).unwrap();

        assert!(state.raise(SIGUSR1));
        assert!(!state.is_pending(SIGUSR1));
    }

    #[test]
    fn test_blocked_default_ignored_signal_stays_pending() {
        let mut state = SignalState::new();
        state.blocked = sig_bit(SIGCHLD);

        assert!(state.raise(SIGCHLD));
        assert!(state.is_pending(SIGCHLD));
    }

    #[test]
    fn test_unblocked_default_ignored_signal_is_discarded() {
        let mut state = SignalState::new();

        assert!(state.raise(SIGCHLD));
        assert!(!state.is_pending(SIGCHLD));
    }

    #[test]
    fn test_sig_dfl_discards_pending_for_ignored_signal() {
        // SIGCHLD default action is Ignore, so SIG_DFL should discard pending
        let mut state = SignalState::new();
        state
            .set_handler(SIGCHLD, SignalHandler::Handler(42))
            .unwrap();
        state.raise(SIGCHLD);
        assert!(state.is_pending(SIGCHLD));
        state.set_handler(SIGCHLD, SignalHandler::Default).unwrap();
        assert!(!state.is_pending(SIGCHLD));
    }

    #[test]
    fn test_sig_dfl_keeps_pending_for_terminate_signal() {
        // SIGUSR1 default action is Terminate, so SIG_DFL should NOT discard
        let mut state = SignalState::new();
        state.raise(SIGUSR1);
        assert!(state.is_pending(SIGUSR1));
        state.set_handler(SIGUSR1, SignalHandler::Default).unwrap();
        assert!(state.is_pending(SIGUSR1));
    }

    #[test]
    fn test_sig_ign_discards_rt_queue() {
        let mut state = SignalState::new();
        state.raise_with_value(SIGRTMIN, 42);
        state.raise_with_value(SIGRTMIN, 43);
        assert!(state.is_pending(SIGRTMIN));
        state.set_handler(SIGRTMIN, SignalHandler::Ignore).unwrap();
        assert!(!state.is_pending(SIGRTMIN));
        assert_eq!(state.dequeue(), None);
    }

    #[test]
    fn test_timer_notifications_are_queued_per_timer() {
        let mut state = SignalState::new();
        state.raise_timer(SIGUSR1, 41, 3);
        state.raise_timer(SIGUSR1, 42, 4);

        let first = state.consume_one(SIGUSR1);
        assert_eq!(first.si_code, -2);
        assert_eq!(first.si_value_bits, 41);
        assert_eq!(first.timer_id, Some(3));
        assert!(state.is_pending(SIGUSR1));

        let second = state.consume_one(SIGUSR1);
        assert_eq!(second.si_code, -2);
        assert_eq!(second.si_value_bits, 42);
        assert_eq!(second.timer_id, Some(4));
        assert!(!state.is_pending(SIGUSR1));
    }

    #[test]
    fn test_removing_one_timer_preserves_other_pending_notification() {
        let mut state = SignalState::new();
        state.raise_timer(SIGUSR1, 41, 3);
        state.raise_timer(SIGUSR1, 42, 4);

        assert!(state.remove_timer_notification(3));
        assert!(state.is_pending(SIGUSR1));
        let remaining = state.consume_one(SIGUSR1);
        assert_eq!(remaining.timer_id, Some(4));
        assert_eq!(remaining.si_value_bits, 42);
        assert!(!state.is_pending(SIGUSR1));
    }

    #[test]
    fn test_timer_and_sigqueue_metadata_do_not_collide() {
        let mut state = SignalState::new();
        state.raise_timer(SIGUSR1, 41, 3);
        state.raise_with_value(SIGUSR1, 99);

        let timer = state.consume_one(SIGUSR1);
        assert_eq!(timer.timer_id, Some(3));
        assert_eq!(timer.si_code, -2);
        assert_eq!(timer.si_value_bits, 41);
        assert!(state.is_pending(SIGUSR1));

        let queued = state.consume_one(SIGUSR1);
        assert_eq!(queued.timer_id, None);
        assert_eq!(queued.si_code, -1);
        assert_eq!(queued.si_value_bits, 99);
        assert!(!state.is_pending(SIGUSR1));
    }

    #[test]
    fn test_removing_timer_preserves_plain_standard_signal() {
        let mut state = SignalState::new();
        state.raise_timer(SIGUSR1, 41, 3);
        state.raise(SIGUSR1);

        assert!(state.remove_timer_notification(3));
        assert!(state.is_pending(SIGUSR1));
        let plain = state.consume_one(SIGUSR1);
        assert_eq!(plain.timer_id, None);
        assert_eq!(plain.si_code, 0);
        assert_eq!(plain.si_value_bits, 0);
        assert!(!state.is_pending(SIGUSR1));
    }

    #[test]
    fn test_block_raise_ignore_unignore_unblock() {
        // Mimics sortix signal/block-raise-ignore-unignore-unblock test
        let mut state = SignalState::new();
        state.blocked = sig_bit(SIGUSR1);
        state.raise(SIGUSR1);
        assert!(state.is_pending(SIGUSR1));
        // SIG_IGN discards pending
        state.set_handler(SIGUSR1, SignalHandler::Ignore).unwrap();
        assert!(!state.is_pending(SIGUSR1));
        // Set a handler — no pending signal to deliver
        state
            .set_handler(SIGUSR1, SignalHandler::Handler(42))
            .unwrap();
        state.blocked = 0;
        assert_eq!(state.deliverable(), 0);
    }

    fn stack_fault_process(pid: u32, flags: u32, alt: bool) -> crate::process::Process {
        let mut proc = crate::process::Process::new(pid);
        proc.signals.set_action(SIGSEGV, SignalAction {
            handler: SignalHandler::Handler(7), flags, mask: sig_bit(SIGUSR1),
        }).unwrap();
        if alt {
            proc.thread_signals_mut(pid).unwrap().alt_stack.replace(
                crate::process_wire::NativeSigaltstack { sp: 0x10000, flags: 0, size: 0x4000 });
        }
        proc
    }

    fn raise_stack_fault(proc: &mut crate::process::Process, may_catch: bool) {
        let mut locks = crate::lock::AdvisoryLockManager::new();
        let mut host = crate::process::test_host::NoopHost;
        let tid = proc.pid;
        request_stack_fault(proc, &mut locks, &mut host, tid, 0xfff0, may_catch);
    }

    #[test]
    fn a_stack_fault_runs_an_onstack_handler_on_the_tasks_alternate_stack() {
        let mut proc = stack_fault_process(60, SA_ONSTACK | 4 /* SA_SIGINFO */, true);
        assert!(proc.raise_signal(SIGUSR2));
        raise_stack_fault(&mut proc, true);

        // The synchronous fault comes before the pending asynchronous signal.
        let record = dequeue_caught_signal_for_task(&mut proc, &mut crate::lock::AdvisoryLockManager::new(), &mut crate::process::test_host::NoopHost, 60).unwrap().unwrap();
        assert_eq!((record.signum, record.handler, record.si_code), (SIGSEGV, 7, 1));
        assert_eq!((record.siginfo_word_1, record.siginfo_word_2), (0xfff0, 0));
        assert_eq!((record.alt_sp, record.alt_size), (0x10000, 0x4000));
        assert_eq!(proc.blocked_for(60), sig_bit(SIGSEGV) | sig_bit(SIGUSR1));
        let alt = &proc.thread_signals(60).unwrap().alt_stack;
        assert_eq!(alt.flags(), SS_ONSTACK);

        // siglongjmp retires the handler through rt_sigreturn.
        assert!(proc.return_from_caught_handler_for(60));
        assert_eq!(proc.thread_signals(60).unwrap().alt_stack.flags(), 0);
        assert!(proc.signals.is_pending(SIGUSR2));
    }

    #[test]
    fn a_stack_fault_that_cannot_reach_a_new_frame_kills_with_sigsegv() {
        use crate::process::ProcessState;

        let killed = |mut proc: crate::process::Process, may_catch: bool| {
            raise_stack_fault(&mut proc, may_catch);
            assert_eq!((proc.state, proc.exit_signal), (ProcessState::Exited, SIGSEGV));
        };
        // A handler without SA_ONSTACK would need the exhausted stack.
        killed(stack_fault_process(61, 0, true), true);
        // SA_ONSTACK without an alternate stack.
        killed(stack_fault_process(62, SA_ONSTACK, false), true);
        // The alternate stack is already in use by another handler.
        let mut busy = stack_fault_process(63, SA_ONSTACK, true);
        busy.thread_signals_mut(63).unwrap().alt_stack.enter(1, SA_ONSTACK);
        killed(busy, true);
        // A blocked synchronous fault cannot be deferred.
        let mut blocked = stack_fault_process(64, SA_ONSTACK, true);
        blocked.signals.blocked = sig_bit(SIGSEGV);
        killed(blocked, true);
        // The handler returned, so the trampoline asks for the default action.
        killed(stack_fault_process(65, SA_ONSTACK, true), false);
        // Default and ignored dispositions both terminate a synchronous fault.
        let mut ignored = crate::process::Process::new(66);
        ignored.signals.set_handler(SIGSEGV, SignalHandler::Ignore).unwrap();
        killed(ignored, true);
        killed(crate::process::Process::new(67), true);
    }

    /// A process whose SIGUSR1 handler has `flags` and blocks SIGUSR2,
    /// running with SIGINT blocked, with one SIGUSR1 delivered.
    fn delivered_usr1(pid: u32, flags: u32) -> Process {
        let mut proc = Process::new(pid);
        proc.signals.set_action(SIGUSR1, SignalAction {
            handler: SignalHandler::Handler(9), flags, mask: sig_bit(SIGUSR2),
        }).unwrap();
        proc.signals.blocked = sig_bit(SIGINT);
        assert!(proc.raise_signal(SIGUSR1));
        deliver_usr1(&mut proc);
        proc
    }

    fn deliver_usr1(proc: &mut Process) {
        let pid = proc.pid;
        let record = dequeue_caught_signal_for_task(
            proc, &mut crate::lock::AdvisoryLockManager::new(),
            &mut crate::process::test_host::NoopHost, pid,
        ).unwrap().unwrap();
        assert_eq!(record.signum, SIGUSR1);
    }

    fn interrupted(nr: u32) -> HandlerEnding {
        HandlerEnding::Returned(Some(crate::syscall_restart::InterruptedCall {
            nr, a1: 0, a2: 0, a4_nonzero: false,
        }))
    }

    const READ: u32 = wasm_posix_shared::Syscall::Read as u32;
    const CONNECT: u32 = wasm_posix_shared::Syscall::Connect as u32;

    #[test]
    fn a_returning_handler_restores_its_mask_and_restarts_only_what_sa_restart_covers() {
        let handler_mask = sig_bit(SIGINT) | sig_bit(SIGUSR1) | sig_bit(SIGUSR2);
        let mut proc = delivered_usr1(70, SA_RESTART);
        assert_eq!(proc.blocked_for(70), handler_mask);
        assert!(proc.end_caught_handler_for(70, interrupted(READ)));
        assert_eq!(proc.blocked_for(70), sig_bit(SIGINT));
        assert_eq!(proc.caught_handler_depth_for(70), 0);

        // POSIX gives connect its own rule: EINTR, connection in progress.
        let mut proc = delivered_usr1(71, SA_RESTART);
        assert!(!proc.end_caught_handler_for(71, interrupted(CONNECT)));
        assert_eq!(proc.blocked_for(71), sig_bit(SIGINT));

        // A signal taken after a call that completed restarts nothing.
        let mut proc = delivered_usr1(72, SA_RESTART);
        assert!(!proc.end_caught_handler_for(72, HandlerEnding::Returned(None)));
        assert_eq!(proc.blocked_for(72), sig_bit(SIGINT));

        // Without SA_RESTART the call reports EINTR.
        let mut proc = delivered_usr1(73, 0);
        assert!(!proc.end_caught_handler_for(73, interrupted(READ)));
        assert_eq!(proc.blocked_for(73), sig_bit(SIGINT));
    }

    #[test]
    fn a_suppressed_delivery_does_not_restart() {
        let mut proc = delivered_usr1(74, SA_RESTART);
        assert!(proc.suppress_restart_for(74));
        assert!(!proc.suppress_restart_for(74));
        assert!(!proc.end_caught_handler_for(74, interrupted(READ)));
        assert_eq!(proc.blocked_for(74), sig_bit(SIGINT));
    }

    #[test]
    fn an_abandoned_handler_keeps_its_mask_and_never_restarts() {
        let handler_mask = sig_bit(SIGINT) | sig_bit(SIGUSR1) | sig_bit(SIGUSR2);
        let mut proc = delivered_usr1(75, SA_RESTART);
        assert!(!proc.end_caught_handler_for(75, HandlerEnding::Abandoned));
        assert_eq!(proc.blocked_for(75), handler_mask);
        assert_eq!(proc.caught_handler_depth_for(75), 0);
        assert!(proc.thread_signals(75).unwrap().handler_frames.is_empty());
        // With no frame left, a stray return changes nothing.
        assert!(!proc.end_caught_handler_for(75, interrupted(READ)));
        assert_eq!(proc.blocked_for(75), handler_mask);
    }

    #[test]
    fn nested_handlers_restore_each_frames_mask() {
        let mut proc = delivered_usr1(76, SA_RESTART | SA_NODEFER);
        let outer_mask = proc.blocked_for(76);
        assert_eq!(outer_mask, sig_bit(SIGINT) | sig_bit(SIGUSR2));
        assert!(proc.raise_signal(SIGUSR1));
        deliver_usr1(&mut proc);
        assert_eq!(proc.caught_handler_depth_for(76), 2);
        assert!(!proc.end_caught_handler_for(76, HandlerEnding::Returned(None)));
        assert_eq!(proc.blocked_for(76), outer_mask);
        assert!(proc.end_caught_handler_for(76, interrupted(READ)));
        assert_eq!(proc.blocked_for(76), sig_bit(SIGINT));
    }

    #[test]
    fn an_interrupted_mask_wait_ends_unless_it_restarts() {
        use wasm_posix_shared::abi::extended_syscalls::{SYS_PPOLL, SYS_PSELECT6};
        let wait_mask = sig_bit(SIGINT) | sig_bit(SIGTERM);
        let start = |pid: u32, kind: SignalMaskWaitKind| {
            let mut proc = Process::new(pid);
            proc.signals.set_action(SIGUSR1, SignalAction {
                handler: SignalHandler::Handler(9), flags: SA_RESTART, mask: 0,
            }).unwrap();
            proc.signals.blocked = sig_bit(SIGUSR1) | sig_bit(SIGINT);
            proc.enter_signal_mask_wait_for(pid, kind, wait_mask);
            assert!(proc.raise_signal(SIGUSR1));
            deliver_usr1(&mut proc);
            proc
        };

        // ppoll restarts under SA_RESTART with the wait's mask still in
        // place, and its retry continues the same wait.
        let mut proc = start(77, SignalMaskWaitKind::Ppoll);
        assert!(proc.end_caught_handler_for(77, interrupted(SYS_PPOLL)));
        assert_eq!(proc.blocked_for(77), wait_mask);
        assert_eq!(proc.mask_wait_depth_for(77), 1);
        proc.enter_signal_mask_wait_for(77, SignalMaskWaitKind::Ppoll, wait_mask);
        assert_eq!(proc.mask_wait_depth_for(77), 1);
        assert!(proc.finish_signal_mask_wait_for(77, SignalMaskWaitKind::Ppoll));
        assert_eq!(proc.blocked_for(77), sig_bit(SIGUSR1) | sig_bit(SIGINT));

        // pselect reports EINTR: the wait is over and its caller's mask
        // returns.
        let mut proc = start(78, SignalMaskWaitKind::Pselect);
        assert!(!proc.end_caught_handler_for(78, interrupted(SYS_PSELECT6)));
        assert_eq!(proc.blocked_for(78), sig_bit(SIGUSR1) | sig_bit(SIGINT));
        assert_eq!(proc.mask_wait_depth_for(78), 0);

        // An abandoned handler discards the wait without exposing the
        // caller's mask; siglongjmp installs the mask it saved.
        let mut proc = start(79, SignalMaskWaitKind::Ppoll);
        let handler_mask = proc.blocked_for(79);
        assert!(!proc.end_caught_handler_for(79, HandlerEnding::Abandoned));
        assert_eq!(proc.blocked_for(79), handler_mask);
        assert_eq!(proc.mask_wait_depth_for(79), 0);
    }

    #[test]
    fn caught_signals_honor_sa_resethand_and_sa_nodefer() {
        let mut proc = crate::process::Process::new(68);
        proc.signals.set_action(SIGUSR1, SignalAction {
            handler: SignalHandler::Handler(9), flags: SA_RESETHAND | SA_NODEFER, mask: 0,
        }).unwrap();
        assert!(proc.raise_signal(SIGUSR1));
        let record = dequeue_caught_signal_for_task(&mut proc, &mut crate::lock::AdvisoryLockManager::new(), &mut crate::process::test_host::NoopHost, 68).unwrap().unwrap();
        assert_eq!(record.handler, 9);
        assert_eq!(proc.signals.get_handler(SIGUSR1), SignalHandler::Default);
        assert_eq!(proc.blocked_for(68), 0);
    }

    #[test]
    fn dequeue_has_work_exactly_when_a_dequeue_would_act() {
        let dequeue = |proc: &mut crate::process::Process| {
            dequeue_caught_signal_for_task(
                proc,
                &mut crate::lock::AdvisoryLockManager::new(),
                &mut crate::process::test_host::NoopHost,
                proc.pid,
            ).unwrap()
        };
        let mut proc = crate::process::Process::new(69);
        proc.signals.set_action(SIGUSR1, SignalAction {
            handler: SignalHandler::Handler(9), flags: 0, mask: 0,
        }).unwrap();

        // Nothing pending: the hosts skip the dequeue, which would find nothing.
        assert!(!caught_signal_dequeue_has_work(&proc, 69));
        assert!(dequeue(&mut proc).is_none());

        // A blocked signal stays pending and is not work.
        proc.signals.blocked = sig_bit(SIGUSR1);
        assert!(proc.raise_signal(SIGUSR1));
        assert!(!caught_signal_dequeue_has_work(&proc, 69));
        assert!(dequeue(&mut proc).is_none());
        assert!(proc.signals.is_pending(SIGUSR1));

        // Unblocked, it is delivered.
        proc.signals.blocked = 0;
        assert!(caught_signal_dequeue_has_work(&proc, 69));
        assert_eq!(dequeue(&mut proc).unwrap().signum, SIGUSR1);
        assert!(proc.return_from_caught_handler_for(69));

        // A signal whose default action is to ignore is never deliverable,
        // so neither the check nor the dequeue sees it.
        assert!(proc.raise_signal(SIGCHLD));
        assert!(!caught_signal_dequeue_has_work(&proc, 69));
        assert!(dequeue(&mut proc).is_none());

        // A terminating default action returns no record, but the dequeue
        // must still run to apply it.
        let mut doomed = crate::process::Process::new(71);
        assert!(doomed.raise_signal(SIGTERM));
        assert!(caught_signal_dequeue_has_work(&doomed, 71));
        assert!(dequeue(&mut doomed).is_none());
        assert_eq!(doomed.exit_signal, SIGTERM);

        // A pending stack fault is work even with every signal blocked.
        let mut fault = stack_fault_process(70, SA_ONSTACK, true);
        raise_stack_fault(&mut fault, true);
        fault.signals.blocked = !0;
        assert!(caught_signal_dequeue_has_work(&fault, 70));
        assert_eq!(dequeue(&mut fault).unwrap().signum, SIGSEGV);
    }
}
