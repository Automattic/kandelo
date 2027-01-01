use super::*;
use alloc::{vec, vec::Vec};
use kandelo_shared::fork_contract::Mode;
use kandelo_shared::program_control::{RECORD_BYTES, drop};

/// For tests about programs that end. If one is launched, nothing is in its
/// way.
#[derive(Default)]
pub(super) struct NoLaunches {
    /// The processes that it had to reap.
    pub reaped: Vec<u32>,
    pub ended: bool,
    /// The channels whose threads made another system call.
    pub called: Vec<u64>,
}

impl LaunchKernel for NoLaunches {
    fn open(&mut self, order: &Order) -> Result<(u32, u32), NotOpen> { Ok((order.caller_pid, REQUEST)) }
    fn find(&mut self, _: &Order, _: bool) -> Result<Found, Errno> {
        Ok(Found { target: TARGET, backend: Backend::Own })
    }
    fn ended(&mut self, _: u32) -> bool { self.ended }
    fn reap(&mut self, pid: u32) { self.reaped.push(pid) }
    fn in_group(&mut self, pid: u32) -> bool { pid == IN_GROUP }
    fn is_channel_closed(&mut self, _: u32, channel: u64) -> bool { !self.called.contains(&channel) }
    fn commit(&mut self, _: &Order, _: u32) -> Result<(), Errno> { Ok(()) }
    fn answer(&mut self, _: &Order, _: Result<(), Errno>, _: bool) -> bool { true }
    fn contain(&mut self, _: &Order) -> u32 { unreachable!() }
    fn unknown_program(&mut self, program: u64, pid: u32) { panic!("program {program} of {pid} was not started") }
}

/// A process whose programs are in a memory group.
pub(super) const IN_GROUP: u32 = 77;

const PARENT: u32 = 7;
const CHILD: u32 = 8;
const REQUEST: u32 = 5;
const TARGET: u32 = 6;

/// A kernel that does what a test says and writes down what it was asked.
struct Fake {
    /// What the next calls answer. The last one stays.
    open: Vec<Result<(u32, u32), NotOpen>>,
    find: Vec<Result<Backend, Errno>>,
    place: Place,
    ended: bool,
    commit: Result<(), Errno>,
    ends_with_commit: bool,
    caller_lives: bool,
    committed: u32,
    answers: Vec<Result<(), Errno>>,
    unknown: Vec<(u64, u32)>,
}

fn next<T: Copy>(answers: &mut Vec<T>) -> T {
    if answers.len() > 1 { answers.remove(0) } else { answers[0] }
}

impl LaunchKernel for Fake {
    fn open(&mut self, order: &Order) -> Result<(u32, u32), NotOpen> {
        assert_eq!((order.pid, order.caller_pid, order.caller_tid), (0, PARENT, PARENT + 90));
        if self.place.makes_child() { next(&mut self.open) } else { Ok((PARENT, REQUEST)) }
    }
    fn find(&mut self, order: &Order, image_tried: bool) -> Result<Found, Errno> {
        assert_eq!((order.pid, order.request), (if self.place == Place::Child { CHILD } else { PARENT }, REQUEST));
        let backend = next(&mut self.find)?;
        assert!(!image_tried || backend != Backend::Unknown);
        Ok(Found { target: TARGET, backend })
    }
    fn ended(&mut self, pid: u32) -> bool {
        assert_eq!(pid, if self.place.makes_child() { CHILD } else { PARENT });
        self.ended
    }
    fn reap(&mut self, _: u32) { unreachable!() }
    fn in_group(&mut self, _: u32) -> bool { false }
    fn is_channel_closed(&mut self, _: u32, _: u64) -> bool { unreachable!() }
    fn commit(&mut self, _: &Order, target: u32) -> Result<(), Errno> {
        assert_eq!(target, TARGET);
        assert!(!self.ended, "an ended child gets no program");
        self.committed += 1;
        self.ended |= self.ends_with_commit;
        self.commit
    }
    fn answer(&mut self, _: &Order, result: Result<(), Errno>, runs: bool) -> bool {
        self.answers.push(result);
        self.caller_lives || runs
    }
    fn contain(&mut self, _: &Order) -> u32 {
        if self.caller_lives { PARENT } else { 0 }
    }
    fn unknown_program(&mut self, program: u64, pid: u32) { self.unknown.push((program, pid)) }
}

