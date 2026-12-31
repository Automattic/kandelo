//! The generator as a Wasm module, for hosts that cannot link the crate.
//!
//! WHY a Wasm module: the JavaScript hosts run the same Rust generator in
//! each process worker, synchronously, at the moment a fork child or parent
//! resumes. The module keeps every program instance of the process it has
//! been asked about: the main program and the side modules it loaded.
//!
//! The generator does not hold the programs: it reads them from the host
//! through `env.fr_read`, its own sections and those before the code to index
//! each and then the bodies on each saved stack, so its memory does not grow with
//! the programs.
//!
//! The kernel builds and embeds this module (`crates/kernel/build/
//! fork_resume.rs`); the names and limits are
//! `wasm_posix_program_abi::abi::KANDELO_FORK_RESUME_MODULE_*`. Interface
//! version 9, all integers little-endian. It imports:
//!
//! - `env.memory`: its private memory.
//! - `env.fr_read(program, offset, length, destination) -> i32`: copy
//!   `length` bytes of loaded program `program` from `offset` to
//!   `destination` in that memory; 0 on success.
//!
//! It exports:
//!
//! - `fr_version() -> u32`: the interface version.
//! - `fr_map_length(program, length) -> i32`: the length of the resume map
//!   of a program of `length` bytes, which the host reads as number
//!   `program`, a free one as for `fr_load`; negative on failure. Indexing
//!   the program takes memory in proportion, and a memory's maximum is fixed
//!   when it is created, so the host asks before it indexes the program.
//! - `fr_load(program, length) -> i32`: index a program of `length` bytes as
//!   number `program`: one that is not in use, at most the count of those
//!   that have been. The activation count, or negative on failure.
//! - `fr_unload(program)`: forget the program and free its index. Its number
//!   may be used again.
//! - `fr_stack(count) -> pointer`: room for the stack's `count` programs,
//!   each the loaded program u32 in the order the stack first reaches it;
//!   0 on failure. Two entries may name the same loaded program: two
//!   instances of the same bytes are distinct programs of the stack.
//! - `fr_sites(count) -> pointer`: room for `count` sites, each the stack
//!   program u32 (an index into `fr_stack`'s list), the activation ordinal
//!   u32 and the call ordinal u32, outermost frame first; 0 on failure.
//! - `fr_split(count) -> i32`: where to cut the stack of the sites written
//!   there into parts to generate apart, so that the code of a large function
//!   is made once for all stacks. On success the number of parts, with the
//!   place of each one's first site as a u32 at `fr_output`, the first zero;
//!   negative on failure. A part's own stack is never cut.
//! - `fr_generate(count) -> i32`: generate the resume module for the sites
//!   written there. The module numbers the programs as the stack list
//!   does, by first appearance on the stack and not by load order, so it
//!   serves any process whose stack has the same programs in the same
//!   places. On success the module's length; negative on failure.
//! - `fr_generate_sites(count) -> i32`: the same, but generate one function
//!   per site for the site table of the stack's one program, whose
//!   guest-local continuations saved frames there. No site may repeat.
//! - `fr_output() -> pointer`: the module bytes.
//! - `fr_error() -> pointer` and `fr_error_length() -> u32`: the last
//!   failure's message.
#![cfg_attr(target_arch = "wasm32", no_std)]
#![cfg_attr(target_arch = "wasm32", no_main)]

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    panic!("the fork resume module must be built for wasm32");
}

#[cfg(target_arch = "wasm32")]
mod module {
    extern crate alloc;
    use alloc::{format, string::String, vec::Vec};
    use core::{
        alloc::{GlobalAlloc, Layout},
        cell::UnsafeCell,
    };
    use fork_resume::{Program, Sections, Site, Source, generate, generate_sites, split};
    use wasm_posix_program_abi::abi;

