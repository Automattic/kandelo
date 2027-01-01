use super::launching_tests::NoLaunches;
use super::*;
use alloc::{vec, vec::Vec};

struct Host {
    control: ProgramControl,
    /// Timers that run: the memory, the number, how long.
    timers: Vec<(u64, u32, u32)>,
    make: Vec<u64>,
    refused: Vec<(u64, u32)>,
}

impl Host {
    fn new(memories: u32, pages: u32) -> Self {
        let mut host =
            Self { control: ProgramControl::new(), timers: vec![], make: vec![], refused: vec![] };
        host.tell(fact::MEMORY_LIMITS, 0, memories, pages);
        host
    }

    fn tell(&mut self, kind: u32, program: u64, a: u32, b: u32) {
        if kind == fact::ENDED {
            self.control.runs(program, 0);
        }
        let mut effects = Vec::new();
        self.control.report(&mut NoLaunches::default(), &[Record { kind, program, a, b, ..Record::default() }], &mut effects).unwrap();
        for done in effects {
            match done.kind {
                effect::SET_TIMER => {
                    self.timers.retain(|timer| timer.0 != done.program);
                    self.timers.push((done.program, done.a, done.b));
                }
                effect::MAKE_MEMORY => self.make.push(done.program),
                effect::REFUSE_MEMORY => self.refused.push((done.program, done.a)),
                _ => {}
            }
        }
    }

    fn made(&mut self) -> Vec<u64> {
        core::mem::take(&mut self.make)
    }

    fn refusals(&mut self) -> Vec<(u64, u32)> {
        core::mem::take(&mut self.refused)
    }

    /// Start `program` with `pages` pages.
    fn start(&mut self, program: u64, pages: u32) {
        self.tell(fact::MEMORY_WANTED, program, pages, 0);
        assert_eq!(self.made(), [program]);
        self.tell(fact::MEMORY_MADE, program, pages, 0);
    }

    fn end(&mut self, program: u64, pages: u32) {
        self.tell(fact::MEMORY_ENDED, program, pages, 0);
    }

    fn expire(&mut self, program: u64) -> u32 {
        let at = self.timers.iter().position(|timer| timer.0 == program).unwrap();
        let (_, number, milliseconds) = self.timers.remove(at);
        self.tell(fact::TIMER, program, number, 0);
        milliseconds
    }
}

const ENOMEM: u32 = Errno::ENOMEM as u32;
const EAGAIN: u32 = Errno::EAGAIN as u32;

#[test]
fn programs_get_memory_until_the_computer_has_no_more() {
    let mut host = Host::new(3, 100);
    host.start(1, 40);
    host.start(2, 40);
    host.tell(fact::MEMORY_WANTED, 3, 21, 80);
    assert_eq!(host.refusals(), [(3, ENOMEM)]);
    // The programs have grown since.
    host.tell(fact::MEMORY_WANTED, 4, 20, 81);
    assert_eq!(host.refusals(), [(4, ENOMEM)]);
    host.tell(fact::MEMORY_WANTED, 5, 10, 80);
    // One that is being made counts.
    host.tell(fact::MEMORY_WANTED, 6, 1, 80);
    assert_eq!((host.made(), host.refusals()), (vec![5], vec![(6, ENOMEM)]));
}

/// Bring `program`, whose Worker is gone, to where the kernel has asked for
/// its memory.
fn gives_up(host: &mut Host, program: u64) {
    host.tell(fact::ENDED, program, reason::ABANDONED, 0);
    host.tell(fact::DETACHED, program, detached::DONE, 0);
    host.tell(fact::VIEWS_RELEASED, program, 1, 0);
}

#[test]
fn a_program_waits_for_the_memory_of_those_that_are_ending() {
    let mut host = Host::new(2, 100);
    host.start(1, 60);
    host.start(2, 40);
    host.tell(fact::ENDED, 11, reason::ABANDONED, 0);
    host.tell(fact::MEMORY_WANTED, 3, 60, 100);
    // It would fit once 2 ended, but 3 was first.
    host.tell(fact::MEMORY_WANTED, 4, 40, 100);
    assert_eq!((host.made(), host.refusals()), (vec![], vec![]));
    host.tell(fact::DETACHED, 11, detached::DONE, 0);
    host.tell(fact::VIEWS_RELEASED, 11, 1, 0);
    // The kernel has let go of it. The host has not done so yet.
    host.tell(fact::MEMORY_WANTED, 5, 1, 100);
    assert_eq!((host.made(), host.refusals()), (vec![], vec![]));
    host.tell(fact::MEMORY_ENDED, 1, 60, 0);
    assert_eq!(host.made(), [3]);
    host.tell(fact::MEMORY_MADE, 3, 60, 0);
    host.tell(fact::MEMORY_RELEASED, 11, 0, 0);
    assert_eq!((host.made(), host.refusals()), (vec![], vec![(4, ENOMEM), (5, ENOMEM)]));
    assert!(host.timers.iter().all(|timer| timer.0 == 1), "nothing waited for a time");
}

