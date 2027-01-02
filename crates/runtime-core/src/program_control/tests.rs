//! The host in these tests answers effects in every order an engine could.

use super::launching_tests::NoLaunches;
use super::*;
use alloc::{vec, vec::Vec};
use std::collections::{BTreeMap, HashSet};
use kandelo_shared::program_control::{RECORD_BYTES, detach, drop, outcome};

const PID: u32 = 7;
const THREADS: [u32; 2] = [8, 9];

/// How one Worker behaves.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Behavior {
    /// It sends its fence once it was woken.
    Leaves,
    /// It was still loading, notices that it was canceled, then does so.
    Loading,
    /// It never sends its fence.
    Stuck,
    /// It ends without a fence, and the host sees that.
    Crashes,
    /// It computes and makes no call, so it sends no fence either.
    Computes,
    /// It was never constructed.
    Absent,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct HostWorker {
    behavior: Behavior,
    fenced: bool,
    ended: bool,
    gone: bool,
    /// The host saw it crash before the kernel asked for its end.
    crash_known: bool,
}

/// What a host is left with after performing effects, and what it could
/// report next.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Host {
    control: ProgramControl,
    workers: BTreeMap<(u64, u32), HostWorker>,
    /// Facts that can arrive now, in any order.
    pending: Vec<Vec<Record>>,
    detach_failures: u32,
    superseded: bool,
    published: Vec<(u64, u32)>,
    recorded: Vec<(u64, u32)>,
    detached: Vec<(u64, u32)>,
    released: Vec<(u64, bool)>,
    finished: Vec<(u64, u32)>,
    reaped: Vec<u64>,
    done: Option<u32>,
    /// The memory the first program has to itself.
    memory: Option<u64>,
    /// Memories the host was told to make.
    made: Vec<u64>,
    /// How exec goes on in this computer, if it does.
    exec: Option<Exec>,
}

/// Process `PID` execs. The launch is a real one; its kernel says whether the
/// process lives.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Exec {
    ended: bool,
    /// What the host reports once the new program may start.
    then: Vec<Record>,
    /// What became of the launch: `START` or `DROP`, and how often.
    outcome: Vec<u32>,
    /// The memory made for the new program is back.
    given_back: u32,
}

fn fact(kind: u32, program: u64, task: u32, a: u32) -> Record {
    Record { kind, program, task, a, ..Record::default() }
}

fn pid(program: u64) -> u32 {
    PID + (program as u32 - 1) * 100
}

impl Host {
    /// `behaviors` is one list per program: its main Worker, then threads.
    fn new(behaviors: &[&[Behavior]]) -> Self {
        let mut workers = BTreeMap::new();
        for (index, behaviors) in behaviors.iter().enumerate() {
            let program = index as u64 + 1;
            for (worker, behavior) in behaviors.iter().enumerate() {
                let task = pid(program) + worker as u32;
                let worker = HostWorker { behavior: *behavior, fenced: false, ended: false, gone: false, crash_known: false };
                workers.insert((program, task), worker);
            }
        }
        let mut control = ProgramControl::new();
        (1..=behaviors.len() as u64).for_each(|program| control.runs(program, pid(program)));
        Self {
            control,
            workers,
            pending: Vec::new(),
            detach_failures: 0,
            superseded: false,
            published: vec![],
            recorded: vec![],
            detached: vec![],
            released: vec![],
            finished: vec![],
            reaped: vec![],
            done: None,
            memory: None,
            made: vec![],
            exec: None,
        }
    }

    fn fence_of(worker: &HostWorker) -> u32 {
        if worker.fenced || worker.behavior == Behavior::Absent { fence::PROVEN } else { fence::NONE_YET }
    }

    /// `first` with the Workers of its program, as a host reports it.
    fn about(&self, first: Record) -> Vec<Record> {
        let mut facts = vec![first];
        for ((program, task), worker) in &self.workers {
            if *program == first.program {
                facts.push(fact(fact::WORKER, *program, *task, Self::fence_of(worker)));
            }
        }
        facts
    }

    fn exits(&mut self, program: u64, status: u32) {
        let mut end = fact(fact::ENDED, program, pid(program), reason::EXITED);
        end.b = status;
        self.pending.push(vec![end]);
    }

    fn fails(&mut self, program: u64, failure: u32) {
        let mut end = fact(fact::ENDED, program, pid(program), reason::FAILED);
        (end.b, end.c) = (139, failure);
        self.pending.push(vec![end]);
    }