struct Computer {
    control: ProgramControl,
    kernel: Fake,
    id: u64,
    /// The process of the program that `old_program` is about.
    pid: u32,
}

impl Computer {
    fn new(change: impl FnOnce(&mut Fake)) -> (Self, Vec<(u32, u32)>) {
        let mut kernel = Fake {
            open: vec![Ok((CHILD, REQUEST))],
            find: vec![Ok(Backend::Own)],
            place: Place::Child,
            ended: false,
            commit: Ok(()),
            ends_with_commit: false,
            caller_lives: true,
            committed: 0,
            answers: Vec::new(),
            unknown: Vec::new(),
        };
        change(&mut kernel);
        let mut control = ProgramControl::new();
        if kernel.place == Place::Caller {
            control.runs(OLD, PARENT);
        }
        let mut id = 0;
        let place = kernel.place;
        control.launch(&mut kernel, place, PARENT, PARENT + 90, |named| id = named);
        assert_eq!(id, KERNEL_PROGRAMS);
        let mut computer = Self { control, kernel, id, pid: PARENT };
        let effects = computer.tell(&[]);
        (computer, effects)
    }

    /// The caller asks for another program.
    fn launches_again(&mut self) {
        let place = self.kernel.place;
        self.control.launch(&mut self.kernel, place, PARENT, PARENT + 90, |named| self.id = named);
        assert_eq!(self.tell(&[]), [PREPARE]);
    }

    /// Report that `kind` happened to a program without Workers, and return what
    /// follows for the launch.
    fn old_program(&mut self, program: u64, kind: u32, a: u32) -> Vec<Record> {
        let mut effects = Vec::new();
        let fact = Record { kind, program, task: self.pid, a, ..Record::default() };
        self.control.report(&mut self.kernel, &[fact], &mut effects).unwrap();
        effects.retain(|effect| effect.program == self.id);
        effects
    }

    /// Report facts and return the effects, as kind and `a`.
    fn tell(&mut self, facts: &[(u32, u32, u32)]) -> Vec<(u32, u32)> {
        self.tell_all(facts).iter().map(|effect| (effect.kind, effect.a)).collect()
    }

    fn tell_all(&mut self, facts: &[(u32, u32, u32)]) -> Vec<Record> {
        let mut wire = vec![0; facts.len() * RECORD_BYTES];
        for (&(kind, a, b), bytes) in facts.iter().zip(wire.chunks_mut(RECORD_BYTES)) {
            Record { kind, program: self.id, a, b, ..Record::default() }.encode(bytes).unwrap();
        }
        let mut out = vec![0; 8 * RECORD_BYTES];
        let written = self.control.report_wire(&mut self.kernel, &wire, &mut out).unwrap();
        out[..written].chunks(RECORD_BYTES).map(|bytes| {
            let effect = Record::decode(bytes).unwrap();
            assert_eq!(effect.program, self.id);
            effect
        }).collect()
    }

    fn over(&self) -> bool {
        self.control.launches.is_empty()
    }
}

const MADE: (u32, u32) = (effect::CHILD, PARENT);
const PREPARE: (u32, u32) = (effect::PREPARE, TARGET);
const START: (u32, u32) = (effect::START, 0);
const TAKEN_BACK: (u32, u32) = (effect::DROP, drop::REMOVED);
const GIVEN_UP: (u32, u32) = (effect::DROP, drop::ENDED);
const LEFT: (u32, u32) = (effect::DROP, drop::STAYS);
const PREPARED: (u32, u32, u32) = (fact::PREPARED, 0, 0);

