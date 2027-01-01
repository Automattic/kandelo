//! Decides when a host may make the memory of a program.
//!
//! No engine lets a host free a `WebAssembly.Memory`: its pages go when the
//! engine collects it, and nothing says when that will be. So a burst of short
//! programs could make memories faster than old ones go. Two rules keep that
//! in check. An ended memory counts for a while as if it were still there,
//! and new ones wait while too many count. When the engine itself refuses a
//! memory, the request is tried again as long as ended ones are left to
//! collect.
//!
//! A host whose engine frees memory at once says so, and none of this waits.
//!
//! What the computer's programs may have together is a limit of its own. A
//! request over it fails only when nothing is on its way out any more. Until
//! then it waits for the programs that are ending: a parent has often been
//! told of a child's end, and starts the next, while the first still has its
//! memory. No timer is needed for that, because every program that ends gets
//! there in bounded time.

use alloc::{collections::{BTreeMap, BTreeSet}, vec::Vec};
use wasm_posix_shared::Errno;
use wasm_posix_shared::program_control::{Record, effect, fact};

/// How long an ended memory counts, and how many may count before new ones
/// wait.
///
/// WHY: a pace, not an estimate of when an engine collects. In a Node build
/// workload it kept uncollected memories near what V8 keeps up with; without
/// it peak RSS rose by more than a gigabyte
/// (`docs/measurements/2026-12-14-process-memory-retirement-admission.md`).
const COUNTED_MS: u32 = 50;
const MOST_COUNTED: usize = 16;
const MOST_COUNTED_PAGES: u64 = 256 * 1024 * 1024 / 65536;
/// How long a request waits for room before the caller is told to try again.
const ROOM_MS: u32 = 250;
/// After a refusal by the engine: how long until the next try if no memory is
/// collected before, and how many such waits. WebKit's limit is near ordinary process
/// counts, and an ended Worker keeps its memory until it is destroyed.
const RETRY_MS: u32 = 50;
const MOST_WAITS: u32 = 100;
/// Ended memories to remember until the host reports them collected.
const MOST_UNCOLLECTED: usize = 256;

#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub(super) struct Memories {
    /// `None` until the host says what it has.
    limits: Option<Limits>,
    /// By the number of the memory, in the order they were asked for.
    wanted: BTreeMap<u64, Wanted>,
    /// The host is making it.
    making: BTreeMap<u64, Wanted>,
    live: BTreeSet<u64>,
    /// The pages of all of `live`. Programs can grow their memory themselves,
    /// so the host counts again for every request.
    live_pages: u64,
    ended: Vec<Ended>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Limits {
    memories: u32,
    pages: u32,
}

#[derive(Clone, Default, PartialEq, Eq, Hash)]
struct Wanted {
    pages: u32,
    /// The number of the timer it waits for, if it waits.
    timer: Option<u32>,
    /// The engine refused it, and nothing has changed since.
    refused: bool,
    /// How often it waited for a collection in vain.
    waits: u32,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Ended {
    memory: u64,
    pages: u32,
    /// The number of the timer until which it counts.
    counts: Option<u32>,
    collected: bool,
}

impl Memories {
    pub const fn new() -> Self {
        Self {
            limits: None,
            wanted: BTreeMap::new(),
            making: BTreeMap::new(),
            live: BTreeSet::new(),
            live_pages: 0,
            ended: Vec::new(),
        }
    }

    /// The pages that programs may have together, and those they had when one
    /// last asked for memory. `None` until the host says what it has.
    pub fn pages(&self) -> Option<(u64, u64)> {
        Some((u64::from(self.limits.as_ref()?.pages), self.live_pages))
    }

    /// `more` is whether programs that are ending will give up memory.
    pub fn learn(&mut self, fact: &Record, more: bool, sequence: &mut u32, out: &mut Vec<Record>) {
        let memory = fact.program;
        match fact.kind {
            fact::MEMORY_LIMITS => {
                self.limits = Some(Limits { memories: fact.a, pages: fact.b });
            }
            fact::MEMORY_WANTED => {
                self.live_pages = u64::from(fact.b);
                self.wanted.insert(memory, Wanted { pages: fact.a, ..Wanted::default() });
            }
            fact::MEMORY_MADE => {
                if self.making.remove(&memory).is_some() {
                    self.live.insert(memory);
                    self.live_pages += u64::from(fact.a);
                }
            }
            fact::MEMORY_REFUSED => self.refused(memory, more, sequence, out),
            fact::MEMORY_UNWANTED => {
                self.wanted.remove(&memory);
                self.making.remove(&memory);
            }
            fact::MEMORY_ENDED => {
                if !self.live.remove(&memory) {
                    return;
                }
                self.live_pages = self.live_pages.saturating_sub(u64::from(fact.a));
                if fact.b == 1 {
                    self.try_refused_again();
                    return;
                }
                let timer = set_timer(memory, COUNTED_MS, sequence, out);
                self.ended.push(Ended {
                    memory,
                    pages: fact.a,
                    counts: Some(timer),
                    collected: false,
                });
            }
            fact::MEMORY_COLLECTED => {
                if let Some(ended) = self.ended.iter_mut().find(|ended| ended.memory == memory) {
                    ended.collected = true;
                    self.try_refused_again();
                }
            }
            _ => unreachable!("validated"),
        }
    }

