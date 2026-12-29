//! What a host does, step by step, to save a stack and to go on from it.

use wasm_posix_shared::abi;

use crate::forks::{Registered, STACKS_OWNER};
use crate::frames::Chain;
use crate::records::Kind;
use crate::{
    ALIGNMENT, Error, Forks, Phase, Program, ensure, fault, round_up, u16_at, u32_at, u64_at,
};

/// An export of an instrumented module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Export {
    SaveState,
    RestoreState,
    FinishRestore,
    SaveTables,
    RestoreTables,
    UnwindBegin,
    UnwindEnd,
    RewindBegin,
    RewindEnd,
    AbortBegin,
    AbortEnd,
}

impl Export {
    pub const fn name(self) -> &'static str {
        match self {
            Self::SaveState => abi::WPK_FORK_EXPORT_MODULE_STATE_SAVE,
            Self::RestoreState => abi::WPK_FORK_EXPORT_MODULE_STATE_RESTORE,
            Self::FinishRestore => abi::WPK_FORK_EXPORT_MODULE_STATE_FINISH_RESTORE,
            Self::SaveTables => abi::WPK_FORK_EXPORT_MODULE_TABLE_STATE_SAVE,
            Self::RestoreTables => abi::WPK_FORK_EXPORT_MODULE_TABLE_STATE_RESTORE,
            Self::UnwindBegin => abi::WPK_FORK_EXPORT_UNWIND_BEGIN,
            Self::UnwindEnd => abi::WPK_FORK_EXPORT_UNWIND_END,
            Self::RewindBegin => abi::WPK_FORK_EXPORT_REWIND_BEGIN,
            Self::RewindEnd => abi::WPK_FORK_EXPORT_REWIND_END,
            Self::AbortBegin => abi::WPK_FORK_EXPORT_ABORT_BEGIN,
            Self::AbortEnd => abi::WPK_FORK_EXPORT_ABORT_END,
        }
    }

    /// What the module's `wpk_fork_state` is afterwards.
    const fn state(self) -> Option<u32> {
        match self {
            Self::UnwindEnd | Self::RewindEnd | Self::AbortEnd => Some(0),
            Self::UnwindBegin => Some(1),
            Self::RewindBegin => Some(2),
            Self::AbortBegin => Some(3),
            _ => None,
        }
    }
}

/// What the host does with references to functions, exceptions and objects,
/// which only the engine can hold. A host without them has nothing to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum References {
    /// From now on the program saves references ([`Forks::add_reference`]).
    Begin,
    /// Make all of them again ([`Forks::make_reference`]).
    Make,
    /// The program has them back: hold them no longer.
    Finish,
    /// The same after a failure.
    Abort,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The operation is complete.
    Done,
    /// Call an export of a module. Those that begin something take `argument`
    /// as an address and those that save or restore take it as the module's
    /// id; the others take nothing. The answer is the module's
    /// `wpk_fork_state` afterwards.
    Call { module: u32, export: Export, argument: u64 },
    /// Write the 32 bytes that identify the module's code to this address.
    WriteIdentity { module: u32, at: u64 },
    /// The answer is 1 if they are there, else 0.
    CheckIdentity { module: u32, at: u64 },
    References(References),
    /// Add the host's own records: where each module's imports came from.
    AddRecords,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    /// Save the globals and tables of every module, and have the program save
    /// its frames once the call that forks returns.
    Save,
    /// The program has returned to its start: the saved stack is complete, and
    /// the kernel finds it.
    Seal,
    /// Go on from the saved stack, in the thread that saved it. In a module
    /// that replays its frames, `failed` says that there is no child.
    Resume { failed: bool },
    /// There was no memory for a frame. Go on from those that were saved.
    ResumeExhausted,
    /// Go on in a child from the saved stack whose first globals are at
    /// `stack`. A `vfork` child leaves all that to its parent, and has `own`
    /// memory, an address and a size, for the globals.
    ResumeChild { stack: u64, own: Option<(u64, u64)> },
    /// The program reached the call that forked, in all its frames.
    Finish,
    /// Give up, whatever is under way.
    Cancel,
    /// Save the tables alone, for the program's other threads.
    /// [`Forks::take_records`] returns them.
    SaveTables,
    RestoreTables { records: u64 },
}

