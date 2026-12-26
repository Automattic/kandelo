//! Decides when a machine's programs get memory, and how they end.
//!
//! A host owns what only an engine can own: Workers, memories, timers. It
//! reports what it saw as facts and performs the effects this module answers
//! with. Which facts matter, what happens in which order, how long to wait
//! and when memory may be given up are decided here, once for every host.
//! The records are in `wasm_posix_shared::program_control`.
//!
//! Facts only change what is known. After each report, `Program::advance`
//! moves each program as far as that allows. So facts may arrive in any
//! order, late, or twice.
//!
//! Only programs that are ending are known here. One is forgotten once its
//! memory is given up.

mod ending;
mod memory;
#[cfg(test)]
mod memory_tests;
#[cfg(test)]
mod tests;

use alloc::{collections::{BTreeMap, VecDeque}, vec::Vec};
use ending::{Program, Step};
use memory::Memories;
use wasm_posix_shared::Errno;
use wasm_posix_shared::program_control::{
    RECORD_BYTES, Record, detach, detached, effect, fact, fence, reason,
};

/// How long the programs of a machine that shuts down get to leave by
/// themselves before the kernel ends them by force.
///
/// [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK] Where the defect is
/// present, only a Worker that left by itself gives its thread and memory
/// back.
const COOPERATIVE_EXIT_MS: u32 = 1500;

#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct ProgramControl {
    programs: BTreeMap<u64, Program>,
    memories: Memories,
    shutdown: Option<Shutdown>,
    /// The number the last `WAKE` or `SET_TIMER` carried. An answer with
    /// another number is about something that no longer matters.
    sequence: u32,
    /// Effects that did not fit into what the last wire report offered.
    undelivered: VecDeque<Record>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Shutdown {
    woken: bool,
    /// The `WAKE` for the whole machine, then the timer for leaving.
    awaited: u32,
    forced: bool,
    total: u32,
    reported: Option<(u32, u32, bool)>,
}

impl ProgramControl {
    pub const fn new() -> Self {
        Self {
            programs: BTreeMap::new(),
            memories: Memories::new(),
            shutdown: None,
            sequence: 0,
            undelivered: VecDeque::new(),
        }
    }

    /// Take in one report and answer with what the host does now, in order.
    /// A report that is refused changes nothing.
    pub fn report(&mut self, facts: &[Record], out: &mut Vec<Record>) -> Result<(), Errno> {
        validate(facts)?;
        for fact in facts {
            self.learn(fact, out);
        }
        self.advance(out);
        Ok(())
    }

    /// `report` for a host on the other side of a Wasm boundary: both lists
    /// are encoded records, and the result is the number of bytes written to
    /// `out`. When it fills `out`, there may be more: the host asks with an
    /// empty report before it performs any.
    pub fn report_wire(&mut self, facts: &[u8], out: &mut [u8]) -> Result<usize, Errno> {
        if out.is_empty() || !out.len().is_multiple_of(RECORD_BYTES) {
            return Err(Errno::EINVAL);
        }
        let facts = facts.chunks(RECORD_BYTES).map(Record::decode).collect::<Result<Vec<_>, _>>()?;
        let mut effects = Vec::new();
        self.report(&facts, &mut effects)?;
        self.undelivered.extend(effects);
        let mut written = 0;
        for bytes in out.chunks_mut(RECORD_BYTES) {
            let Some(effect) = self.undelivered.pop_front() else { break };
            effect.encode(bytes)?;
            written += RECORD_BYTES;
        }
        Ok(written)
    }

    fn learn(&mut self, fact: &Record, out: &mut Vec<Record>) {
        match fact.kind {
            fact::SHUTDOWN => {
                self.memories.close(out);
                return self.begin_shutdown(out);
            }
            fact::WOKEN | fact::TIMER if fact.program == 0 => return self.learn_shutdown(fact),
            fact::ENDED | fact::LIVE => {
                let program = self
                    .programs
                    .entry(fact.program)
                    .or_insert_with(|| Program::new(fact.program, fact.task));
                if fact.kind == fact::ENDED {
                    program.ended(fact.a, fact.b, fact.c);
                }
                return;
            }
            fact::MEMORY_LIMITS..=fact::MEMORY_COLLECTED => {
                return self.memories.learn(fact, &mut self.sequence, out);
            }
            fact::TIMER if !self.programs.contains_key(&fact.program) => {
                return self.memories.timer(fact.program, fact.a, out);
            }
            _ => {}
        }
        // A fact about a program that is gone has nothing left to change.
        let Some(program) = self.programs.get_mut(&fact.program) else {
            return;
        };
        match fact.kind {
            fact::WORKER => program.add_worker(fact.task, fact.a),
            fact::STARTUP_CANCELED => program.startup_canceled(fact.task),
            fact::FENCE => program.fenced(fact.task, fact.a),
            fact::WORKER_GONE => program.worker_gone(fact.task),
            fact::WOKEN | fact::TIMER => program.arrived(fact.a),
            fact::DETACHED => program.detached(fact.a),
            fact::VIEWS_RELEASED => program.views_released(fact.a == 1),
            fact::SUCCEEDED => program.succeeded(),
            _ => unreachable!("validated"),
        }
    }