    fn deliver(&mut self, index: usize) {
        let mut facts = self.pending.remove(index);
        let first = facts[0];
        if first.kind == fact::ENDED {
            // A host forgets a program when it is told that it is gone.
            if self.finished.iter().any(|(program, _)| *program == first.program) {
                return;
            }
            facts = self.about(first);
            if let Some(exec) = &mut self.exec && first.a != reason::REPLACED {
                exec.ended = true;
            }
        }
        if first.kind == fact::SHUTDOWN {
            let programs: Vec<u64> = self.workers.keys().map(|(program, _)| *program).collect();
            for program in programs.into_iter().collect::<std::collections::BTreeSet<_>>() {
                if !self.finished.iter().any(|(gone, _)| *gone == program) {
                    facts.extend(self.about(fact(fact::LIVE, program, pid(program), 0)));
                }
            }
        }
        if first.kind == fact::FENCE {
            let worker = self.workers.get_mut(&(first.program, first.task)).unwrap();
            worker.fenced = first.a == fence::PROVEN;
            worker.crash_known = first.a == fence::NEVER && !worker.ended;
        }
        if first.kind == fact::WORKER_GONE {
            let worker = self.workers.get_mut(&(first.program, first.task)).unwrap();
            worker.gone = true;
            if !worker.fenced {
                // The host sees it exit, as it sees one that crashed.
                facts.insert(0, fact(fact::FENCE, first.program, first.task, fence::NEVER));
            }
        }
        self.report(facts);
    }

    fn report(&mut self, facts: Vec<Record>) {
        let mut effects = Vec::new();
        // One that is stuck made a call after it was told, and hangs in it.
        let stuck = self.workers.iter().filter(|(_, worker)| worker.behavior == Behavior::Stuck);
        let called = stuck.map(|((_, task), _)| u64::from(*task)).collect();
        let ended = self.exec.as_ref().is_some_and(|exec| exec.ended);
        let mut kernel = NoLaunches { ended, called, ..Default::default() };
        self.control.report(&mut kernel, &facts, &mut effects).unwrap();
        self.reaped.extend(kernel.reaped.iter().map(|pid| u64::from((pid - PID) / 100 + 1)));
        for effect in effects {
            self.perform(effect);
        }
    }

    fn leave(&mut self, only: u64) {
        let mut fences = Vec::new();
        for ((program, task), worker) in &self.workers {
            let leaves = matches!(worker.behavior, Behavior::Leaves | Behavior::Loading);
            if (only == 0 || only == *program) && leaves && !worker.fenced && !worker.gone {
                fences.push(vec![fact(fact::FENCE, *program, *task, fence::PROVEN)]);
            }
            if (only == 0 || only == *program) && worker.behavior == Behavior::Crashes && !worker.gone {
                fences.push(vec![fact(fact::FENCE, *program, *task, fence::NEVER)]);
            }
        }
        for fence in fences {
            if !self.pending.contains(&fence) {
                self.pending.push(fence);
            }
        }
    }