/// What an operation does next. Those with a number do it for each module, by
/// its place in the list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Identities(usize),
    IdentityWritten(usize, u64),
    SaveModules(usize),
    AddRecords,
    BeginFrames(usize),
    Sealing(usize),
    SaveReferences,
    SealRecords,
    ResumeReferences,
    CheckIdentities(usize),
    IdentityChecked(usize),
    RestoreReferences,
    RestoreModules(usize),
    FinishModules(usize),
    BeginStacks(usize),
    RestoredGlobals(usize),
    EndStacks(usize),
    FinishReferences,
    Release,
    Cancel(usize),
    Cancelled,
}

/// The operation that is under way.
#[derive(Clone, Copy)]
pub struct Sequence {
    operation: Operation,
    stage: Stage,
    expected: Option<u32>,
    /// Why it was given up.
    failure: Option<Error>,
    /// The modules that replay their frames do it for a fork that failed.
    aborting: bool,
    /// The saved stack is the parent's.
    borrowed: bool,
    /// What a `vfork` child has left of its own memory.
    own: (u64, u64),
}

impl Sequence {
    pub const fn new() -> Self {
        Self {
            operation: Operation::Cancel, stage: Stage::Idle, expected: None, failure: None,
            aborting: false, borrowed: false, own: (0, 0),
        }
    }
}

impl Forks {
    pub(crate) fn is_between_steps(&self) -> bool {
        self.sequence.stage != Stage::Idle
    }

    /// Start an operation, whose steps [`Self::step`] returns.
    pub fn begin(&mut self, operation: Operation) -> Result<(), Error> {
        use Operation::*;
        let phase = match operation {
            Save | SaveTables | ResumeChild { .. } | RestoreTables { .. } => Some(Phase::Idle),
            Seal | ResumeExhausted => Some(Phase::Saving),
            Resume { .. } => Some(Phase::Saved),
            Finish => Some(Phase::Resuming),
            Cancel => None,
        };
        let ready = phase.is_none_or(|phase| self.phase == phase && !self.is_between_steps());
        let ready = ready && (phase != Some(Phase::Idle) || !self.records.is_active());
        ensure(ready, "a fork is not where this belongs", self.phase as u64, 0)?;
        let old = self.sequence;
        self.sequence = Sequence { operation, expected: None, failure: None, ..old };
        self.sequence.stage = match operation {
            Save | SaveTables => Stage::Identities(0),
            Seal => Stage::Sealing(0),
            ResumeExhausted => Stage::Sealing(self.modules.len()),
            Resume { .. } => Stage::ResumeReferences,
            ResumeChild { .. } | RestoreTables { .. } => Stage::CheckIdentities(0),
            Finish => Stage::EndStacks(0),
            Cancel => Stage::Cancel(0),
        };
        Ok(())
    }

    /// What the host does next. `answer` is that of the step before, 0 for the
    /// first one and for those that have none.
    ///
    /// An error means that the operation failed and what it had made is gone,
    /// so the thread is idle again. A host whose own step fails begins
    /// [`Operation::Cancel`], or ends the program.
    pub fn step(&mut self, program: &mut impl Program, answer: u32) -> Result<Step, Error> {
        if let Some(expected) = self.sequence.expected.take()
            && self.sequence.failure.is_none()
            && answer != expected
        {
            self.fail(fault("a module did not change its state", expected.into(), answer.into()));
        }
        loop {
            match self.advance(program, answer) {
                Ok(Some(Step::Done)) => {
                    self.sequence.stage = Stage::Idle;
                    return self.sequence.failure.take().map_or(Ok(Step::Done), Err);
                }
                Ok(Some(step)) => return Ok(step),
                Ok(None) => {}
                Err(error) => self.fail(error),
            }
        }
    }

    /// Give the fork up, or go on giving it up, but remember the first reason.
    fn fail(&mut self, error: Error) {
        let sequence = &mut self.sequence;
        sequence.failure.get_or_insert(error);
        sequence.stage = match sequence.stage {
            Stage::Cancel(at) => Stage::Cancel(at),
            Stage::Cancelled => Stage::Cancelled,
            _ => Stage::Cancel(0),
        };
    }

    fn call(&mut self, at: usize, export: Export, argument: u64) -> Step {
        self.sequence.expected = export.state();
        Step::Call { module: self.modules[at].module.id, export, argument }
    }

    fn call_state(&mut self, at: usize, export: Export) -> Step {
        self.call(at, export, self.modules[at].module.id.into())
    }

