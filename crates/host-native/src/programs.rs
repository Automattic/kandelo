//! Tells the kernel about programs, and makes their memories when it says so
//! (`runtime_core::program_control`). Wasmtime frees a memory at once, so the
//! kernel never has a reason to let this host wait.

use anyhow::{Context, Result, bail, ensure};
use wasm_posix_shared::Errno;
use wasm_posix_shared::program_control::{RECORD_BYTES, Record, effect, fact};
use wasmtime::{Engine, Instance, MemoryType, SharedMemory, Store, TypedFunc};

use crate::{Guest, KernelHost, read, write};

/// More than one report about one program is ever answered with.
const MOST_EFFECTS: usize = 4;

pub struct Programs {
    report: TypedFunc<(u32, u32, u32, u32), i32>,
    kernel: SharedMemory,
    /// Kernel memory for a fact and its effects.
    scratch: u32,
    next: u64,
}

impl Programs {
    pub fn new(
        store: &mut Store<KernelHost>,
        instance: &Instance,
        kernel: SharedMemory,
        scratch: u32,
        pages: u32,
    ) -> Result<Self> {
        let report = instance.get_typed_func(&mut *store, "kernel_program_report")?;
        let programs = Self { report, kernel, scratch, next: 1 };
        // Every program needs a page, so the pages limit the programs too.
        programs.tell(
            store,
            Record { kind: fact::MEMORY_LIMITS, a: pages, b: pages, ..Record::default() },
        )?;
        Ok(programs)
    }

    /// Make a memory for a program. `in_use` is what the others have now, in
    /// pages.
    pub fn make_memory(
        &mut self,
        store: &mut Store<KernelHost>,
        engine: &Engine,
        kind: MemoryType,
        in_use: u32,
    ) -> Result<Result<(u64, SharedMemory), Errno>> {
        let program = self.next;
        self.next += 1;
        let pages = u32::try_from(kind.minimum())?;
        let fact = |kind, a, b| Record { kind, program, a, b, ..Record::default() };
        let mut effects = self.tell(store, fact(fact::MEMORY_WANTED, pages, in_use))?;
        loop {
            let [done] = effects[..] else { bail!("the kernel wants {effects:?} for one memory") };
            match done.kind {
                effect::MAKE_MEMORY => {}
                effect::REFUSE_MEMORY => {
                    return Ok(Err(Errno::from_u32(done.a).unwrap_or(Errno::ENOMEM)));
                }
                _ => bail!("this host cannot do {done:?}"),
            }
            effects = match SharedMemory::new(engine, kind.clone()) {
                Ok(memory) => {
                    self.tell(store, fact(fact::MEMORY_MADE, pages, 0))?;
                    return Ok(Ok((program, memory)));
                }
                Err(_) => self.tell(store, fact(fact::MEMORY_REFUSED, 0, 0))?,
            };
        }
    }

    /// The program is gone, and its memory with it.
    pub fn memory_ended(
        &self, store: &mut Store<KernelHost>, program: u64, guest: &Guest,
    ) -> Result<()> {
        let pages = u32::try_from(guest.memory.size())?;
        let fact =
            Record { kind: fact::MEMORY_ENDED, program, a: pages, b: 1, ..Record::default() };
        ensure!(self.tell(store, fact)?.is_empty(), "an ended memory needs nothing more");
        Ok(())
    }

    /// Report one fact, and return what the kernel wants done.
    pub fn tell(&self, store: &mut Store<KernelHost>, fact: Record) -> Result<Vec<Record>> {
        let mut wire = [0; RECORD_BYTES];
        fact.encode(&mut wire).ok().context("encode a fact")?;
        self.report(store, &wire).with_context(|| format!("report {fact:?}"))
    }

    /// Ask what the kernel wants done.
    pub fn poll(&self, store: &mut Store<KernelHost>) -> Result<Vec<Record>> {
        self.report(store, &[])
    }

    fn report(&self, store: &mut Store<KernelHost>, facts: &[u8]) -> Result<Vec<Record>> {
        write(&self.kernel, self.scratch.into(), facts)?;
        let out = self.scratch + RECORD_BYTES as u32;
        let room = MOST_EFFECTS * RECORD_BYTES;
        let written =
            self.report.call(store, (self.scratch, facts.len() as u32, out, room as u32))?;
        ensure!(written >= 0, "the kernel refused it: errno {}", -written);
        ensure!((written as usize) < room, "the kernel has more effects than expected");
        read(&self.kernel, out.into(), written as usize)?
            .chunks(RECORD_BYTES)
            .map(|bytes| Record::decode(bytes).ok().context("decode an effect"))
            .collect()
    }
}
