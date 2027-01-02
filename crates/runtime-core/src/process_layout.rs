//! Where everything goes in a new process's memory.
//!
//! ```text
//! 0          the program's data and stack, as its linker placed them
//! control    the main thread's fork page and syscall channel
//! heap       brk grows from here, and mmap takes the first gap above it
//! maximum    the end of the address space
//! ```
//!
//! The kernel reads what the program needs, decides, and keeps the result.
//! The host only makes a memory of the size it is told.

use wasm_artifact::launch_facts::{LaunchFacts, read_launch_facts};
use wasm_posix_shared::Errno;
use wasm_posix_shared::channel::MIN_CHANNEL_SIZE;
use wasm_posix_shared::process_memory::{
    DEFAULT_INITIAL_PAGES, FALLBACK_BRK_BASE, MAIN_CHANNEL_PRIMARY_PAGE,
    THREAD_SLOTS_USE_HOST_DEFAULT, WASM_PAGE_SIZE,
};

use crate::process::Process;
use crate::thread_slots::ThreadSlots;

const PAGE: u64 = WASM_PAGE_SIZE as u64;

/// The most pages any program gets: one less than 4 GiB, so that the address
/// where its memory ends fits in 32 bits.
pub(crate) const MOST_PAGES: u32 = 65_535;

/// What the computer allows a process.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub maximum_pages: u32,
    /// Threads of a program that does not say how many it may have.
    pub threads: u32,
}

impl Limits {
    /// Those of the next program of `proc`, where the computer has these.
    pub(crate) fn of_next(self, proc: &Process) -> Self {
        let [pages, threads] = proc.first_limits;
        Self {
            maximum_pages: if pages != 0 { pages } else { self.maximum_pages },
            threads: if threads != 0 { threads } else { self.threads },
        }
    }
}

/// The pages the kernel and host use for the main thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ControlArea {
    pub first_page: u64,
    pub channel_page: u64,
    /// The first page after it.
    pub end_page: u64,
}

impl ControlArea {
    /// Place it after `heap_base` and what the program's memory starts with.
    pub fn place(minimum_pages: u64, heap_base: u64) -> Result<Self, Errno> {
        let first_page = heap_base.div_ceil(PAGE).max(minimum_pages);
        let channel_page = first_page
            .checked_add(u64::from(MAIN_CHANNEL_PRIMARY_PAGE))
            .ok_or(Errno::ENOMEM)?;
        let end_page = channel_page
            .checked_add((MIN_CHANNEL_SIZE as u64).div_ceil(PAGE))
            .ok_or(Errno::ENOMEM)?;
        Ok(Self { first_page, channel_page, end_page })
    }
}