#[test]
fn a_program_starts_once_it_is_prepared_and_committed() {
    let (mut computer, effects) = Computer::new(|_| {});
    assert_eq!(effects, [MADE, PREPARE]);
    assert_eq!((computer.kernel.committed, computer.kernel.answers.len()), (0, 0));
    assert_eq!(computer.tell(&[PREPARED]), [START]);
    assert_eq!((computer.kernel.committed, &computer.kernel.answers[..]), (1, &[Ok(())][..]));
    assert!(computer.over());
    // Late or repeated facts change nothing.
    assert_eq!(computer.tell(&[PREPARED, (fact::CONTENT, 1, 0)]), []);
}

#[test]
fn a_program_that_is_still_arriving_is_asked_for_again() {
    let (mut computer, effects) = Computer::new(|kernel| {
        kernel.open = vec![Err(NotOpen::Arriving), Ok((CHILD, REQUEST))];
        kernel.find = vec![Err(Errno::EAGAIN), Err(Errno::EAGAIN), Ok(Backend::Own)];
    });
    const AWAIT: (u32, u32) = (effect::AWAIT_CONTENT, 0);
    let mut effects = effects;
    for expected in [vec![AWAIT], vec![MADE, AWAIT], vec![AWAIT]] {
        assert_eq!(effects, expected);
        // Nothing else moves it.
        assert_eq!(computer.tell(&[PREPARED]), []);
        effects = computer.tell(&[(fact::CONTENT, 1, 0)]);
    }
    assert_eq!(effects, [PREPARE]);
}

#[test]
fn no_room_for_a_child_is_no_wait_for_bytes() {
    let (computer, effects) = Computer::new(|kernel| kernel.open = vec![Err(NotOpen::Refused(Errno::EAGAIN))]);
    assert_eq!((effects, computer.over()), (vec![], true));
    assert_eq!(computer.kernel.answers, [Err(Errno::EAGAIN)]);
}

#[test]
fn it_waits_as_long_as_bytes_are_on_their_way_and_not_much_longer() {
    for (on_the_way, most) in [(1, 10_000), (0, 3_001)] {
        let (mut computer, mut effects) = Computer::new(|kernel| kernel.find = vec![Err(Errno::EAGAIN)]);
        assert_eq!(effects.remove(0), MADE);
        let mut rounds = 0;
        while effects == [(effect::AWAIT_CONTENT, 0)] && rounds < most {
            effects = computer.tell(&[(fact::CONTENT, on_the_way, 0)]);
            rounds += 1;
        }
        assert_eq!(rounds, most);
        if on_the_way == 0 {
            assert_eq!(effects, [TAKEN_BACK]);
            assert_eq!(computer.kernel.answers, [Err(Errno::ETIMEDOUT)]);
        } else {
            assert!(computer.kernel.answers.is_empty());
        }
    }
}