#[test]
fn a_program_that_ends_without_freeing_anything_ends_the_wait_too() {
    let mut host = Host::new(1, 100);
    host.start(1, 100);
    // A vfork child: its memory is its parent's.
    gives_up(&mut host, 11);
    host.tell(fact::MEMORY_WANTED, 2, 10, 100);
    assert!(host.refusals().is_empty());
    host.tell(fact::MEMORY_RELEASED, 11, 0, 0);
    assert_eq!(host.refusals(), [(2, ENOMEM)]);
}

#[test]
fn what_can_never_fit_is_refused_at_once() {
    let mut host = Host::new(10, 100);
    host.tell(fact::ENDED, 11, reason::ABANDONED, 0);
    host.tell(fact::MEMORY_WANTED, 1, 101, 0);
    host.tell(fact::MEMORY_WANTED, 2, 100, 0);
    assert_eq!((host.refusals(), host.made()), (vec![(1, ENOMEM)], vec![2]));
    host.tell(fact::MEMORY_WANTED, 3, 1, 0);
    host.tell(fact::MEMORY_WANTED, 4, 101, 0);
    assert_eq!((host.refusals(), host.made()), (vec![(4, ENOMEM)], vec![]));
}

#[test]
fn a_program_that_keeps_its_memory_is_not_waited_for() {
    let mut host = Host::new(1, 100);
    host.start(1, 100);
    host.tell(fact::ENDED, 11, reason::ABANDONED, 0);
    host.tell(fact::MEMORY_WANTED, 2, 10, 100);
    host.tell(fact::DETACHED, 11, detached::FAILED, 0);
    assert_eq!(host.refusals(), [(2, ENOMEM)]);
}

#[test]
fn an_engine_refusal_is_not_final_while_a_program_is_ending() {
    let mut host = Host::new(1000, 100_000);
    host.start(1, 1);
    gives_up(&mut host, 11);
    host.tell(fact::MEMORY_WANTED, 2, 1, 1);
    host.made();
    host.tell(fact::MEMORY_REFUSED, 2, 0, 0);
    assert!(host.refusals().is_empty());
    host.tell(fact::MEMORY_ENDED, 1, 1, 1);
    host.tell(fact::MEMORY_RELEASED, 11, 0, 0);
    assert_eq!(host.made(), [2]);
}

#[test]
fn what_could_not_be_made_leaves_its_room_to_others() {
    let mut host = Host::new(1, 100);
    host.tell(fact::MEMORY_WANTED, 1, 100, 0);
    assert_eq!(host.made(), [1]);
    host.tell(fact::MEMORY_UNWANTED, 1, 0, 0);
    host.start(2, 100);
    // Freed at once: nothing to wait for.
    host.tell(fact::MEMORY_ENDED, 2, 100, 1);
    host.start(3, 100);
    assert!(host.timers.is_empty());
}

#[test]
fn a_burst_of_ends_holds_new_programs_back_in_order() {
    let mut host = Host::new(1000, 100_000);
    for program in 1..=16 {
        host.start(program, 1);
    }
    for program in 1..=16 {
        host.end(program, 1);
    }
    host.tell(fact::MEMORY_WANTED, 21, 1, 0);
    host.tell(fact::MEMORY_WANTED, 20, 1, 0);
    // Whether the engine has collected them makes no difference.
    host.tell(fact::MEMORY_COLLECTED, 3, 0, 0);
    assert_eq!((host.made(), host.refusals()), (vec![], vec![]));
    assert_eq!(host.expire(1), 50);
    assert_eq!(host.made(), [20, 21]);
}