    fn perform(&mut self, record: Record) {
        let Record { kind, task, program, a, b, c } = record;
        assert!(self.done.is_none(), "{record:?} after the computer shut down");
        if program >= KERNEL_PROGRAMS {
            assert_eq!(task, PID);
            return self.go_on_with_exec(record);
        }
        let retained = self.finished.contains(&(program, outcome::RETAINED));
        if program != 0 && !retained {
            assert!(!self.finished.iter().any(|(gone, _)| *gone == program), "{record:?} after it was gone");
        }
        match kind {
            effect::RECORD_FAILURE => self.recorded.push((program, c)),
            effect::PUBLISH_EXIT => {
                assert_eq!(task, pid(program));
                self.published.push((program, b));
            }
            effect::CANCEL_STARTUP => {
                if self.workers[&(program, task)].behavior == Behavior::Loading {
                    self.pending.push(vec![fact(fact::STARTUP_CANCELED, program, task, 0)]);
                }
            }
            effect::WAKE => {
                self.pending.push(vec![fact(fact::WOKEN, program, task, a)]);
                for (other, task) in self.workers.keys() {
                    if program == 0 || program == *other {
                        self.control.told_while_computing(pid(*other), *task, u64::from(*task));
                    }
                }
                self.leave(program);
            }
            effect::SET_TIMER => self.pending.push(vec![fact(fact::TIMER, program, task, a)]),
            // One that has fired already can still be on its way.
            effect::CLEAR_TIMER => {}
            effect::END_WORKER => {
                let alone = self.workers.iter().all(|((other, _), worker)| {
                    *other != program || worker.gone || !worker.ended
                });
                let proven = self.workers.iter().all(|((other, _), worker)| {
                    *other != program || Self::fence_of(worker) == fence::PROVEN
                });
                assert!(alone || proven, "Workers without a fence end one at a time");
                if task == pid(program) {
                    let threads = self.workers.iter().filter(|((other, tid), _)| *other == program && *tid != task);
                    assert!(threads.into_iter().all(|(_, worker)| worker.gone), "threads end first");
                }
                let worker = self.workers.get_mut(&(program, task)).unwrap();
                assert!(!worker.ended, "ended twice");
                worker.ended = true;
                self.pending.push(vec![fact(fact::WORKER_GONE, program, task, 0)]);
            }
            effect::DETACH => {
                assert!(self.exec.as_ref().is_none_or(|exec| exec.ended), "detached a process that lives");
                assert!(
                    self.workers.iter().all(|((other, _), worker)| *other != program || worker.gone),
                    "detached with a Worker left"
                );
                let result = if self.detach_failures > 0 {
                    self.detach_failures -= 1;
                    detached::FAILED
                } else if self.superseded {
                    detached::SUPERSEDED
                } else {
                    self.detached.push((program, a));
                    detached::DONE
                };
                self.pending.push(vec![fact(fact::DETACHED, program, task, result)]);
            }
            effect::RELEASE_VIEWS => {
                self.pending.push(vec![fact(fact::VIEWS_RELEASED, program, task, 1)]);
            }
            effect::RELEASE_MEMORY => {
                assert!(!self.released.iter().any(|(gone, _)| *gone == program), "released twice");
                let proven = self.workers.iter().all(|((other, _), worker)| {
                    *other != program || Self::fence_of(worker) == fence::PROVEN
                });
                assert_eq!(a == 1, proven, "exactly released means proven");
                self.released.push((program, a == 1));
                let mut answer = vec![fact(fact::MEMORY_RELEASED, program, task, 0)];
                if let Some(memory) = self.memory.take() {
                    answer.insert(0, fact(fact::MEMORY_ENDED, memory, 0, 10));
                }
                self.pending.push(answer);
            }
            effect::FINISHED => {
                if a != outcome::RETAINED {
                    assert!(self.released.iter().any(|(gone, _)| *gone == program));
                }
                self.finished.retain(|(gone, _)| *gone != program);
                self.finished.push((program, a));
                assert_eq!(b == 1, self.superseded && a != outcome::RETAINED);
            }
            effect::SHUTDOWN_PROGRESS => assert!(a <= b),
            effect::SHUTDOWN_DONE => self.done = Some(a),
            effect::MAKE_MEMORY => self.made.push(program),
            _ => panic!("{record:?}"),
        }
    }
}

impl Host {
    /// `PID` execs, and the kernel has just committed the new program: its old
    /// threads were told to leave.
    fn execs(shape: &[Behavior], then: Vec<Record>) -> Self {
        let mut host = Self::new(&[shape]);
        host.exec = Some(Exec { ended: false, then, outcome: vec![], given_back: 0 });
        let mut kernel = NoLaunches::default();
        let mut id = 0;
        host.control.launch(&mut kernel, Place::Caller, PID, PID, |named| id = named);
        host.leave(1);
        host.report(vec![fact(fact::PREPARED, id, 0, 0)]);
        assert_eq!(host.pending.last().unwrap()[0].a, reason::REPLACED);
        host
    }

    fn go_on_with_exec(&mut self, Record { kind, a, c, .. }: Record) {
        let exec = self.exec.as_mut().unwrap();
        match kind {
            effect::PREPARE => {}
            effect::REPLACE => self.pending.push(vec![fact(fact::ENDED, 1, PID, reason::REPLACED)]),
            effect::START => {
                assert!(!exec.ended && c == 1);
                assert!(self.workers.values().all(|worker| worker.gone), "started with a Worker left");
                assert!(self.released.is_empty());
                exec.outcome.push(kind);
                self.pending.extend(exec.then.iter().map(|fact| vec![*fact]));
            }
            effect::DROP => {
                assert_eq!(a, drop::ENDED);
                exec.outcome.push(kind);
                exec.given_back += 1;
            }
            _ => panic!("effect {kind} for a launch"),
        }
    }