#[test]
fn every_failure_reaches_the_caller_and_takes_the_child_back() {
    // Before there is a child there is nothing to give up.
    let (computer, effects) = Computer::new(|kernel| kernel.open = vec![Err(NotOpen::Refused(Errno::EACCES))]);
    assert_eq!((effects, computer.over()), (vec![], true));
    assert_eq!(computer.kernel.answers, [Err(Errno::EACCES)]);

    let (computer, effects) = Computer::new(|kernel| kernel.find = vec![Err(Errno::ENOEXEC)]);
    assert_eq!((effects, computer.over()), (vec![MADE, TAKEN_BACK], true));
    assert_eq!(computer.kernel.answers, [Err(Errno::ENOEXEC)]);

    let late = |change: fn(&mut Fake), fact| {
        let (mut computer, _) = Computer::new(change);
        assert_eq!(computer.tell(&[fact]), [TAKEN_BACK]);
        assert!(computer.over());
        assert_eq!(computer.kernel.answers.len(), 1);
        computer.kernel.answers[0]
    };
    assert_eq!(late(|_| {}, (fact::PREPARED, Errno::ENOMEM as u32, 0)), Err(Errno::ENOMEM));
    assert_eq!(late(|_| {}, (fact::PREPARED, 60_000, 0)), Err(Errno::EIO));
    assert_eq!(late(|kernel| kernel.commit = Err(Errno::EPERM), PREPARED), Err(Errno::EPERM));
    let waits = |kernel: &mut Fake| kernel.find = vec![Err(Errno::EAGAIN)];
    assert_eq!(late(waits, (fact::CONTENT, 1, Errno::EIO as u32)), Err(Errno::EIO));
    let looks = |kernel: &mut Fake| kernel.find = vec![Ok(Backend::Unknown)];
    assert_eq!(late(looks, (fact::IMAGE_TRIED, Errno::EINVAL as u32, 0)), Err(Errno::EINVAL));
}

#[test]
fn a_child_that_ended_meanwhile_stays_for_its_parent() {
    let (mut computer, _) = Computer::new(|_| {});
    computer.kernel.ended = true;
    assert_eq!(computer.tell(&[PREPARED]), [GIVEN_UP]);
    assert_eq!((computer.kernel.committed, &computer.kernel.answers[..]), (0, &[Ok(())][..]));
    assert!(computer.over());
}

#[test]
fn a_child_goes_when_its_parent_is_gone() {
    for ended in [false, true] {
        let (mut computer, _) = Computer::new(|_| {});
        computer.kernel.caller_lives = false;
        computer.kernel.ended = ended;
        assert_eq!(computer.tell(&[PREPARED]), [TAKEN_BACK]);
        assert!(computer.over());
    }
}

#[test]
fn a_program_for_a_memory_group_is_looked_for_first() {
    for (backend, group) in [(Backend::Group(3), 3), (Backend::Own, 0)] {
        let (mut computer, effects) =
            Computer::new(|kernel| kernel.find = vec![Ok(Backend::Unknown), Ok(backend)]);
        assert_eq!(effects, [MADE, (effect::TRY_IMAGE, TARGET)]);
        assert_eq!(computer.tell(&[(fact::IMAGE_TRIED, 0, 0)]), [PREPARE]);
        assert_eq!(computer.tell(&[PREPARED]), [(effect::START, group)]);
        assert_eq!((&computer.kernel.answers[..], computer.over()), (&[Ok(())][..], true));
    }
    // A group without room for it says so before the commit.
    let (mut full, _) = Computer::new(|kernel| kernel.find = vec![Ok(Backend::Group(3))]);
    assert_eq!(full.tell(&[(fact::PREPARED, Errno::ENOMEM as u32, 0)]), [TAKEN_BACK]);
    assert_eq!((&full.kernel.answers[..], full.kernel.committed), (&[Err(Errno::ENOMEM)][..], 0));
}

#[test]
fn a_program_for_the_callers_own_process_makes_no_child() {
    for (place, replaces) in [(Place::Caller, 1), (Place::Empty, 0)] {
        for group in [0, 3] {
            let (mut computer, effects) = Computer::new(|kernel| {
                kernel.place = place;
                kernel.find = vec![Ok(if group == 0 { Backend::Own } else { Backend::Group(group) })];
            });
            assert_eq!(effects, [PREPARE]);
            let mut effects = computer.tell_all(&[PREPARED]);
            // Whoever called is gone with the commit.
            assert_eq!((computer.kernel.committed, &computer.kernel.answers[..]), (1, &[Ok(())][..]));
            if place == Place::Caller {
                assert_eq!((effects.len(), effects[0].kind, effects[0].task), (1, effect::REPLACE, PARENT));
                assert_eq!(computer.tell(&[PREPARED]), []);
                effects = computer.old_program(OLD, fact::ENDED, reason::REPLACED);
            }
            let start = Record { kind: effect::START, program: computer.id, task: PARENT, a: group, b: 0, c: replaces };
            assert_eq!((effects, computer.over()), (vec![start], true));
        }
    }
}