#[test]
fn large_memories_hold_new_programs_back_too() {
    let mut host = Host::new(1000, 100_000);
    host.start(1, 4096);
    host.end(1, 4096);
    host.tell(fact::MEMORY_WANTED, 2, 1, 0);
    assert!(host.made().is_empty());
    host.expire(1);
    assert_eq!(host.made(), [2]);
}

#[test]
fn a_program_that_waited_too_long_for_room_is_told_to_try_again() {
    let mut host = Host::new(1000, 100_000);
    host.start(1, 4096);
    host.end(1, 4096);
    host.tell(fact::MEMORY_WANTED, 2, 1, 0);
    assert_eq!(host.expire(2), 250);
    assert_eq!(host.refusals(), [(2, EAGAIN)]);
}

#[test]
fn a_refusal_by_the_engine_is_final_only_when_nothing_is_left_to_collect() {
    let mut host = Host::new(1000, 100_000);
    host.start(1, 1);
    host.tell(fact::MEMORY_WANTED, 2, 1, 1);
    host.made();
    host.tell(fact::MEMORY_REFUSED, 2, 0, 0);
    assert_eq!(host.refusals(), [(2, ENOMEM)]);

    host.end(1, 1);
    host.tell(fact::MEMORY_WANTED, 3, 1, 0);
    host.made();
    host.tell(fact::MEMORY_REFUSED, 3, 0, 0);
    // It is tried again after a while, and at once when a memory goes.
    assert!(host.made().is_empty());
    assert_eq!(host.expire(3), 50);
    assert_eq!(host.made(), [3]);
    host.tell(fact::MEMORY_REFUSED, 3, 0, 0);
    host.tell(fact::MEMORY_COLLECTED, 1, 0, 0);
    assert_eq!(host.made(), [3]);
    host.tell(fact::MEMORY_REFUSED, 3, 0, 0);
    assert_eq!(host.refusals(), [(3, ENOMEM)]);
}

#[test]
fn an_engine_that_never_collects_is_not_asked_for_ever() {
    let mut host = Host::new(1000, 100_000);
    host.start(1, 1);
    host.end(1, 1);
    host.expire(1);
    host.tell(fact::MEMORY_WANTED, 2, 1, 0);
    let mut waited = 0;
    while host.refused.is_empty() {
        assert_eq!(host.made(), [2]);
        host.tell(fact::MEMORY_REFUSED, 2, 0, 0);
        if host.refused.is_empty() {
            waited += host.expire(2);
        }
    }
    assert_eq!((host.refusals(), waited), (vec![(2, EAGAIN)], 5000));
}

#[test]
fn a_timer_that_was_replaced_changes_nothing() {
    let mut host = Host::new(1000, 100_000);
    host.start(1, 1);
    host.end(1, 1);
    host.tell(fact::MEMORY_WANTED, 2, 1, 0);
    host.tell(fact::MEMORY_REFUSED, 2, 0, 0);
    let (_, old, _) = *host.timers.iter().find(|timer| timer.0 == 2).unwrap();
    host.expire(2);
    host.made();
    host.tell(fact::MEMORY_REFUSED, 2, 0, 0);
    host.tell(fact::TIMER, 2, old, 0);
    assert_eq!((host.made(), host.refusals()), (vec![], vec![]));
}

#[test]
fn a_computer_that_shuts_down_makes_nothing_more() {
    let mut host = Host::new(1000, 100_000);
    host.start(1, 4096);
    host.end(1, 4096);
    host.tell(fact::MEMORY_WANTED, 2, 1, 0);
    host.tell(fact::SHUTDOWN, 0, 0, 0);
    assert_eq!(host.refusals(), [(2, EAGAIN)]);
    host.expire(1);
    assert!(host.made().is_empty());
}

#[test]
fn only_so_many_uncollected_memories_are_remembered() {
    let mut host = Host::new(1000, 100_000);
    for program in 1..=300 {
        host.start(program, 1);
        host.end(program, 1);
        host.expire(program);
    }
    host.tell(fact::MEMORY_WANTED, 400, 1, 0);
    host.made();
    host.tell(fact::MEMORY_REFUSED, 400, 0, 0);
    for program in 45..=300 {
        assert!(host.refusals().is_empty());
        host.tell(fact::MEMORY_COLLECTED, program, 0, 0);
        host.made();
        host.tell(fact::MEMORY_REFUSED, 400, 0, 0);
    }
    assert_eq!(host.refusals(), [(400, ENOMEM)]);
}
