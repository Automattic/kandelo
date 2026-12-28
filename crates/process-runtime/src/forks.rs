use wasm_posix_shared::process_memory::FORK_SAVE_BUFFER_SIZE;
use wasm_posix_shared::{Errno, abi};

use crate::frames::{Chain, node_size};
use crate::list::List;
use crate::order::{Entry, Order};
use crate::records::{Kind, Records};
use crate::references::{self, Make, Object, Reference, Source};
use crate::sequence::Sequence;
use crate::tables::Tables;
use crate::{ALIGNMENT, Error, Program, Width, ensure, fault, round_up, u32_at};

/// Modules of one program that can save their part of a stack: the program and
/// its libraries.
pub const MODULES: usize = 256;

/// A module of the program, as its host found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Module {
    /// The program itself is module 0.
    pub id: u32,
    /// How much room it needs to save its globals
    /// (`WPK_FORK_LINKED_FRAME_FORMAT_SECTION`).
    pub prefix: u32,
    /// The size of its largest frame, if generated code resumes its frames
    /// (`WPK_FORK_RESUME_HEADER_SECTION`). `None` if the module replays them.
    pub largest_frame: Option<u32>,
}

/// What the thread does, as far as forks go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// It runs.
    Idle,
    /// Its functions save their frames and return.
    Saving,
    /// Its stack is saved and complete.
    Saved,
    /// It goes on from the saved stack.
    Resuming,
}

/// A frame of the saved stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(C)]
pub struct Frame {
    /// Where the module saved it.
    pub at: u64,
    pub module: u32,
    /// The number of its function among those that can be resumed, and of the
    /// call it stopped at.
    pub function: u32,
    pub call: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct Registered {
    pub module: Module,
    pub chain: Chain,
    /// Its functions save their frames. The engine has to stop that if the
    /// fork is given up.
    pub unwinding: bool,
}

impl Registered {
    /// Whether it saved its stack, and goes on from it by replaying it.
    pub fn replays(&self) -> bool {
        self.chain.is_active() && self.module.largest_frame.is_none()
    }

    /// Room that every chunk keeps for one more frame.
    pub fn room(&self, width: Width) -> Result<u64, Error> {
        self.module.largest_frame.map_or(Ok(0), |bytes| node_size(width, bytes.into()))
    }
}

#[derive(Clone, Copy)]
struct Pending {
    module: u32,
    /// Where the frame is saved.
    at: u64,
    bytes: u64,
}

/// The forks of one guest thread.
pub struct Forks {
    pub(crate) width: Width,
    /// Where the kernel looks for a saved stack.
    pub(crate) anchor: u64,
    pub(crate) phase: Phase,
    /// Sorted by id.
    pub(crate) modules: List<Registered, MODULES>,
    pub(crate) records: Records,
    pub(crate) order: Order,
    pub(crate) references: references::References,
    /// The next frame to be replayed, once it was looked at.
    next: Option<Entry>,
    pending: Option<Pending>,
    pub(crate) exhausted: Option<Errno>,
    pub(crate) sequence: Sequence,
    tables: Tables,
}

// A host's memory for one thread's forks (`docs/fork-instrumentation.md`).
const _: () = assert!(size_of::<Forks>() <= 24 * 1024 + 512);

impl Forks {
    /// For the thread whose system call channel is at `channel`.
    pub const fn new(width: Width, channel: u64) -> Self {
        let empty = Registered {
            module: Module { id: 0, prefix: 0, largest_frame: None },
            chain: Chain::EMPTY,
            unwinding: false,
        };
        Self {
            width,
            anchor: channel.saturating_sub(FORK_SAVE_BUFFER_SIZE as u64),
            phase: Phase::Idle,
            modules: List::new(empty),
            records: Records::new(width),
            order: Order::new(),
            references: references::References::new(width),
            next: None,
            pending: None,
            exhausted: None,
            sequence: Sequence::new(),
            tables: Tables::new(),
        }
    }

    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// Why the frames that are being saved can only be resumed at once: there
    /// is no memory for more.
    pub const fn exhausted(&self) -> Option<Errno> {
        self.exhausted
    }