    /// Do what `Stage` says and choose the one after it. `None` if there was
    /// nothing in it for the host.
    fn advance(&mut self, program: &mut impl Program, answer: u32) -> Result<Option<Step>, Error> {
        let (count, width) = (self.modules.len(), self.width);
        let tables_only = matches!(self.sequence.operation, Operation::SaveTables | Operation::RestoreTables { .. });
        let mut next = Stage::Idle;
        let mut step = None;
        match self.sequence.stage {
            Stage::Idle => step = Some(Step::Done),

            // Save
            Stage::Identities(0) if !self.records.is_active() => {
                (self.sequence.borrowed, self.sequence.aborting) = (false, false);
                self.records.create(program)?;
                self.references.begin(program, &mut self.records)?;
                next = Stage::Identities(0);
                step = Some(Step::References(References::Begin));
            }
            Stage::Identities(at) if at < count => {
                let module = self.modules[at].module.id;
                let bytes = abi::WPK_FORK_MODULE_STATE_MODULE_RECORD_PAYLOAD_SIZE;
                let to = self.records.reserve(program, Kind::Module, module, 0, bytes.into())?;
                program.write(to + 32, &[0; 8])?;
                next = Stage::IdentityWritten(at, to);
                step = Some(Step::WriteIdentity { module, at: to });
            }
            Stage::Identities(_) => next = Stage::SaveModules(0),
            Stage::IdentityWritten(at, to) => {
                self.records.commit(program, to)?;
                next = Stage::Identities(at + 1);
            }
            Stage::SaveModules(at) if at < count => {
                let export = if tables_only { Export::SaveTables } else { Export::SaveState };
                next = Stage::SaveModules(at + 1);
                step = Some(self.call_state(at, export));
            }
            Stage::SaveModules(_) if tables_only => next = Stage::SaveReferences,
            Stage::SaveModules(_) => next = Stage::AddRecords,
            Stage::AddRecords => {
                next = Stage::BeginFrames(0);
                step = Some(Step::AddRecords);
            }
            Stage::BeginFrames(at) if at < count => {
                if at == 0 {
                    width.write(program, self.anchor, 0)?;
                    self.order.create(program, &mut self.records)?;
                }
                let registered = &mut self.modules[at];
                let room = registered.room(width)?;
                registered.chain = Chain::create(program, width, registered.module.prefix, room)?;
                registered.unwinding = true;
                let globals = registered.chain.globals(width);
                width.write(program, globals + width.bytes(), self.records.root())?;
                next = Stage::BeginFrames(at + 1);
                step = Some(self.call(at, Export::UnwindBegin, globals));
            }
            Stage::BeginFrames(_) => self.phase = Phase::Saving,

            // Seal
            Stage::Sealing(at) if at < count => {
                next = Stage::Sealing(at + 1);
                step = Some(self.call(at, Export::UnwindEnd, 0));
            }
            Stage::Sealing(_) => {
                self.modules.iter_mut().for_each(|registered| registered.unwinding = false);
                self.drop_pending();
                self.order.finish(program, &mut self.records)?;
                self.save_stacks(program)?;
                next = Stage::SaveReferences;
            }
            Stage::SaveReferences => {
                match self.sequence.operation {
                    Operation::ResumeExhausted => self.references.complete(program)?,
                    _ => self.references.save(program, &mut self.records)?,
                }
                next = Stage::SealRecords;
            }
            Stage::SealRecords => {
                self.records.seal(program)?;
                match self.sequence.operation {
                    Operation::SaveTables => next = Stage::FinishReferences,
                    Operation::ResumeExhausted => next = Stage::ResumeReferences,
                    _ => {
                        let stack = self.first_stack()?;
                        width.write(program, self.anchor, stack)?;
                        self.phase = Phase::Saved;
                    }
                }
            }

            // Resume
            Stage::ResumeReferences => {
                let exhausted = self.sequence.operation == Operation::ResumeExhausted;
                self.sequence.aborting = exhausted || self.sequence.operation == Operation::Resume { failed: true };
                next = if exhausted { Stage::BeginStacks(0) } else { Stage::RestoreModules(0) };
            }
            Stage::CheckIdentities(0) if !self.records.is_active() => {
                self.open_records(program)?;
                next = Stage::CheckIdentities(0);
            }
            Stage::CheckIdentities(at) if at < count => {
                let module = self.modules[at].module.id;
                let record = self.records.find(program, Kind::Module, module, 0, 0)?;
                let sized = record.bytes == abi::WPK_FORK_MODULE_STATE_MODULE_RECORD_PAYLOAD_SIZE.into();
                ensure(sized, "a module's record has an impossible size", record.at, record.bytes.into())?;
                next = Stage::IdentityChecked(at);
                step = Some(Step::CheckIdentity { module, at: record.at });
            }
            Stage::CheckIdentities(_) => {
                self.no_other_modules(program)?;
                next = Stage::RestoreReferences;
            }
            Stage::IdentityChecked(at) => {
                let module = self.modules[at].module.id;
                ensure(answer == 1, "a module is not the one that was saved", module.into(), at as u64)?;
                next = Stage::CheckIdentities(at + 1);
            }
            Stage::RestoreReferences => {
                match self.sequence.operation {
                    // It may have opened them before its modules existed.
                    Operation::ResumeChild { .. } if self.references.is_open() => {}
                    Operation::ResumeChild { own, .. } => {
                        self.read_references(program, self.records.root(), own.map(|_| (0, 0)))?;
                    }
                    // Another thread's, which others read, too.
                    _ => self.read_references(program, self.records.root(), Some((0, 0)))?,
                }
                next = Stage::RestoreModules(0);
                step = Some(Step::References(References::Make));
            }
            Stage::RestoreModules(at) if at < count => {
                let export = if tables_only { Export::RestoreTables } else { Export::RestoreState };
                next = Stage::RestoreModules(at + 1);
                step = Some(self.call_state(at, export));
            }
            Stage::RestoreModules(_) if tables_only => next = Stage::FinishReferences,
            Stage::RestoreModules(_) => next = Stage::FinishModules(0),
            Stage::FinishModules(at) if at < count => {
                next = Stage::FinishModules(at + 1);
                step = Some(self.call_state(at, Export::FinishRestore));
            }
            Stage::FinishModules(_) => {
                if matches!(self.sequence.operation, Operation::ResumeChild { .. }) {
                    self.open_stacks(program)?;
                }
                next = Stage::BeginStacks(0);
            }
            Stage::BeginStacks(at) if at < count => {
                next = Stage::BeginStacks(at + 1);
                if self.modules[at].chain.is_active() {
                    let globals = self.begin_stack(program, at)?;
                    let on_demand = self.modules[at].module.largest_frame.is_some();
                    let export = if on_demand || !self.sequence.aborting {
                        Export::RewindBegin
                    } else {
                        Export::AbortBegin
                    };
                    if on_demand {
                        next = Stage::RestoredGlobals(at);
                    }
                    step = Some(self.call(at, export, globals));
                }
            }
            Stage::RestoredGlobals(at) => {
                // Generated code calls the module's functions as if nothing
                // had happened.
                next = Stage::BeginStacks(at + 1);
                step = Some(self.call(at, Export::RewindEnd, 0));
            }
            Stage::BeginStacks(_) => {
                if self.sequence.borrowed {
                    self.references.leave_own_scratch(program)?;
                }
                self.order.rewind();
                self.phase = Phase::Resuming;
            }

            // Finish
            Stage::EndStacks(at) if at < count => {
                next = Stage::EndStacks(at + 1);
                let registered = &self.modules[at];
                if registered.replays() {
                    let export = if self.sequence.aborting { Export::AbortEnd } else { Export::RewindEnd };
                    step = Some(self.call(at, export, 0));
                }
            }
            Stage::EndStacks(_) => {
                if self.modules.iter().any(Registered::replays) {
                    self.all_read()?;
                }
                next = Stage::FinishReferences;
            }
            Stage::FinishReferences => {
                next = Stage::Release;
                step = Some(Step::References(References::Finish));
            }
            Stage::Release => {
                if self.sequence.operation == Operation::SaveTables {
                    // The caller takes the records, which name the references.
                    self.references.leave();
                    self.references.close(program)?;
                } else {
                    self.release(program)?;
                }
                next = Stage::Idle;
            }

            // Cancel
            Stage::Cancel(at) if at < count => {
                next = Stage::Cancel(at + 1);
                if core::mem::take(&mut self.modules[at].unwinding) {
                    step = Some(self.call(at, Export::UnwindEnd, 0));
                    self.sequence.expected = None;
                }
            }
            Stage::Cancel(_) => {
                next = Stage::Cancelled;
                step = Some(Step::References(References::Abort));
            }
            Stage::Cancelled => {
                let released = self.release(program);
                if let Err(error) = released {
                    self.sequence.failure.get_or_insert(error);
                }
            }
        }
        self.sequence.stage = next;
        Ok(step)
    }