    pub fn timer(&mut self, memory: u64, sequence: u32, out: &mut Vec<Record>) {
        if let Some(ended) = self.ended.iter_mut().find(|ended| ended.memory == memory) {
            if ended.counts == Some(sequence) {
                ended.counts = None;
            }
            return;
        }
        let Some(wanted) = self.wanted.get_mut(&memory) else { return };
        if wanted.timer != Some(sequence) {
            return;
        }
        wanted.timer = None;
        if wanted.refused {
            wanted.refused = false;
            wanted.waits += 1;
        } else {
            self.wanted.remove(&memory);
            refuse(memory, Errno::EAGAIN, out);
        }
    }

    /// No program can start any more.
    pub fn close(&mut self, out: &mut Vec<Record>) {
        for memory in core::mem::take(&mut self.wanted).into_keys() {
            refuse(memory, Errno::EAGAIN, out);
        }
    }

    /// Let the host make what there is room for. `more` is as in `learn`.
    pub fn advance(&mut self, more: bool, sequence: &mut u32, out: &mut Vec<Record>) {
        self.forget_ended();
        let Some(limits) = self.limits.clone() else { return };
        let room = self.has_room(&limits);
        let ready: Vec<u64> = self
            .wanted
            .iter()
            .filter(|(_, wanted)| !wanted.refused)
            .map(|(memory, _)| *memory)
            .collect();
        let mut behind = false;
        for memory in ready {
            let wanted = self.wanted.get_mut(&memory).expect("just listed");
            let possible = wanted.pages <= limits.pages;
            if possible && behind {
                wanted.timer = None;
                continue;
            }
            if possible && !room {
                if wanted.timer.is_none() {
                    wanted.timer = Some(set_timer(memory, ROOM_MS, sequence, out));
                }
                continue;
            }
            let pages: u64 = self.making.values().map(|made| u64::from(made.pages)).sum();
            let fits = self.live.len() + self.making.len() < limits.memories as usize
                && self.live_pages + pages + u64::from(wanted.pages) <= u64::from(limits.pages);
            if possible && !fits && more {
                // Those asked for later wait behind it. They would otherwise
                // take what it waits for, again and again.
                wanted.timer = None;
                behind = true;
                continue;
            }
            let mut wanted = self.wanted.remove(&memory).expect("just listed");
            if fits {
                wanted.timer = None;
                self.making.insert(memory, wanted);
                out.push(Record { kind: effect::MAKE_MEMORY, program: memory, ..Record::default() });
            } else {
                refuse(memory, Errno::ENOMEM, out);
            }
        }
    }

    fn has_room(&self, limits: &Limits) -> bool {
        let counting = || self.ended.iter().filter(|ended| ended.counts.is_some());
        let pages: u64 = counting().map(|ended| u64::from(ended.pages)).sum();
        counting().count() < MOST_COUNTED
            && pages < MOST_COUNTED_PAGES.min(u64::from(limits.pages))
    }

    /// The engine refused to make it.
    fn refused(&mut self, memory: u64, more: bool, sequence: &mut u32, out: &mut Vec<Record>) {
        let Some(mut wanted) = self.making.remove(&memory) else { return };
        if !more && self.ended.iter().all(|ended| ended.collected) {
            // Programs that run have it all.
            return refuse(memory, Errno::ENOMEM, out);
        }
        if wanted.waits == MOST_WAITS {
            return refuse(memory, Errno::EAGAIN, out);
        }
        wanted.refused = true;
        wanted.timer = Some(set_timer(memory, RETRY_MS, sequence, out));
        self.wanted.insert(memory, wanted);
    }

    fn try_refused_again(&mut self) {
        for wanted in self.wanted.values_mut().filter(|wanted| wanted.refused) {
            wanted.refused = false;
            wanted.timer = None;
        }
    }

    fn forget_ended(&mut self) {
        self.ended.retain(|ended| ended.counts.is_some() || !ended.collected);
        let mut spare = self.ended.len().saturating_sub(MOST_UNCOLLECTED);
        self.ended.retain(|ended| {
            let keep = spare == 0 || ended.counts.is_some();
            if !keep {
                spare -= 1;
            }
            keep
        });
    }
}

fn set_timer(memory: u64, milliseconds: u32, sequence: &mut u32, out: &mut Vec<Record>) -> u32 {
    let number = super::next(sequence);
    out.push(Record {
        kind: effect::SET_TIMER,
        program: memory,
        a: number,
        b: milliseconds,
        ..Record::default()
    });
    number
}

fn refuse(memory: u64, errno: Errno, out: &mut Vec<Record>) {
    out.push(Record {
        kind: effect::REFUSE_MEMORY,
        program: memory,
        a: errno as u32,
        ..Record::default()
    });
}