    fn advance(&mut self, out: &mut Vec<Record>) {
        let sequence = &mut self.sequence;
        self.programs.retain(|_, program| program.advance(sequence, out) != Step::Gone);
        self.memories.advance(sequence, out);
        self.advance_shutdown(out);
    }

    fn begin_shutdown(&mut self, out: &mut Vec<Record>) {
        if self.shutdown.is_some() {
            return;
        }
        let awaited = next(&mut self.sequence);
        out.push(Record { kind: effect::WAKE, a: awaited, ..Record::default() });
        self.shutdown =
            Some(Shutdown { woken: false, awaited, forced: false, total: 0, reported: None });
    }

    fn learn_shutdown(&mut self, fact: &Record) {
        let Some(shutdown) = &mut self.shutdown else { return };
        if fact.a != shutdown.awaited {
            return;
        }
        if fact.kind == fact::WOKEN {
            shutdown.woken = true;
        } else if shutdown.woken {
            shutdown.forced = true;
        }
    }

    fn advance_shutdown(&mut self, out: &mut Vec<Record>) {
        let Some(shutdown) = &mut self.shutdown else { return };
        if !shutdown.woken {
            shutdown.total = self.programs.len() as u32;
            return;
        }
        let timer = |kind, a, b| Record { kind, a, b, ..Record::default() };
        if shutdown.reported.is_none() && !self.programs.is_empty() {
            shutdown.awaited = next(&mut self.sequence);
            out.push(timer(effect::SET_TIMER, shutdown.awaited, COOPERATIVE_EXIT_MS));
        }
        if shutdown.forced {
            for program in self.programs.values_mut() {
                program.force();
            }
        }
        let sequence = &mut self.sequence;
        // What could not be detached is tried once more, last: whatever was
        // in its way may be gone with the others.
        if self.programs.values().all(Program::is_retained) {
            for program in self.programs.values_mut() {
                program.retry();
            }
        }
        self.programs.retain(|_, program| program.advance(sequence, out) != Step::Gone);

        let left = self.programs.len() as u32;
        shutdown.total = shutdown.total.max(left);
        let progress = (shutdown.total - left, shutdown.total, shutdown.forced);
        if shutdown.reported != Some(progress) {
            shutdown.reported = Some(progress);
            out.push(Record {
                kind: effect::SHUTDOWN_PROGRESS,
                a: progress.0,
                b: progress.1,
                c: progress.2 as u32,
                ..Record::default()
            });
        }
        if self.programs.values().all(Program::is_abandoned) {
            out.push(Record { kind: effect::CLEAR_TIMER, ..Record::default() });
            out.push(Record { kind: effect::SHUTDOWN_DONE, a: left, ..Record::default() });
            self.programs.clear();
            self.shutdown = None;
        }
    }
}

fn next(sequence: &mut u32) -> u32 {
    *sequence = sequence.wrapping_add(1);
    *sequence
}

/// Refuse a report that no host would make, before any of it is learned.
fn validate(facts: &[Record]) -> Result<(), Errno> {
    let mut subject = None;
    for fact in facts {
        let valid = match fact.kind {
            fact::ENDED if fact.a == reason::ABANDONED => fact.b <= detach::REMOVE_PROCESS,
            fact::ENDED => (reason::EXITED..=reason::REPLACED).contains(&fact.a),
            fact::LIVE => true,
            fact::WORKER => subject == Some(fact.program) && fact.a <= fence::NEVER,
            fact::FENCE => fact.a <= fence::NEVER,
            fact::DETACHED => fact.a <= detached::FAILED,
            fact::VIEWS_RELEASED => fact.a <= 1,
            fact::STARTUP_CANCELED | fact::WORKER_GONE | fact::SUCCEEDED => true,
            fact::SHUTDOWN => fact.program == 0,
            fact::WOKEN | fact::TIMER => true,
            fact::MEMORY_LIMITS => fact.program == 0 && fact.a != 0 && fact.b != 0,
            fact::MEMORY_WANTED | fact::MEMORY_MADE => fact.a != 0,
            fact::MEMORY_ENDED => fact.b <= 1,
            fact::MEMORY_REFUSED | fact::MEMORY_UNWANTED | fact::MEMORY_COLLECTED => true,
            _ => false,
        };
        let about_machine = matches!(
            fact.kind,
            fact::SHUTDOWN | fact::WOKEN | fact::TIMER | fact::MEMORY_LIMITS
        );
        if !valid || (fact.program == 0 && !about_machine) {
            return Err(Errno::EINVAL);
        }
        if matches!(fact.kind, fact::ENDED | fact::LIVE) {
            subject = Some(fact.program);
        }
    }
    Ok(())
}