    /// The launch and the old program are both forgotten.
    fn exec_is_over(&self, outcomes: &[u32]) {
        one_released(self);
        assert!(self.control.launches.is_empty() && self.control.programs.is_empty());
        // The new program runs, if it could start and the process lives.
        let runs = self.control.running.len();
        let exec = self.exec.as_ref().unwrap();
        let [outcome] = exec.outcome[..] else { panic!("{:?}", exec.outcome) };
        assert!(outcomes.contains(&outcome));
        assert_eq!(exec.given_back, u32::from(outcome == effect::DROP));
        assert_eq!(runs, usize::from(outcome == effect::START));
    }
}

/// Deliver what is pending in every order, and check how each one ends.
fn explore(start: Host, check: &dyn Fn(&Host)) -> usize {
    let mut seen = HashSet::new();
    let mut open = vec![start];
    let mut ends = 0;
    while let Some(host) = open.pop() {
        if host.pending.is_empty() {
            check(&host);
            ends += 1;
            continue;
        }
        for index in 0..host.pending.len() {
            let mut next = host.clone();
            next.deliver(index);
            next.pending.sort_by_key(|facts| {
                facts.iter().map(|f| (f.kind, f.program, f.task, f.a, f.b, f.c)).collect::<Vec<_>>()
            });
            if seen.insert(next.clone()) {
                open.push(next);
            }
        }
    }
    assert!(ends > 0);
    ends
}

const SHAPES: &[&[Behavior]] = {
    use Behavior::*;
    &[
        &[Leaves],
        &[Loading],
        &[Stuck],
        &[Absent],
        &[Leaves, Leaves],
        &[Leaves, Stuck],
        &[Stuck, Leaves],
        &[Leaves, Loading, Stuck],
        &[Leaves, Absent],
        &[Crashes],
        &[Leaves, Crashes],
        &[Computes],
        &[Computes, Leaves],
        &[Computes, Stuck],
    ]
};

fn one_released(host: &Host) {
    assert_eq!(host.released.len(), 1);
    assert_eq!(host.finished.len(), 1);
    assert!(host.workers.values().all(|worker| worker.gone || worker.ended));
}

#[test]
fn an_exit_releases_everything_once_in_every_order() {
    for shape in SHAPES {
        let mut host = Host::new(&[shape]);
        host.exits(1, 3);
        explore(host, &|host| {
            one_released(host);
            assert_eq!(host.published, [(1, 3)]);
            assert!(host.recorded.is_empty());
            assert_eq!(host.detached, [(1, detach::KEEP_PROCESS)]);
            assert_eq!(host.reaped, [1]);
            // Nobody can tell a crash that is known too late from a computation.
            let crash_known = host.workers.values().any(|worker| worker.crash_known);
            if shape.contains(&Behavior::Stuck) || crash_known {
                assert_eq!(host.finished, [(1, outcome::FORCED)]);
            } else if shape.contains(&Behavior::Computes) || shape.contains(&Behavior::Crashes) {
                assert_eq!(host.finished, [(1, outcome::NO_MORE_CALLS)]);
            }
        });
    }
}

/// A parent starts the next program as soon as it knows of a child's end.
#[test]
fn the_next_program_gets_the_memory_of_one_that_ends_in_every_order() {
    let (old, new) = (100, 101);
    let memory = |kind, number, a, b| Record { b, ..fact(kind, number, 0, a) };
    for shape in SHAPES {
        let mut host = Host::new(&[shape]);
        // There can be one memory. It has few pages: many would make the
        // next one wait for the engine too.
        host.report(vec![memory(fact::MEMORY_LIMITS, 0, 1, 100), memory(fact::MEMORY_WANTED, old, 10, 0)]);
        assert_eq!(core::mem::take(&mut host.made), [old]);
        host.report(vec![memory(fact::MEMORY_MADE, old, 10, 0)]);
        host.memory = Some(old);
        host.exits(1, 0);
        host.deliver(0);
        host.pending.push(vec![memory(fact::MEMORY_WANTED, new, 10, 10)]);
        explore(host, &|host| {
            one_released(host);
            assert_eq!(host.made, [new]);
        });
    }
}

#[test]
fn only_the_first_of_two_ends_counts() {
    for shape in SHAPES {
        let mut host = Host::new(&[shape]);
        host.exits(1, 0);
        host.fails(1, 3);
        explore(host, &|host| {
            one_released(host);
            match host.published[..] {
                [(1, 0)] => assert!(host.recorded.is_empty()),
                [(1, 139)] => assert_eq!(host.recorded, [(1, 3)]),
                _ => panic!("{:?}", host.published),
            }
        });
    }
}