    /// All modules on a stack resume their frames in the same way: a function
    /// that is replayed would run one of the other kind from its start.
    fn one_kind(&self) -> Result<(), Error> {
        let mut on_stack = self.modules.iter().filter(|registered| registered.chain.has_frames());
        let Some(first) = on_stack.next() else { return Ok(()) };
        match on_stack.find(|other| other.replays() != first.replays()) {
            Some(other) => {
                let (one, other) = (first.module.id.into(), other.module.id.into());
                Err(fault("a stack crosses modules that resume in different ways", one, other))
            }
            None => Ok(()),
        }
    }

    /// The globals that a child starts from: those of the program itself, if
    /// it is on the stack.
    fn first_stack(&self) -> Result<u64, Error> {
        let first = self.modules.iter().find(|registered| registered.chain.is_active());
        let first = first.ok_or(fault("a fork saved no frames", 0, 0))?;
        Ok(first.chain.globals(self.width))
    }

    /// Save where each module's stack is, and drop those without frames.
    /// After a fork that ran out of memory all stay: a module without frames
    /// may still have callers that are to go on.
    fn save_stacks(&mut self, program: &mut impl Program) -> Result<(), Error> {
        let width = self.width;
        self.one_kind()?;
        if self.sequence.operation == Operation::ResumeExhausted {
            return Ok(());
        }
        for at in 0..self.modules.len() {
            if !self.modules[at].chain.has_frames() {
                self.modules[at].chain.release(program, width)?;
            }
        }
        self.first_stack()?;
        let active = self.modules.iter().filter(|registered| registered.chain.is_active());
        let mut header = [0; HEADER];
        header[..4].copy_from_slice(&abi::WPK_FORK_ACTIVATION_CONTINUATIONS_MAGIC);
        header[4..6].copy_from_slice(&abi::WPK_FORK_ACTIVATION_CONTINUATIONS_VERSION.to_le_bytes());
        header[6..8].copy_from_slice(&(HEADER as u16).to_le_bytes());
        header[8..10].copy_from_slice(&(STACK as u16).to_le_bytes());
        let count = active.clone().count() as u32;
        header[12..16].copy_from_slice(&count.to_le_bytes());
        let bytes = HEADER as u64 + u64::from(count) * STACK as u64;
        let at = self.records.reserve(program, Kind::Stacks, 0, STACKS_OWNER, bytes)?;
        program.write(at, &header)?;
        for (index, registered) in active.enumerate() {
            let mut entry = [0; STACK];
            entry[..4].copy_from_slice(&registered.module.id.to_le_bytes());
            entry[8..].copy_from_slice(&registered.chain.globals(width).to_le_bytes());
            program.write(at + (HEADER + index * STACK) as u64, &entry)?;
        }
        self.records.commit(program, at)
    }