/// The number of the program that `PARENT` ran before.
const OLD: u64 = 3;

fn replacing() -> Computer {
    let (mut computer, _) = Computer::new(|kernel| kernel.place = Place::Caller);
    assert_eq!(computer.tell(&[PREPARED]), [(effect::REPLACE, 0)]);
    computer
}

#[test]
fn exec_starts_nothing_in_a_process_that_ended() {
    // The commit can end it: signals that waited arrive.
    let (mut computer, _) = Computer::new(|kernel| kernel.place = Place::Caller);
    computer.kernel.ends_with_commit = true;
    assert_eq!(computer.tell(&[PREPARED]), [(effect::REPLACE, 0), GIVEN_UP]);
    assert!(computer.over());
    // Any report tells the launch, whether the host has named the old program
    // or not.
    let mut computer = replacing();
    computer.kernel.ended = true;
    assert_eq!((computer.tell(&[]), computer.over()), (vec![GIVEN_UP], true));
    let mut computer = replacing();
    computer.kernel.ended = true;
    let effects = computer.old_program(OLD, fact::ENDED, reason::REPLACED);
    assert_eq!((effects[0].kind, effects[0].a, computer.over()), (GIVEN_UP.0, GIVEN_UP.1, true));
    // An answer that comes late changes nothing.
    assert_eq!((computer.tell(&[PREPARED]), &computer.kernel.answers[..]), (vec![], &[Ok(())][..]));
}

#[test]
fn exec_waits_for_the_program_that_it_replaces_and_no_other() {
    let mut computer = replacing();
    computer.control.runs(1, PARENT);
    computer.control.runs(2, CHILD);
    // An earlier program of the process gives its memory up, and one of another
    // process is replaced.
    assert!(computer.old_program(1, fact::LIVE, 0).is_empty());
    computer.pid = CHILD;
    assert!(computer.old_program(2, fact::ENDED, reason::REPLACED).is_empty());
    computer.pid = PARENT;
    assert!(!computer.over());
    assert_eq!(computer.old_program(OLD, fact::ENDED, reason::REPLACED)[0].kind, effect::START);
    assert_eq!(computer.kernel.unknown, []);
}

/// The new program execs before the host has said that it runs.
#[test]
fn an_exec_right_after_another_waits_for_its_own_program() {
    let mut computer = replacing();
    assert_eq!(computer.old_program(OLD, fact::ENDED, reason::REPLACED)[0].kind, effect::START);
    let first = computer.id;
    computer.launches_again();
    assert_eq!(computer.tell(&[PREPARED]), [(effect::REPLACE, 0)]);
    assert_eq!((computer.tell(&[]), computer.over()), (vec![], false));
    assert_eq!(computer.old_program(first, fact::ENDED, reason::REPLACED)[0].kind, effect::START);
    assert_eq!(computer.kernel.unknown, []);
}

/// A program has the number of its launch until it ends, whichever way it got
/// its memory.
#[test]
fn a_program_is_known_from_its_start_to_its_end() {
    for place in [Place::Child, Place::Caller, Place::Empty, Place::Fork, Place::Vfork] {
        for (ended_first, why) in [(false, reason::EXITED), (false, reason::ABANDONED), (true, reason::EXITED)] {
            let (mut computer, _) = Computer::new(|kernel| kernel.place = place);
            let pid = if place.makes_child() { CHILD } else { PARENT };
            computer.pid = pid;
            let id = computer.id;
            // The Worker of a `fork` child has its memory before the kernel lets
            // it run, and can fail or end before that.
            if matches!(place, Place::Fork | Place::Vfork) {
                computer.control.runs(id, pid);
                if ended_first {
                    computer.old_program(id, fact::ENDED, why);
                }
            }
            computer.tell(&[PREPARED]);
            if place == Place::Caller {
                computer.old_program(OLD, fact::ENDED, reason::REPLACED);
            }
            assert_eq!(computer.control.running.contains_key(&id), !ended_first || !place.makes_child() || place == Place::Child);
            computer.old_program(id, fact::ENDED, why);
            assert!(computer.control.running.is_empty() && computer.control.programs.contains_key(&id));
            assert_eq!(computer.kernel.unknown, [], "{place:?}");
        }
    }
}

