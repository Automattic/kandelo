//! Signal numbers on the wire are Kandelo's (Linux's generic numbering,
//! `crates/shared` `signal`). The shim maps them to and from the numbering
//! of the system it runs on, which differs on macOS, where its tests also
//! run.

/// `(Kandelo number, native number)` for every signal the shim relays or
/// may re-raise.
const TABLE: &[(u32, libc::c_int)] = &[
    (1, libc::SIGHUP),
    (2, libc::SIGINT),
    (3, libc::SIGQUIT),
    (4, libc::SIGILL),
    (5, libc::SIGTRAP),
    (6, libc::SIGABRT),
    (7, libc::SIGBUS),
    (8, libc::SIGFPE),
    (9, libc::SIGKILL),
    (10, libc::SIGUSR1),
    (11, libc::SIGSEGV),
    (12, libc::SIGUSR2),
    (13, libc::SIGPIPE),
    (14, libc::SIGALRM),
    (15, libc::SIGTERM),
    (17, libc::SIGCHLD),
    (18, libc::SIGCONT),
    (19, libc::SIGSTOP),
    (20, libc::SIGTSTP),
    (21, libc::SIGTTIN),
    (22, libc::SIGTTOU),
    (24, libc::SIGXCPU),
    (25, libc::SIGXFSZ),
    (26, libc::SIGVTALRM),
    (27, libc::SIGPROF),
    (28, libc::SIGWINCH),
    (31, libc::SIGSYS),
];

/// The signals a shim passes on to its guest program. SIGWINCH is not among
/// them: it becomes a `RESIZE` when standard input is a terminal.
pub const RELAYED: &[libc::c_int] = &[
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGTERM,
];

pub fn to_kandelo(native: libc::c_int) -> Option<u32> {
    TABLE.iter().find(|(_, n)| *n == native).map(|(k, _)| *k)
}

pub fn to_native(kandelo: u32) -> Option<libc::c_int> {
    TABLE.iter().find(|(k, _)| *k == kandelo).map(|(_, n)| *n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_relayed_signal_has_a_kandelo_number() {
        for &signal in RELAYED {
            let kandelo = to_kandelo(signal).unwrap();
            assert_eq!(to_native(kandelo), Some(signal));
        }
        assert_eq!(to_kandelo(libc::SIGTERM), Some(15));
        assert_eq!(to_kandelo(libc::SIGUSR1), Some(10));
        assert_eq!(to_native(28), Some(libc::SIGWINCH));
    }
}