#[test]
fn shutdown_ends_every_program_whatever_else_happens() {
    use Behavior::*;
    let computers: &[&[&[Behavior]]] = &[&[], &[&[Leaves]], &[&[Stuck]], &[&[Leaves, Stuck]], &[&[Leaves], &[Stuck]]];
    for computer in computers {
        for own in [false, true] {
            let mut host = Host::new(computer);
            host.pending.push(vec![fact(fact::SHUTDOWN, 0, 0, 0)]);
            if own && !computer.is_empty() {
                host.exits(1, 0);
            }
            explore(host, &|host| {
                assert_eq!(host.done, Some(0));
                assert_eq!(host.released.len(), computer.len());
            });
        }
    }
}

#[test]
fn an_image_that_was_replaced_leaves_its_process_alone() {
    let mut host = Host::new(&[&[Behavior::Leaves]]);
    host.superseded = true;
    host.exits(1, 0);
    explore(host, &|host| {
        one_released(host);
        assert!(host.reaped.is_empty());
    });
}

#[test]
fn what_cannot_be_detached_is_retried_once_at_shutdown() {
    for failures in [1, 2] {
        let mut host = Host::new(&[&[Behavior::Leaves]]);
        host.detach_failures = failures;
        host.exits(1, 0);
        while !host.pending.is_empty() {
            host.deliver(0);
        }
        assert_eq!(host.finished, [(1, outcome::RETAINED)]);
        assert!(host.released.is_empty());
        host.pending.push(vec![fact(fact::SHUTDOWN, 0, 0, 0)]);
        explore(host, &|host| {
            assert_eq!(host.done, Some(failures - 1));
            assert_eq!(host.released.len(), 2 - failures as usize);
        });
    }
}

#[test]
fn a_launch_that_failed_leaves_no_process() {
    for shape in [&[][..], &[Behavior::Absent], &[Behavior::Leaves]] {
        let host = Host::new(&[shape]);
        for mode in [detach::KEEP_PROCESS, detach::REMOVE_PROCESS] {
            let mut host = host.clone();
            let mut end = fact(fact::ENDED, 1, PID, reason::ABANDONED);
            end.b = mode;
            host.pending.push(vec![end]);
            explore(host, &|host| {
                one_released(host);
                assert!(host.published.is_empty());
                assert_eq!(host.detached, [(1, mode)]);
                assert!(host.reaped.is_empty());
            });
        }
    }
}

fn ends(why: u32, status: u32) -> Record {
    Record { b: status, ..fact(fact::ENDED, 1, PID, why) }
}

#[test]
fn a_replaced_image_keeps_its_memory_until_its_successor_took_over() {
    for shape in SHAPES {
        let mut host = Host::execs(shape, vec![fact(fact::SUCCEEDED, 1, PID, 0)]);
        host.superseded = true;
        explore(host, &|host| {
            host.exec_is_over(&[effect::START]);
            assert!(host.published.is_empty() && host.reaped.is_empty());
        });
    }
}

/// Before the old program is gone, or after the new one could start.
#[test]
fn a_process_that_dies_during_exec_ends_with_its_old_image() {
    for shape in SHAPES {
        for why in [reason::EXITED, reason::FAILED] {
            let late = Host::execs(shape, vec![ends(why, 137)]);
            let mut early = Host::execs(shape, vec![]);
            early.pending.push(vec![ends(why, 137)]);
            for (host, outcomes) in [(late, &[effect::START][..]), (early, &[effect::START, effect::DROP])] {
                explore(host, &|host| {
                    host.exec_is_over(outcomes);
                    assert_eq!(host.published, [(1, 137)]);
                    assert_eq!(host.reaped, [1]);
                });
            }
        }
    }
}

/// A Worker that crashes while it leaves, and a host that gives the old program
/// up. Neither waits for the kernel to know that the process ended.
#[test]
fn a_launch_never_waits_for_a_program_that_ends_otherwise() {
    for shape in SHAPES {
        for end in [ends(reason::FAILED, 139), ends(reason::ABANDONED, detach::KEEP_PROCESS)] {
            for before in [false, true] {
                let mut host = Host::execs(shape, vec![]);
                let replaced = host.pending.pop().unwrap();
                if !before {
                    host.pending.push(replaced.clone());
                    host.deliver(host.pending.len() - 1);
                }
                let facts = host.about(end);
                // The kernel believes that the process lives.
                host.report(facts);
                if before {
                    host.pending.push(replaced);
                    host.deliver(host.pending.len() - 1);
                }
                assert_eq!(host.exec.as_ref().unwrap().outcome, [effect::DROP]);
                assert!(host.control.launches.is_empty());
            }
        }
    }
}