#[test]
fn a_program_that_never_ran_leaves_nothing() {
    let (mut computer, _) = Computer::new(|_| {});
    assert_eq!(computer.tell(&[PREPARED]), [START]);
    assert_eq!(computer.control.running.len(), 1);
    // The process ended before the host could give it the memory.
    computer.control.never_ran(computer.id);
    assert!(computer.control.running.is_empty());
}

/// It ends all the same: nothing of it may stay because the numbers differ.
#[test]
fn an_end_of_a_program_that_nobody_started_is_told() {
    let (mut computer, _) = Computer::new(|_| {});
    computer.pid = CHILD;
    computer.id = OLD;
    assert!(!computer.old_program(OLD, fact::ENDED, reason::EXITED).is_empty());
    assert_eq!(computer.kernel.unknown, [(OLD, CHILD)]);
    // Said once.
    computer.old_program(OLD, fact::ENDED, reason::EXITED);
    // And a number that is another process's.
    computer.control.runs(OLD + 1, PARENT);
    computer.old_program(OLD + 1, fact::LIVE, 0);
    assert_eq!(computer.kernel.unknown, [(OLD, CHILD), (OLD + 1, CHILD)]);
}

/// Two threads exec. The commit of one takes the request of the other away.
#[test]
fn the_second_of_two_execs_fails_and_leaves_the_first_alone() {
    for prepared_first in [true, false] {
        let (mut computer, _) = Computer::new(|kernel| kernel.place = Place::Caller);
        let first = computer.id;
        computer.launches_again();
        let second = core::mem::replace(&mut computer.id, first);
        assert_eq!(computer.tell(&[PREPARED]), [(effect::REPLACE, 0)]);
        computer.kernel.commit = Err(Errno::EBADF);
        let lose = |computer: &mut Computer| {
            computer.id = second;
            assert_eq!(computer.tell(&[PREPARED]), [LEFT]);
            computer.id = first;
        };
        if prepared_first { lose(&mut computer) }
        assert!(!computer.over());
        assert_eq!(computer.old_program(OLD, fact::ENDED, reason::REPLACED)[0].kind, effect::START);
        if !prepared_first { lose(&mut computer) }
        assert_eq!((&computer.kernel.answers[..], computer.over()), (&[Ok(()), Err(Errno::EBADF)][..], true));
    }
}

#[test]
fn a_program_that_fails_leaves_the_callers_process_as_it_was() {
    let failed = |change: fn(&mut Fake), facts: &[(u32, u32, u32)]| {
        let mut errors = [Place::Caller, Place::Empty].map(|place| {
            let (mut computer, mut effects) = Computer::new(|kernel| {
                kernel.place = place;
                change(kernel);
            });
            effects.extend(computer.tell(facts));
            assert_eq!((effects.last(), computer.over()), (Some(&LEFT), true));
            assert_eq!(computer.kernel.answers.len(), 1);
            computer.kernel.answers[0]
        });
        assert_eq!(errors[0], errors[1]);
        core::mem::replace(&mut errors[0], Ok(()))
    };
    assert_eq!(failed(|kernel| kernel.find = vec![Err(Errno::ENOENT)], &[]), Err(Errno::ENOENT));
    assert_eq!(failed(|_| {}, &[(fact::PREPARED, Errno::ENOMEM as u32, 0)]), Err(Errno::ENOMEM));
    assert_eq!(failed(|kernel| kernel.commit = Err(Errno::EACCES), &[PREPARED]), Err(Errno::EACCES));
    // A signal can end the process meanwhile. Its end is not the launch's.
    assert_eq!(failed(|kernel| kernel.ended = true, &[PREPARED]), Err(Errno::ESRCH));
}