    fn open_records(&mut self, program: &mut impl Program) -> Result<(), Error> {
        self.sequence.aborting = false;
        let (root, owned) = match self.sequence.operation {
            Operation::ResumeChild { stack, own } => {
                self.sequence.borrowed = own.is_some();
                self.sequence.own = own.unwrap_or((0, 0));
                (self.width.read(program, crate::end(stack, self.width.bytes())?)?, own.is_none())
            }
            Operation::RestoreTables { records } => (records, false),
            _ => (0, false),
        };
        self.records.open(program, root, owned)
    }

    /// Whether every module that was saved is there again.
    fn no_other_modules(&mut self, program: &impl Program) -> Result<(), Error> {
        let mut cursor = crate::RecordCursor::new(self.width, self.records.root());
        while let Some(record) = cursor.next(program)? {
            let missing = record.kind == Kind::Module
                && !self.modules.iter().any(|registered| registered.module.id == record.module);
            ensure(!missing, "a module that was saved is not there", record.module.into(), record.at)?;
        }
        Ok(())
    }

    /// Find the saved stack of each module, in a child.
    fn open_stacks(&mut self, program: &mut impl Program) -> Result<(), Error> {
        let Operation::ResumeChild { stack, .. } = self.sequence.operation else { return Ok(()) };
        let width = self.width;
        self.order.open(program, &mut self.records)?;
        let record = self.records.find(program, Kind::Stacks, 0, STACKS_OWNER, 0)?;
        ensure(record.bytes as usize >= HEADER, "a fork did not save where its stacks are", record.at, record.bytes.into())?;
        let mut header = [0; HEADER];
        program.read(record.at, &mut header)?;
        let count = u32_at(&header, 12);
        let known = header[..4] == abi::WPK_FORK_ACTIVATION_CONTINUATIONS_MAGIC
            && u16_at(&header, 4) == abi::WPK_FORK_ACTIVATION_CONTINUATIONS_VERSION
            && usize::from(u16_at(&header, 6)) == HEADER
            && usize::from(u16_at(&header, 8)) == STACK
            && u16_at(&header, 10) == 0
            && u64_at(&header, 16) == 0
            && u64::from(record.bytes) == HEADER as u64 + u64::from(count) * STACK as u64;
        ensure(known, "memory does not hold where the stacks of a fork are", record.at, count.into())?;
        for index in 0..u64::from(count) {
            let mut entry = [0; STACK];
            program.read(record.at + HEADER as u64 + index * STACK as u64, &mut entry)?;
            let (id, globals) = (u32_at(&entry, 0), u64_at(&entry, 8));
            let registered = self.modules.iter_mut().find(|registered| registered.module.id == id);
            let registered = registered.filter(|registered| !registered.chain.is_active());
            let registered = registered.ok_or(fault("a stack is of no module, or a second one", id.into(), globals))?;
            let chain = Chain::open(program, width, globals)?;
            ensure(chain.has_frames(), "a module's stack has no frames", id.into(), globals)?;
            registered.chain = chain;
        }
        let first = self.first_stack()?;
        ensure(first == stack, "a child starts from another stack than was saved", first, stack)?;
        if !self.sequence.borrowed {
            width.write(program, self.anchor, stack)?;
        }
        self.one_kind()
    }