#[test]
fn a_shutdown_during_exec_leaves_nothing() {
    for shape in SHAPES {
        for ends_too in [false, true] {
            // The new program is there and ends with the others.
            let mut host = Host::execs(shape, vec![ends(reason::EXITED, 0)]);
            // A host answers `REPLACE` before it reports anything else.
            host.deliver(host.pending.len() - 1);
            host.pending.push(vec![fact(fact::SHUTDOWN, 0, 0, 0)]);
            if ends_too {
                host.pending.push(vec![ends(reason::EXITED, 137)]);
            }
            explore(host, &|host| {
                host.exec_is_over(&[effect::START, effect::DROP]);
                assert_eq!(host.done, Some(0));
            });
        }
    }
}

#[test]
fn a_process_that_dies_during_exec_ends_as_soon_as_any_other() {
    use super::launching_tests::IN_GROUP;
    // As without an exec, a Worker that was still loading gets longer, and so
    // does one in a memory group.
    for (task, canceled, wait) in [(PID, false, 100), (PID, true, 5000), (IN_GROUP, false, 5000)] {
        let mut control = ProgramControl::new();
        let replaced = effects(&mut control, &[
            fact(fact::ENDED, 1, task, reason::REPLACED),
            fact(fact::WORKER, 1, task, fence::PROVEN),
            fact(fact::WORKER, 1, THREADS[0], fence::NONE_YET),
        ]);
        assert_eq!(timer(&replaced), Some(5000));
        let old_timer = fact(fact::TIMER, 1, task, replaced[0].a);
        let ended = effects(&mut control, &[Record { b: 137, ..fact(fact::ENDED, 1, task, reason::EXITED) }]);
        let kinds: Vec<u32> = ended.iter().map(|effect| effect.kind).collect();
        assert_eq!(kinds, [effect::PUBLISH_EXIT, effect::CLEAR_TIMER, effect::CANCEL_STARTUP, effect::WAKE]);
        assert_eq!(ended[2].task, THREADS[0]);
        // The timer can have fired already.
        assert!(effects(&mut control, &[old_timer]).is_empty());
        if canceled {
            effects(&mut control, &[fact(fact::STARTUP_CANCELED, 1, THREADS[0], 0)]);
        }
        let waiting = effects(&mut control, &[fact(fact::WOKEN, 1, task, ended[3].a)]);
        assert_eq!(timer(&waiting), Some(wait));
        let stops = effects(&mut control, &[fact(fact::TIMER, 1, task, waiting[0].a)]);
        assert!(stops.iter().any(|effect| (effect.kind, effect.task) == (effect::END_WORKER, THREADS[0])));
    }
}

#[test]
fn a_late_failure_of_a_replaced_image_is_not_its_successors() {
    let mut host = Host::execs(&[Behavior::Leaves], vec![fact(fact::SUCCEEDED, 1, PID, 0)]);
    host.superseded = true;
    while !host.pending.is_empty() {
        let mut facts = host.pending.remove(0);
        if facts[0].kind == fact::SUCCEEDED {
            // Both facts in one report: the successor is there when this one
            // fails.
            facts.push(ends(reason::FAILED, 139));
            host.report(facts);
        } else {
            host.pending.insert(0, facts);
            host.deliver(0);
        }
    }
    host.exec_is_over(&[effect::START]);
    assert!(host.published.is_empty() && host.recorded.is_empty());
}

fn effects(control: &mut ProgramControl, facts: &[Record]) -> Vec<Record> {
    let mut out = Vec::new();
    if let Some(end) = facts.iter().find(|fact| fact.kind == fact::ENDED) && !control.programs.contains_key(&end.program) {
        control.runs(end.program, end.task);
    }
    control.report(&mut NoLaunches::default(), facts, &mut out).unwrap();
    out
}

fn timer(effects: &[Record]) -> Option<u32> {
    effects.iter().find(|effect| effect.kind == effect::SET_TIMER).map(|effect| effect.b)
}