    fn position(&self, id: u32) -> Result<usize, usize> {
        self.modules.binary_search_by_key(&id, |registered| registered.module.id)
    }

    fn module(&mut self, id: u32) -> Result<&mut Registered, Error> {
        let at = self.position(id);
        at.map(|at| &mut self.modules[at]).map_err(|_| fault("this module cannot fork", id.into(), 0))
    }

    fn require(&self, phase: Phase) -> Result<(), Error> {
        ensure(self.phase == phase, "a fork is not where this belongs", phase as u64, self.phase as u64)
    }

    /// The modules stay the same from the first step of a fork to its last.
    fn between_forks(&self) -> Result<(), Error> {
        ensure(!self.is_between_steps(), "modules changed during a fork", self.phase as u64, 0)?;
        self.require(Phase::Idle)
    }

    pub fn add_module(&mut self, module: Module) -> Result<(), Error> {
        self.between_forks()?;
        ensure(module.prefix as u64 >= 2 * self.width.bytes(), "a module has no room for its globals", module.id.into(), module.prefix.into())?;
        let registered = Registered { module, chain: Chain::EMPTY, unwinding: false };
        match self.position(module.id) {
            Ok(_) => Err(fault("a module was added twice", module.id.into(), 0)),
            Err(at) if self.modules.insert(at, registered) => Ok(()),
            Err(_) => Err(Error::Errno(Errno::ENOMEM)),
        }
    }

    pub fn remove_module(&mut self, id: u32) -> Result<(), Error> {
        self.between_forks()?;
        self.module(id)?;
        if let Ok(at) = self.position(id) {
            self.modules.remove(at);
        }
        self.tables.remove(id);
        Ok(())
    }

    // What the program calls. None of these calls back into it.

    /// Room for a frame of `bytes`. Bit 0 of the address is set if there is no
    /// memory for another one: the program then resumes from this frame, and
    /// its fork fails with [`Self::exhausted`]. 0 means that there is none for
    /// this frame either, in a module that replays its frames.
    pub fn reserve_frame(&mut self, program: &mut impl Program, id: u32, bytes: u64) -> Result<u64, Error> {
        self.require(Phase::Saving)?;
        let free = self.pending.is_none() && self.exhausted.is_none();
        ensure(free, "a frame is saved within or after another", id.into(), bytes)?;
        let width = self.width;
        let (order, records) = (&mut self.order, &mut self.records);
        let at = self.modules.binary_search_by_key(&id, |registered| registered.module.id);
        let at = at.map_err(|_| fault("this module cannot fork", id.into(), 0))?;
        let registered = &mut self.modules[at];
        ensure(registered.unwinding, "a frame was saved outside a fork", id.into(), bytes)?;
        let (node, room) = (node_size(width, bytes)?, registered.room(width)?);
        ensure(room == 0 || node <= room, "a frame is larger than its module's largest", id.into(), bytes)?;
        let mapped = match self.references.exhausted() {
            Some(errno) => Err(Error::Errno(errno)),
            None => order.prepare(program, records).and_then(|()| match registered.chain.fits(node, room) {
                true => Ok(()),
                false => registered.chain.grow(program, width, node, room),
            }),
        };
        let mut last = 0;
        if let Err(error) = mapped {
            let Error::Errno(errno) = error else { return Err(error) };
            self.exhausted = Some(errno);
            if room == 0 {
                return Ok(0);
            }
            last = 1;
        }
        let at = registered.chain.reserve(program, width, bytes)?;
        self.pending = Some(Pending { module: id, at, bytes });
        Ok(at | last)
    }

