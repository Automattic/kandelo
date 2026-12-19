//! The generator as a Wasm module, for hosts that cannot link the crate.
//!
//! WHY a Wasm module: the JavaScript hosts run the same Rust generator in
//! each process worker, synchronously, at the moment a fork child or parent
//! resumes. The module keeps one program per instance.
//!
//! The generator does not hold the program: it reads it from the host
//! through `env.fr_read`, the sections before the code to index it and
//! then the bodies on each saved stack, so its memory does not grow with
//! the program.
//!
//! The kernel builds and embeds this module (`crates/kernel/build/
//! fork_resume.rs`); the names and limits are
//! `wasm_posix_program_abi::abi::WPK_FORK_RESUME_MODULE_*`. Interface
//! version 1, all integers little-endian. It imports:
//!
//! - `env.memory`: its private memory.
//! - `env.fr_read(offset, length, destination) -> i32`: copy `length`
//!   program bytes from `offset` to `destination` in that memory; 0 on
//!   success.
//!
//! It exports:
//!
//! - `fr_version() -> u32`: the interface version.
//! - `fr_sections(capabilities_length, map_length) -> pointer`: room for the
//!   contents of the program's `WPK_FORK_CAPABILITIES_SECTION`, followed by
//!   those of its `WPK_FORK_RESUME_MAP_SECTION`; 0 on failure.
//! - `fr_load(length) -> i32`: index the `length`-byte program through
//!   `fr_read`, with the sections written there, once per instance; the
//!   activation count, or negative on failure.
//! - `fr_sites(count) -> pointer`: room for `count` sites, each the
//!   activation ordinal u32 and the call ordinal u32, outermost frame first;
//!   0 on failure.
//! - `fr_generate(count) -> i32`: generate the resume module for the sites
//!   written there. On success the module's length; negative on failure.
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
    use fork_resume::{Program, Site, Source, generate};
    use wasm_posix_program_abi::abi;

    const VERSION: u32 = abi::WPK_FORK_RESUME_MODULE_VERSION;
    /// Bytes indexing reads at a time.
    const WINDOW: usize = 1 << 20;
    /// Larger than any resume map Kandelo ships.
    const MAX_SECTIONS: usize = 256 * 1024 * 1024;
    /// A saved stack deeper than this is not a real fork.
    const MAX_SITES: usize = 1 << 20;

    // The name must equal `abi::WPK_FORK_RESUME_MODULE_IMPORT_READ`; the
    // kernel build checks it.
    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        #[link_name = "fr_read"]
        fn host_read(offset: u32, length: u32, destination: *mut u8) -> i32;
    }

    /// The program, read through the host.
    struct Host {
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
            let status = unsafe { host_read(offset as u32, out.len() as u32, out.as_mut_ptr()) };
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

    static SECTIONS: State<(Vec<u8>, usize)> = State(UnsafeCell::new((Vec::new(), 0)));
    static PROGRAM: State<Option<(Host, Program)>> = State(UnsafeCell::new(None));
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

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_sections(capabilities: usize, map: usize) -> usize {
        let Some(total) = capabilities
            .checked_add(map)
            .filter(|&total| total <= MAX_SECTIONS)
        else {
            return 0;
        };
        let (bytes, split) = SECTIONS.get();
        bytes.clear();
        if bytes.try_reserve_exact(total).is_err() {
            return 0;
        }
        bytes.resize(total, 0);
        *split = capabilities;
        bytes.as_mut_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_load(length: usize) -> i32 {
        if PROGRAM.get().is_some() {
            return fail(String::from("the program is already loaded"));
        }
        let host = Host { length };
        let (sections, split) = SECTIONS.get();
        let (capabilities, map) = sections.split_at(*split);
        let loaded = Program::load(&host, capabilities, map, WINDOW);
        *sections = Vec::new();
        match loaded {
            Ok(program) => {
                let count = program.activation_count();
                *PROGRAM.get() = Some((host, program));
                i32::try_from(count).unwrap_or(i32::MAX)
            }
            Err(error) => fail(format!("{error:#}")),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_sites(count: usize) -> usize {
        if count == 0 || count > MAX_SITES {
            return 0;
        }
        let sites = SITES.get();
        sites.clear();
        if sites.try_reserve_exact(count * 8).is_err() {
            return 0;
        }
        sites.resize(count * 8, 0);
        sites.as_mut_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_generate(count: usize) -> i32 {
        let Some((host, program)) = PROGRAM.get().as_ref() else {
            return fail(String::from("fr_load did not succeed"));
        };
        let raw = SITES.get();
        if count == 0 || raw.len() != count * 8 {
            return fail(format!("fr_generate({count}) does not match fr_sites"));
        }
        let word = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        let sites: Vec<Site> = (0..count)
            .map(|index| Site {
                ordinal: word(index * 8),
                call: word(index * 8 + 4),
            })
            .collect();
        let generated = match generate(program, host, &sites) {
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