#[test]
fn a_worker_that_was_still_loading_gets_longer() {
    for (canceled, wait) in [(false, 100), (true, 5000)] {
        let mut control = ProgramControl::new();
        let out = effects(&mut control, &[
            fact(fact::ENDED, 1, PID, reason::EXITED),
            fact(fact::WORKER, 1, PID, fence::NONE_YET),
            fact(fact::WORKER, 1, THREADS[0], fence::NONE_YET),
        ]);
        let wake = out.iter().find(|effect| effect.kind == effect::WAKE).unwrap().a;
        if canceled {
            effects(&mut control, &[fact(fact::STARTUP_CANCELED, 1, THREADS[0], 0)]);
        }
        assert_eq!(timer(&effects(&mut control, &[fact(fact::WOKEN, 1, PID, wake)])), Some(wait));
    }
}

#[test]
fn pages_of_a_memory_group_are_worth_a_longer_wait() {
    use super::launching_tests::IN_GROUP;
    for (task, joined, wait) in [(IN_GROUP, 0, 5000), (IN_GROUP, 1, 5000), (100, 1, 100)] {
        let mut control = ProgramControl::new();
        let mut woken = effects(&mut control, &[
            Record { b: 9, ..fact(fact::ENDED, 5, task, reason::EXITED) },
            fact(fact::WORKER, 5, task, fence::NONE_YET),
        ]);
        let wake = woken.pop().unwrap();
        let waiting = effects(&mut control, &[fact(fact::WOKEN, 5, task, wake.a)]);
        assert_eq!(timer(&waiting), Some(wait));
        // The fence never comes. An engine that ended the thread for sure
        // makes up for it.
        effects(&mut control, &[fact(fact::TIMER, 5, task, waiting[0].a)]);
        effects(&mut control, &[fact(fact::WORKER_GONE, 5, task, joined)]);
        effects(&mut control, &[fact(fact::DETACHED, 5, task, detached::DONE)]);
        let release = effects(&mut control, &[fact(fact::VIEWS_RELEASED, 5, task, 1)]);
        assert_eq!((release[0].kind, release[0].a), (effect::RELEASE_MEMORY, joined));
    }
}

/// How a program with one Worker, about which `facts` are known, is gone once
/// that Worker made no call.
fn outcome_without_a_call(first_fence: u32, facts: &[Record], unreachable: u32) -> u32 {
    let mut control = ProgramControl::new();
    let out = effects(&mut control, &[
        fact(fact::ENDED, 1, PID, reason::EXITED),
        fact(fact::WORKER, 1, PID, first_fence),
    ]);
    effects(&mut control, facts);
    control.told_while_computing(PID, PID, 1);
    let wake = out.iter().find(|effect| effect.kind == effect::WAKE).unwrap().a;
    let waiting = effects(&mut control, &[fact(fact::WOKEN, 1, PID, wake)]);
    if let Some(timer) = waiting.iter().find(|effect| effect.kind == effect::SET_TIMER) {
        effects(&mut control, &[fact(fact::TIMER, 1, PID, timer.a)]);
    }
    // The host says this of every Worker that exits, also of one that it ends.
    effects(&mut control, &[fact(fact::FENCE, 1, PID, fence::NEVER)]);
    effects(&mut control, &[fact(fact::WORKER_GONE, 1, PID, 0)]);
    effects(&mut control, &[fact(fact::DETACHED, 1, PID, detached::DONE)]);
    let last = effects(&mut control, &[fact(fact::VIEWS_RELEASED, 1, PID, unreachable)]);
    assert_eq!(last.iter().find(|effect| effect.kind == effect::RELEASE_MEMORY).unwrap().a,
        (first_fence == fence::PROVEN) as u32);
    last.iter().find(|effect| effect.kind == effect::FINISHED).unwrap().a
}

#[test]
fn only_a_thread_that_ran_the_program_is_said_to_make_no_more_calls() {
    assert_eq!(outcome_without_a_call(fence::NONE_YET, &[], 1), outcome::NO_MORE_CALLS);
    let canceled = fact(fact::STARTUP_CANCELED, 1, PID, 0);
    assert_eq!(outcome_without_a_call(fence::NONE_YET, &[canceled], 1), outcome::FORCED, "it was loading");
    assert_eq!(outcome_without_a_call(fence::NEVER, &[], 1), outcome::FORCED, "it crashed");
    assert_eq!(outcome_without_a_call(fence::NONE_YET, &[], 0), outcome::FORCED, "the host kept a view");
    assert_eq!(outcome_without_a_call(fence::PROVEN, &[], 1), outcome::EXACT);
}