    /// The program has stored the frame at `at`.
    pub fn commit_frame(&mut self, program: &mut impl Program, id: u32, at: u64) -> Result<(), Error> {
        self.require(Phase::Saving)?;
        let pending = self.pending.take().filter(|pending| (pending.module, pending.at) == (id, at));
        let pending = pending.ok_or(fault("no such frame is being saved", id.into(), at))?;
        let mut function = [0; 4];
        program.read(at, &mut function)?;
        let entry = Entry { module: id, function: u32::from_le_bytes(function) };
        let width = self.width;
        self.module(id)?.chain.commit(program, width, pending.bytes)?;
        self.order.push(program, &mut self.records, entry)
    }

    /// Room for a record of `bytes`.
    pub fn reserve_record(
        &mut self, program: &mut impl Program, kind: Kind, module: u32, owner: u32, bytes: u64,
    ) -> Result<u64, Error> {
        self.records.reserve(program, kind, module, owner, bytes)
    }

    pub fn commit_record(&mut self, program: &mut impl Program, at: u64) -> Result<(), Error> {
        self.records.commit(program, at)
    }

    /// The contents of a record that was saved.
    pub fn find_record(
        &mut self, program: &impl Program, kind: Kind, module: u32, owner: u32, ordinal: u32,
    ) -> Result<u64, Error> {
        Ok(self.records.find(program, kind, module, owner, ordinal)?.at)
    }

    /// The first chunk of the records of the fork that is under way, or 0.
    pub const fn records(&self) -> u64 {
        self.records.root()
    }

    // References to functions, exceptions and objects (`references.rs`). A
    // program saves them within its frames, globals and tables.

    /// The number of a reference that is made from this. An object or an
    /// exception is then defined, and may already be referred to.
    pub fn add_reference(
        &mut self, program: &mut impl Program, source: Source, module: u32, detail: u32,
    ) -> Result<u32, Error> {
        self.references.add(program, source, module, detail)
    }

    pub fn reference(&mut self, program: &impl Program, id: u32) -> Result<Reference, Error> {
        self.references.get(program, id)
    }

    /// Start a list of references, and return its number until it is complete.
    pub fn begin_list(&mut self, program: &mut impl Program, length: u32) -> Result<u32, Error> {
        self.references.begin_list(program, length)
    }

    pub fn append_to_list(&mut self, program: &mut impl Program, list: u32, id: u32) -> Result<(), Error> {
        self.references.append(program, list, id)
    }

    /// The number of a list that is complete.
    pub fn finish_list(&mut self, program: &mut impl Program, list: u32) -> Result<u32, Error> {
        self.references.finish_list(program, list)
    }

    pub fn in_list(&mut self, program: &impl Program, list: u32, index: u32) -> Result<u32, Error> {
        self.references.in_list(program, list, index)
    }

    /// Whether the host brought the layouts of a module's objects.
    pub fn has_layouts(&self, program: &impl Program, module: u32) -> Result<bool, Error> {
        self.references.has_layouts(program, module)
    }

    /// Where the host writes them.
    pub fn add_layouts(&mut self, program: &mut impl Program, module: u32, bytes: u32) -> Result<u64, Error> {
        self.references.add_layouts(program, module, bytes)
    }

    pub fn define_object(&mut self, program: &mut impl Program, id: u32, object: &Object) -> Result<(), Error> {
        self.references.define_object(program, id, object)
    }

    /// How many bytes of values an object has.
    pub fn value_bytes(&mut self, program: &impl Program, id: u32, module: u32, layout: u32) -> Result<u32, Error> {
        self.references.value_bytes(program, id, module, layout)
    }

    /// Copy the values of an object to an address with room for as many bytes.
    /// Returns the list of its references. `kind` is its type and its layout.
    pub fn load_object(
        &mut self, program: &mut impl Program, id: u32, module: u32, kind: (u32, u32), array: bool, values: (u64, u32),
    ) -> Result<u32, Error> {
        self.references.load_object(program, id, module, kind, array, values)
    }

    /// `kind` is a module, a tag and a layout, `values` an address and a size,
    /// and `ids` an address and a number of references.
    pub fn define_exception(
        &mut self, program: &mut impl Program, id: u32, kind: (u32, u32, u32), values: (u64, u32), ids: (u64, u32),
    ) -> Result<(), Error> {
        self.references.define_exception(program, id, kind, values, ids)
    }