const FORK: (u32, u32) = (effect::FORK, Mode::Fork as u32);
const VFORK: (u32, u32) = (effect::FORK, Mode::Vfork as u32);

fn forking(place: Place) -> Computer {
    let (computer, effects) = Computer::new(|kernel| kernel.place = place);
    assert_eq!(effects, [MADE, if place == Place::Fork { FORK } else { VFORK }]);
    computer
}

#[test]
fn a_fork_child_goes_on_once_it_stands_where_its_parent_does() {
    for caller_lives in [true, false] {
        let mut computer = forking(Place::Fork);
        computer.kernel.caller_lives = caller_lives;
        assert!(computer.kernel.answers.is_empty());
        assert_eq!(computer.tell(&[PREPARED]), [START]);
        assert_eq!((&computer.kernel.answers[..], computer.kernel.committed), (&[Ok(())][..], 0));
        assert!(computer.over());
    }
}

#[test]
fn a_fork_child_that_ended_on_the_way_is_its_parents_to_wait_for() {
    let mut computer = forking(Place::Fork);
    computer.kernel.ended = true;
    assert_eq!(computer.tell(&[PREPARED]), [GIVEN_UP]);
    assert_eq!((&computer.kernel.answers[..], computer.over()), (&[Ok(())][..], true));
}

#[test]
fn a_fork_that_fails_takes_its_child_back() {
    for place in [Place::Fork, Place::Vfork] {
        let mut computer = forking(place);
        assert_eq!(computer.tell(&[(fact::PREPARED, Errno::ENOMEM as u32, 0)]), [TAKEN_BACK]);
        assert_eq!((&computer.kernel.answers[..], computer.over()), (&[Err(Errno::ENOMEM)][..], true));
        let (computer, effects) = Computer::new(|kernel| {
            kernel.place = place;
            kernel.open = vec![Err(NotOpen::Refused(Errno::EAGAIN))];
        });
        assert_eq!((effects, computer.over()), (vec![], true));
        assert_eq!(computer.kernel.answers, [Err(Errno::EAGAIN)]);
    }
}

#[test]
fn the_caller_of_vfork_waits_until_its_memory_is_back() {
    let exact = (fact::RETURNED, 1, 0);
    let mut computer = forking(Place::Vfork);
    assert_eq!(computer.tell(&[PREPARED]), [START]);
    assert_eq!((computer.tell(&[PREPARED]), computer.kernel.answers.is_empty()), (vec![], true));
    assert_eq!(computer.tell(&[exact]), []);
    assert_eq!((&computer.kernel.answers[..], computer.over()), (&[Ok(())][..], true));
    // The child ended before it got there.
    let mut early = forking(Place::Vfork);
    assert_eq!(early.tell(&[exact]), []);
    assert_eq!((&early.kernel.answers[..], early.over()), (&[Ok(())][..], true));
    // Only a vfork child has something to give back.
    let mut other = forking(Place::Fork);
    assert_eq!((other.tell(&[exact]), other.over()), (vec![], false));
}

#[test]
fn a_caller_whose_memory_may_still_be_in_use_does_not_go_on() {
    for (caller_lives, caller) in [(true, PARENT), (false, 0)] {
        for before in [&[][..], &[PREPARED]] {
            let mut computer = forking(Place::Vfork);
            computer.kernel.caller_lives = caller_lives;
            computer.tell(before);
            assert_eq!(computer.tell(&[(fact::RETURNED, 0, 0)]), [(effect::CONTAIN, caller)]);
            assert!(computer.over() && computer.kernel.answers.is_empty());
        }
    }
}