/// How many threads a program may have, by its own declaration.
pub(crate) fn thread_limit(declared: Option<i32>, default: u32) -> Result<u32, Errno> {
    match declared {
        None | Some(THREAD_SLOTS_USE_HOST_DEFAULT) => Ok(default),
        Some(count) => u32::try_from(count).map_err(|_| Errno::ENOEXEC),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessLayout {
    pub pointer_width: u8,
    /// How large the memory is at the start, and how large it may become.
    pub initial_pages: u32,
    pub maximum_pages: u32,
    /// The main thread's syscall channel.
    pub channel: u64,
    heap: u64,
    threads: u32,
    tls: (u64, u64),
}

impl ProcessLayout {
    /// Lay out the memory of `program`. `ENOMEM` when it does not fit in what
    /// the computer allows, `ENOEXEC` when it contradicts itself.
    pub fn of(program: &[u8], limits: Limits) -> Result<Self, Errno> {
        Self::for_facts(read_launch_facts(program).ok_or(Errno::ENOEXEC)?, limits)
    }

    fn for_facts(facts: LaunchFacts, limits: Limits) -> Result<Self, Errno> {
        let maximum = facts.maximum_pages.unwrap_or(u64::MAX).min(u64::from(limits.maximum_pages.min(MOST_PAGES)));
        let minimum = facts.minimum_pages.max(u64::from(DEFAULT_INITIAL_PAGES));
        let heap_base = facts.heap_base.unwrap_or(u64::from(FALLBACK_BRK_BASE));
        let control = ControlArea::place(minimum, heap_base)?;
        if control.end_page > maximum {
            return Err(Errno::ENOMEM);
        }
        // Programs older than these exports keep to one page of TLS.
        let tls = facts.tls.unwrap_or((PAGE, 1));
        let layout = Self {
            pointer_width: facts.pointer_width,
            initial_pages: control.end_page as u32,
            maximum_pages: maximum as u32,
            channel: control.channel_page * PAGE,
            heap: control.end_page * PAGE,
            threads: thread_limit(facts.thread_slots, limits.threads)?,
            tls,
        };
        layout.thread_slots().map_err(|_| Errno::ENOEXEC)?;
        Ok(layout)
    }

    fn thread_slots(&self) -> Result<ThreadSlots, Errno> {
        let mut slots = ThreadSlots::default();
        slots.configure(self.threads, self.tls.0, self.tls.1)?;
        Ok(slots)
    }

    /// Give `proc`, which has just got a new and empty address space, this
    /// layout.
    pub(crate) fn install(&self, proc: &mut Process) {
        let heap = self.heap as usize;
        proc.memory.set_brk_base(heap);
        proc.memory.set_address_space_end(self.maximum_pages as usize * PAGE as usize);
        proc.memory.set_mmap_base(heap);
        // `for_facts` has made them once.
        proc.thread_slots = self.thread_slots().unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits { maximum_pages: 1000, threads: 9 };
    const FACTS: LaunchFacts = LaunchFacts {
        pointer_width: 4,
        minimum_pages: 20,
        maximum_pages: Some(16384),
        heap_base: Some(30 * PAGE + 1),
        thread_slots: None,
        tls: Some((100, 16)),
    };

    #[test]
    fn the_control_area_follows_the_program_and_the_heap_follows_it() {
        let layout = ProcessLayout::for_facts(FACTS, LIMITS).unwrap();
        // Page 31 is the first free one: fork page, two channel pages.
        assert_eq!((layout.channel, layout.heap), (32 * PAGE, 34 * PAGE));
        assert_eq!((layout.initial_pages, layout.maximum_pages), (34, 1000));
        assert_eq!((layout.threads, layout.tls), (9, (100, 16)));

        let early = ProcessLayout::for_facts(LaunchFacts { heap_base: Some(5), ..FACTS }, LIMITS).unwrap();
        assert_eq!(early.channel, 21 * PAGE);
        let none = LaunchFacts { heap_base: None, tls: None, ..FACTS };
        let old = ProcessLayout::for_facts(none, LIMITS).unwrap();
        assert_eq!((old.channel, old.tls), (u64::from(FALLBACK_BRK_BASE) + PAGE, (PAGE, 1)));
        let small = LaunchFacts { minimum_pages: 0, heap_base: Some(0), ..FACTS };
        assert_eq!(
            ProcessLayout::for_facts(small, LIMITS).unwrap().initial_pages,
            DEFAULT_INITIAL_PAGES + 3,
        );
    }

    #[test]
    fn a_program_gets_no_more_than_it_and_the_computer_allow() {
        let pages = |maximum, limit| {
            let facts = LaunchFacts { maximum_pages: maximum, ..FACTS };
            ProcessLayout::for_facts(facts, Limits { maximum_pages: limit, ..LIMITS })
                .map(|layout| layout.maximum_pages)
        };
        assert_eq!(pages(Some(500), 1000), Ok(500));
        assert_eq!(pages(None, 1000), Ok(1000));
        assert_eq!(pages(None, 34), Ok(34));
        assert_eq!(pages(None, 33), Err(Errno::ENOMEM));
        let huge = LaunchFacts { minimum_pages: u64::MAX, ..FACTS };
        assert_eq!(ProcessLayout::for_facts(huge, LIMITS), Err(Errno::ENOMEM));
        assert_eq!(ProcessLayout::of(b"text", LIMITS), Err(Errno::ENOEXEC));
    }

    #[test]
    fn a_program_says_how_many_threads_it_may_have() {
        let threads = |declared| {
            ProcessLayout::for_facts(LaunchFacts { thread_slots: declared, ..FACTS }, LIMITS)
                .map(|layout| layout.threads)
        };
        assert_eq!(threads(Some(-1)), Ok(9));
        assert_eq!(threads(Some(0)), Ok(0));
        assert_eq!(threads(Some(3)), Ok(3));
        assert_eq!(threads(Some(-2)), Err(Errno::ENOEXEC));
        let odd = LaunchFacts { tls: Some((8, 3)), ..FACTS };
        assert_eq!(ProcessLayout::for_facts(odd, LIMITS), Err(Errno::ENOEXEC));
    }

    #[test]
    fn a_program_that_declares_more_than_the_default_gets_it() {
        let gib = |pages: u32| pages as usize * PAGE as usize;
        for (declared, allowed, end) in [
            (Some(65_536), 65_536, gib(65_535)),
            (Some(40_000), 65_535, gib(40_000)),
            (Some(40_000), 16_384, gib(16_384)),
            (Some(16_384), 65_535, gib(16_384)),
        ] {
            let facts = LaunchFacts { maximum_pages: declared, ..FACTS };
            let layout = ProcessLayout::for_facts(facts, Limits { maximum_pages: allowed, ..LIMITS }).unwrap();
            let mut proc = Process::new(77);
            layout.install(&mut proc);
            let memory = proc.memory.layout_metadata();
            assert_eq!((memory.max_addr, memory.brk_limit), (end, end));
        }
    }

    #[test]
    fn installing_it_sets_the_heap_the_ceiling_and_the_thread_slots() {
        let mut proc = Process::new(77);
        let layout = ProcessLayout::for_facts(FACTS, LIMITS).unwrap();
        layout.install(&mut proc);
        let memory = proc.memory.layout_metadata();
        assert_eq!((memory.initial_brk, memory.mmap_base), (34 * PAGE as usize, 34 * PAGE as usize));
        assert_eq!(memory.max_addr, 1000 * PAGE as usize);
        assert_eq!(memory.reserved_until, 34 * PAGE as usize);
        let slot = proc.thread_slots.take(&mut proc.memory, crate::thread_slots::SlotUse::Thread, 9);
        assert_eq!(slot.unwrap().tls_length, 100);
    }
}