    pub fn load_exception(
        &mut self, program: &mut impl Program, id: u32, kind: (u32, u32, u32), values: (u64, u32), ids: (u64, u32),
    ) -> Result<(), Error> {
        self.references.load_exception(program, id, kind, values, ids)
    }

    /// The place of an exception among all that were saved, from 1.
    pub fn exception_index(&mut self, program: &impl Program, id: u32) -> Result<u32, Error> {
        self.references.exception_index(program, id)
    }

    /// Memory for a moment. The last that was taken is given back first.
    pub fn take_scratch(&mut self, program: &mut impl Program, bytes: u64) -> Result<u64, Error> {
        self.references.take_scratch(program, bytes)
    }

    pub fn give_back_scratch(&mut self, program: &mut impl Program, at: u64, bytes: u64) -> Result<(), Error> {
        self.references.give_back_scratch(program, at, bytes)
    }

    /// How much of that a `vfork` child needs of its own.
    pub fn scratch_bytes(&self) -> Result<u64, Error> {
        self.require(Phase::Saved)?;
        Ok(self.references.most_scratch())
    }

    /// Read the references among the records at `records` before the operation
    /// that restores the rest: a module may need one for its imports. `own` is
    /// the address and size of a `vfork` child's memory for the program's code.
    pub fn open_references(
        &mut self, program: &mut impl Program, records: u64, own: Option<(u64, u64)>,
    ) -> Result<(), Error> {
        self.between_forks()?;
        self.read_references(program, records, own)
    }

    /// `own` is `None` for a child that has a copy of the memory: it alone uses
    /// all of it.
    pub(crate) fn read_references(
        &mut self, program: &mut impl Program, records: u64, own: Option<(u64, u64)>,
    ) -> Result<(), Error> {
        let mut cursor = crate::RecordCursor::new(self.width, records);
        let (mut room, mut found) = ((0, 0), None);
        while let Some(record) = cursor.next(program)? {
            match record.kind {
                Kind::ReferencesPart => room = (record.at, references::ROOM_SCRATCH.min(record.bytes.into())),
                Kind::References => found = Some((record.at, record.bytes)),
                _ => {}
            }
        }
        let found = found.ok_or(fault("a fork did not save this record", Kind::References as u64, records))?;
        self.references.open(program, found, own.is_none(), own.unwrap_or(room))
    }

    /// What the host does next to make the reference `root`, or all of them if
    /// it is 0. It has done what came before.
    pub fn make_reference(&mut self, program: &mut impl Program, root: u32) -> Result<Option<Make>, Error> {
        self.references.next(program, root)
    }

    /// The module stored into pages of one of its tables.
    pub fn mark_table(&mut self, module: u32, owner: u32, first: u64, count: u64) -> Result<(), Error> {
        self.tables.mark(module, owner, first, count)
    }

    pub fn changed_pages(&self, module: u32, owner: u32) -> u32 {
        self.tables.count(module, owner)
    }

    pub fn changed_page(&self, module: u32, owner: u32, ordinal: u32) -> Result<u64, Error> {
        self.tables.page(module, owner, ordinal)
    }

    /// Whether this module saves a table that several may share.
    pub fn saves_table(&self, module: u32, owner: u32) -> bool {
        self.tables.saves(module, owner)
    }

    // What the host adds about tables, whose identity only the engine knows.

    pub fn set_saves_table(&mut self, module: u32, owner: u32, saves: bool) -> Result<(), Error> {
        self.tables.set_saves(module, owner, saves)
    }

    /// `name` and `source`, each a module and an owner, are one table, which
    /// `source` saves.
    pub fn share_table(&mut self, name: (u32, u32), source: (u32, u32)) -> Result<(), Error> {
        self.tables.share(name, source)
    }

    // Reading the saved stack.