    /// Prepare to read a module's frames from the outermost. Returns where its
    /// globals are.
    fn begin_stack(&mut self, program: &mut impl Program, at: usize) -> Result<u64, Error> {
        let (width, registered) = (self.width, &mut self.modules[at]);
        let globals = registered.chain.globals(width);
        registered.chain = Chain::open(program, width, globals)?;
        if !self.sequence.borrowed {
            return Ok(globals);
        }
        // Its parent's globals must stay as they are: a module that replays
        // its frames writes to them.
        let (own, room) = self.sequence.own;
        let (start, prefix) = (round_up(own, ALIGNMENT)?, u64::from(registered.module.prefix));
        let left = room.checked_sub(start - own).and_then(|room| room.checked_sub(prefix));
        let left = left.ok_or(fault("a vfork child has too little memory of its own", own, room))?;
        ensure(start != 0, "a vfork child has no memory of its own", own, room)?;
        crate::copy(program, globals, start, prefix)?;
        self.sequence.own = (crate::end(start, prefix)?, left);
        Ok(start)
    }

    /// Unmap what the fork saved, unless it is another process's, and forget
    /// it. Goes through all of it even if some of it is wrong.
    fn release(&mut self, program: &mut impl Program) -> Result<(), Error> {
        let (width, borrowed) = (self.width, self.sequence.borrowed);
        let mut result = Ok(());
        let mut had_stack = false;
        for registered in self.modules.iter_mut() {
            registered.unwinding = false;
            if !registered.chain.is_active() {
                continue;
            }
            had_stack = true;
            let released = if borrowed { Ok(()) } else { registered.chain.release(program, width) };
            registered.chain = Chain::EMPTY;
            result = result.and(released);
        }
        if had_stack && !borrowed {
            result = result.and(width.write(program, self.anchor, 0));
        }
        self.reset();
        self.sequence.borrowed = false;
        result.and(self.references.close(program)).and(self.records.close(program))
    }

    /// The records of [`Operation::SaveTables`]: their first chunk, which now
    /// belongs to the caller ([`crate::release_records`]).
    pub fn take_records(&mut self) -> u64 {
        self.records.take()
    }
}

/// The record of the stacks: a header, then for each module its id, 4 bytes of
/// 0 and the address of its globals (8 bytes).
const HEADER: usize = abi::WPK_FORK_ACTIVATION_CONTINUATIONS_HEADER_SIZE as usize;
const STACK: usize = abi::WPK_FORK_ACTIVATION_CONTINUATION_ENTRY_SIZE as usize;