    const VERSION: u32 = abi::KANDELO_FORK_RESUME_MODULE_VERSION;
    /// Bytes indexing reads at a time.
    const WINDOW: usize = 1 << 20;
    /// A saved stack deeper than this is not a real fork.
    const MAX_SITES: usize = 1 << 20;
    /// Bytes per site: stack program, activation ordinal, call ordinal.
    const SITE: usize = 12;
    /// Bytes per stack program: the loaded program.
    const STACK_PROGRAM: usize = 4;

    // The name must equal `abi::KANDELO_FORK_RESUME_MODULE_IMPORT_READ`; the
    // kernel build checks it.
    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        #[link_name = "fr_read"]
        fn host_read(program: u32, offset: u32, length: u32, destination: *mut u8) -> i32;
    }

    /// A loaded program, read through the host.
    struct Host {
        program: u32,
        length: usize,
    }

    impl Source for Host {
        fn len(&self) -> usize {
            self.length
        }

        fn read(&self, offset: usize, out: &mut [u8]) -> anyhow::Result<()> {
            let end = offset.checked_add(out.len());
            anyhow::ensure!(
                end.is_some_and(|end| end <= self.length),
                "read past the end of the program"
            );
            // SAFETY: the host writes exactly `out.len()` bytes into `out`.
            let status = unsafe {
                host_read(self.program, offset as u32, out.len() as u32, out.as_mut_ptr())
            };
            anyhow::ensure!(status == 0, "the host could not read the program");
            Ok(())
        }
    }

    struct State<Value>(UnsafeCell<Value>);
    unsafe impl<Value> Sync for State<Value> {}
    impl<Value> State<Value> {
        // SAFETY: the module is single-threaded and no export re-enters
        // another, so at most one reference to each state is live.
        #[allow(clippy::mut_from_ref)]
        fn get(&self) -> &mut Value {
            unsafe { &mut *self.0.get() }
        }
    }

    /// By program number; `None` where the program was unloaded.
    static PROGRAMS: State<Vec<Option<(Host, Program)>>> = State(UnsafeCell::new(Vec::new()));
    static STACK: State<Vec<u8>> = State(UnsafeCell::new(Vec::new()));
    static SITES: State<Vec<u8>> = State(UnsafeCell::new(Vec::new()));
    static OUTPUT: State<Vec<u8>> = State(UnsafeCell::new(Vec::new()));
    static ERROR: State<String> = State(UnsafeCell::new(String::new()));

    struct Allocator(UnsafeCell<dlmalloc::Dlmalloc>);
    unsafe impl Sync for Allocator {}
    #[global_allocator]
    static ALLOCATOR: Allocator = Allocator(UnsafeCell::new(dlmalloc::Dlmalloc::new()));
    unsafe impl GlobalAlloc for Allocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            unsafe { (*self.0.get()).malloc(layout.size(), layout.align()) }
        }
        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            unsafe { (*self.0.get()).free(pointer, layout.size(), layout.align()) }
        }
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        core::arch::wasm32::unreachable()
    }

    fn fail(message: String) -> i32 {
        *ERROR.get() = message;
        -1
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_version() -> u32 {
        VERSION
    }

    /// Whether `program` is a number `fr_load` may give a program.
    fn free(program: u32) -> bool {
        match PROGRAMS.get().get(program as usize) {
            Some(slot) => slot.is_none(),
            None => program as usize == PROGRAMS.get().len(),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_map_length(program: u32, length: usize) -> i32 {
        if !free(program) {
            return fail(format!("program number {program} is not free"));
        }
        match Sections::find(&Host { program, length }) {
            Ok(sections) => i32::try_from(sections.map_length())
                .unwrap_or_else(|_| fail(String::from("the resume map is too large"))),
            Err(error) => fail(format!("{error:#}")),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_load(program: u32, length: usize) -> i32 {
        if !free(program) {
            return fail(format!("program number {program} is not free"));
        }
        let programs = PROGRAMS.get();
        let number = program as usize;
        let host = Host { program, length };
        let loaded = Program::open(&host, WINDOW);
        match loaded {
            Ok(program) => {
                let count = program.activation_count();
                if number == programs.len() {
                    programs.push(None);
                }
                programs[number] = Some((host, program));
                i32::try_from(count).unwrap_or(i32::MAX)
            }
            Err(error) => fail(format!("{error:#}")),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_unload(program: u32) {
        if let Some(slot) = PROGRAMS.get().get_mut(program as usize) {
            *slot = None;
        }
    }

    /// Room for `count` records of `size` bytes in `buffer`.
    fn room(buffer: &mut Vec<u8>, count: usize, size: usize) -> usize {
        if count == 0 || count > MAX_SITES {
            return 0;
        }
        buffer.clear();
        if buffer.try_reserve_exact(count * size).is_err() {
            return 0;
        }
        buffer.resize(count * size, 0);
        buffer.as_mut_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_stack(count: usize) -> usize {
        room(STACK.get(), count, STACK_PROGRAM)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_sites(count: usize) -> usize {
        room(SITES.get(), count, SITE)
    }

    /// What to do with the stack.
    #[derive(Clone, Copy)]
    enum Work {
        Split,
        Generate,
        GenerateSites,
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_split(count: usize) -> i32 {
        run(count, Work::Split)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_generate(count: usize) -> i32 {
        run(count, Work::Generate)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_generate_sites(count: usize) -> i32 {
        run(count, Work::GenerateSites)
    }

    fn run(count: usize, work: Work) -> i32 {
        let loaded = PROGRAMS.get();
        let stack = STACK.get();
        let raw = SITES.get();
        if count == 0 || raw.len() != count * SITE {
            return fail(format!("{count} sites do not match fr_sites"));
        }
        let word = |bytes: &[u8], at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let order: Vec<u32> = (0..stack.len() / STACK_PROGRAM)
            .map(|index| word(stack, index * STACK_PROGRAM))
            .collect();
        // The module numbers programs as the stack list does, which must be
        // the order the sites first reach them.
        let mut reached = 0usize;
        let mut sites: Vec<Site> = Vec::with_capacity(count);
        for index in 0..count {
            let program = word(raw, index * SITE);
            if program as usize >= order.len() {
                return fail(format!("site {index} names stack program {program} of {}", order.len()));
            }
            if program as usize == reached {
                reached += 1;
            } else if program as usize > reached {
                return fail(format!(
                    "site {index} reaches stack program {program} before program {reached}"
                ));
            }
            sites.push(Site {
                program,
                ordinal: word(raw, index * SITE + 4),
                call: word(raw, index * SITE + 8),
            });
        }
        if reached != order.len() {
            return fail(format!("the stack lists {} programs but its sites reach {reached}", order.len()));
        }
        let mut programs: Vec<(&Program, &Host)> = Vec::with_capacity(order.len());
        for number in &order {
            let Some(Some((host, program))) = loaded.get(*number as usize) else {
                return fail(format!("the stack names unloaded program {number}"));
            };
            programs.push((program, host));
        }
        let generated = match (work, programs.as_slice()) {
            (Work::Split, _) => {
                let starts = match split(&programs, &sites) {
                    Ok(starts) => starts,
                    Err(error) => return fail(format!("{error:#}")),
                };
                let output = OUTPUT.get();
                output.clear();
                output.extend(starts.iter().flat_map(|&start| (start as u32).to_le_bytes()));
                return starts.len() as i32;
            }
            (Work::Generate, _) => generate(&programs, &sites),
            (Work::GenerateSites, &[(program, source)]) => generate_sites(program, source, &sites),
            (Work::GenerateSites, _) => {
                return fail(String::from("continuation sites belong to one program"));
            }
        };
        let generated = match generated {
            Ok(generated) => generated,
            Err(error) => return fail(format!("{error:#}")),
        };
        let output = OUTPUT.get();
        *output = generated.bytes;
        i32::try_from(output.len()).unwrap_or_else(|_| fail(String::from("output too large")))
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_output() -> usize {
        OUTPUT.get().as_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_error() -> usize {
        ERROR.get().as_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_error_length() -> u32 {
        ERROR.get().len() as u32
    }
}