    fn take(&mut self, program: &impl Program, entry: Entry, bytes: Option<u64>) -> Result<Frame, Error> {
        let width = self.width;
        let registered = self.module(entry.module)?;
        let whole = registered.chain.has_frames();
        ensure(whole, "a module has fewer frames than the stack", entry.module.into(), entry.function.into())?;
        let mut chain = registered.chain;
        let (at, found) = chain.take(program, width, registered.module.prefix)?;
        ensure(found >= 8 && bytes.is_none_or(|bytes| bytes == found), "a saved frame has another size", at, found)?;
        let mut header = [0; 8];
        program.read(at, &mut header)?;
        let (function, call) = (u32_at(&header, 0), u32_at(&header, 4));
        ensure(function == entry.function, "a saved frame is of another function", at, function.into())?;
        registered.chain = chain;
        self.order.take();
        Ok(Frame { at, module: entry.module, function, call })
    }

    /// Fill `frames` with the next frames of the saved stack, from the
    /// outermost inward, and return how many there were. After the last one,
    /// 0.
    pub fn read_frames(&mut self, program: &impl Program, frames: &mut [Frame]) -> Result<usize, Error> {
        let reading = matches!(self.phase, Phase::Saved | Phase::Resuming);
        ensure(reading, "there is no saved stack", self.phase as u64, 0)?;
        for (count, frame) in frames.iter_mut().enumerate() {
            let Some(entry) = self.order.next(program, &mut self.records)? else {
                self.all_read()?;
                return Ok(count);
            };
            *frame = self.take(program, entry, None)?;
        }
        Ok(frames.len())
    }

    /// Whether the frames of every module were read, down to the last.
    pub(crate) fn all_read(&self) -> Result<(), Error> {
        let left = self.modules.iter().find(|registered| registered.chain.has_frames());
        let left = left.map(|registered| u64::from(registered.module.id));
        ensure(left.is_none() && self.order.is_read(), "a stack was not read to its end", left.unwrap_or(0), 0)
    }

    /// The module and function of the frame that is replayed next.
    pub fn next_frame(&mut self, program: &impl Program) -> Result<Option<(u32, u32)>, Error> {
        self.require(Phase::Resuming)?;
        if self.next.is_none() {
            self.next = self.order.next(program, &mut self.records)?;
        }
        Ok(self.next.map(|entry| (entry.module, entry.function)))
    }

    /// A module looks at, or takes, the frame that is replayed next, which it
    /// saved with `bytes`.
    pub fn replay_frame(&mut self, program: &impl Program, id: u32, bytes: u64, take: bool) -> Result<u64, Error> {
        self.next_frame(program)?;
        let entry = self.next.filter(|entry| entry.module == id);
        let entry = entry.ok_or(fault("a module replays a frame out of order", id.into(), bytes))?;
        let (order, chain) = (self.order, self.module(id)?.chain);
        let frame = self.take(program, entry, Some(bytes))?;
        if take {
            self.next = None;
        } else {
            self.order = order;
            self.module(id)?.chain = chain;
        }
        Ok(frame.at)
    }

    /// How much memory of its own a `vfork` child needs for the globals of the
    /// modules on the saved stack.
    pub fn prefix_bytes(&self) -> Result<u64, Error> {
        self.require(Phase::Saved)?;
        let active = self.modules.iter().filter(|registered| registered.chain.is_active());
        active.map(|registered| u64::from(registered.module.prefix)).try_fold(0, |sum, prefix| {
            Ok(round_up(sum, ALIGNMENT)? + prefix)
        })
    }

    /// Forget what belongs to one fork.
    pub(crate) fn reset(&mut self) {
        self.phase = Phase::Idle;
        self.order = Order::new();
        (self.next, self.pending, self.exhausted) = (None, None, None);
    }

    pub(crate) fn drop_pending(&mut self) {
        (self.next, self.pending) = (None, None);
    }
}

/// The record that names the saved stack of each module.
pub(crate) const STACKS_OWNER: u32 = abi::WPK_FORK_ACTIVATION_CONTINUATIONS_OWNER;