#[test]
fn an_exit_is_published_before_anything_is_stopped() {
    let mut control = ProgramControl::new();
    let out = effects(&mut control, &[
        fact(fact::ENDED, 1, PID, reason::FAILED),
        fact(fact::WORKER, 1, PID, fence::NONE_YET),
    ]);
    let kinds: Vec<u32> = out.iter().map(|effect| effect.kind).collect();
    assert_eq!(kinds, [effect::RECORD_FAILURE, effect::PUBLISH_EXIT, effect::CANCEL_STARTUP, effect::WAKE]);
}

#[test]
fn a_malformed_report_changes_nothing() {
    let end = fact(fact::ENDED, 1, PID, reason::EXITED);
    for wrong in [
        fact(0, 1, PID, 0),
        fact(99, 1, PID, 0),
        fact(fact::ENDED, 0, PID, reason::EXITED),
        fact(fact::ENDED, 1, PID, 0),
        fact(fact::WORKER, 2, PID, 0),
        fact(fact::FENCE, 1, PID, 3),
        fact(fact::WORKER_GONE, 1, PID, 2),
        fact(fact::SHUTDOWN, 1, 0, 0),
    ] {
        let mut control = ProgramControl::new();
        let mut out = Vec::new();
        assert_eq!(control.report(&mut NoLaunches::default(), &[end, wrong], &mut out), Err(Errno::EINVAL), "{wrong:?}");
        assert!(out.is_empty() && control == ProgramControl::new());
    }
}

#[test]
fn an_answer_to_an_earlier_request_is_ignored() {
    let mut control = ProgramControl::new();
    let wake = |out: &[Record]| out.iter().find(|effect| effect.kind == effect::WAKE).unwrap().a;
    let worker = fact(fact::WORKER, 1, PID, fence::NONE_YET);
    let woken = wake(&effects(&mut control, &[fact(fact::ENDED, 1, PID, reason::EXITED), worker]));
    assert!(effects(&mut control, &[fact(fact::WOKEN, 1, PID, woken + 1)]).is_empty());
    let out = effects(&mut control, &[fact(fact::WOKEN, 1, PID, woken)]);
    assert!(timer(&out).is_some());
    assert!(effects(&mut control, &[fact(fact::TIMER, 1, PID, woken)]).is_empty());
    assert!(!effects(&mut control, &[fact(fact::TIMER, 1, PID, out[0].a)]).is_empty());
}

fn wire(facts: &[Record]) -> Vec<u8> {
    let mut bytes = vec![0; facts.len() * RECORD_BYTES];
    for (fact, bytes) in facts.iter().zip(bytes.chunks_mut(RECORD_BYTES)) {
        fact.encode(bytes).unwrap();
    }
    bytes
}

#[test]
fn effects_that_do_not_fit_wait_for_the_next_report() {
    let facts = [
        fact(fact::ENDED, 1, PID, reason::EXITED),
        fact(fact::WORKER, 1, PID, fence::NONE_YET),
        fact(fact::WORKER, 1, THREADS[0], fence::NONE_YET),
        fact(fact::WORKER, 1, THREADS[1], fence::NONE_YET),
    ];
    let expected = effects(&mut ProgramControl::new(), &facts);
    let mut control = ProgramControl::new();
    control.runs(1, PID);
    let mut out = [0; 2 * RECORD_BYTES];
    let mut got = Vec::new();
    let mut report = wire(&facts);
    loop {
        let written = control.report_wire(&mut NoLaunches::default(), &report, &mut out).unwrap();
        got.extend(out[..written].chunks(RECORD_BYTES).map(|bytes| Record::decode(bytes).unwrap()));
        report.clear();
        if written < out.len() {
            break;
        }
    }
    assert_eq!(got, expected);
}

#[test]
fn a_report_of_the_wrong_size_is_refused() {
    let mut control = ProgramControl::new();
    let report = wire(&[fact(fact::SHUTDOWN, 0, 0, 0)]);
    let mut out = [0; RECORD_BYTES];
    assert_eq!(control.report_wire(&mut NoLaunches::default(), &report[1..], &mut out), Err(Errno::EINVAL));
    assert_eq!(control.report_wire(&mut NoLaunches::default(), &report, &mut out[1..]), Err(Errno::EINVAL));
    assert_eq!(control.report_wire(&mut NoLaunches::default(), &report, &mut []), Err(Errno::EINVAL));
    assert!(control == ProgramControl::new());
}
