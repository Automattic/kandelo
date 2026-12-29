//! The memory that a process works in: its own, or its parent's.
//!
//! A `vfork` child runs in the memory of its parent until it executes a
//! program or ends, and the parent's other threads run on meanwhile. There is
//! one record of what is mapped there, whoever maps it. If the child had a
//! copy, both could give away the same place, and what the child maps would be
//! forgotten when it ends, though the heap in that memory uses it.
//!
//! The parent can leave first: another of its threads executes a program, or
//! it is killed. The memory is the child's from then on.

use super::MemoryManager;
use crate::io_owner::IoRc;
use core::cell::{Cell, UnsafeCell};
use core::ops::{Deref, DerefMut};
use wasm_posix_shared::Errno;

struct Lent {
    memory: UnsafeCell<MemoryManager>,
    owner: Cell<u32>,
    /// One child at a time works in a memory that is not its own.
    borrower: Cell<Option<u32>>,
}

enum Place {
    /// Never lent.
    Own(MemoryManager),
    Lent(IoRc<Lent>),
}

pub struct ProcessMemory(Place);

impl ProcessMemory {
    pub fn new() -> Self {
        MemoryManager::new().into()
    }

    /// Make the memory of `owner` one that [`lend`](Self::lend) can lend: all
    /// of that can fail here.
    pub(crate) fn prepare_loan(&mut self, owner: u32) -> Result<(), Errno> {
        if self.owner(owner) != owner || self.borrower().is_some() {
            return Err(Errno::EAGAIN);
        }
        if let Place::Own(own) = &mut self.0 {
            // Allocate first: a failure must not take the record with it.
            let lent = IoRc::try_new(Lent {
                memory: UnsafeCell::new(MemoryManager::new()),
                owner: Cell::new(owner),
                borrower: Cell::new(None),
            })?;
            // SAFETY: nobody else has `lent` yet.
            core::mem::swap(own, unsafe { &mut *lent.memory.get() });
            self.0 = Place::Lent(lent);
        }
        Ok(())
    }

    /// The same memory for `borrower`, a `vfork` child that is in the process
    /// table. The loan lasts until one of the two leaves.
    pub(crate) fn lend(&self, borrower: u32) -> Self {
        let Place::Lent(lent) = &self.0 else { panic!("a loan that nobody prepared") };
        assert_eq!(lent.borrower.replace(Some(borrower)), None, "one child at a time");
        Self(Place::Lent(lent.clone()))
    }

    /// The process that works here besides the owner.
    pub(crate) fn borrower(&self) -> Option<u32> {
        match &self.0 {
            Place::Own(_) => None,
            Place::Lent(lent) => lent.borrower.get(),
        }
    }

    /// The process whose memory this is, for a process `pid` that works here.
    pub fn owner(&self, pid: u32) -> u32 {
        match &self.0 {
            Place::Own(_) => pid,
            Place::Lent(lent) => lent.owner.get(),
        }
    }

    /// Process `pid` works here no more, but another one does. What is mapped
    /// stays. Returns the new owner if `pid` was the owner.
    pub(crate) fn leave_to_other(&mut self, pid: u32) -> Option<u32> {
        let Place::Lent(lent) = &self.0 else { return None };
        let borrower = lent.borrower.take()?;
        let heir = (lent.owner.get() == pid).then_some(borrower);
        if let Some(heir) = heir {
            lent.owner.set(heir);
        }
        *self = Self::new();
        heir
    }
}

impl From<MemoryManager> for ProcessMemory {
    fn from(own: MemoryManager) -> Self {
        Self(Place::Own(own))
    }
}

// SAFETY of both: the kernel runs one call at a time, and nobody keeps a
// reference to the memory of one process while it uses that of another,
// whether or not the process is in the table yet.
impl Deref for ProcessMemory {
    type Target = MemoryManager;
    fn deref(&self) -> &MemoryManager {
        match &self.0 {
            Place::Own(own) => own,
            Place::Lent(lent) => unsafe { &*lent.memory.get() },
        }
    }
}

impl DerefMut for ProcessMemory {
    fn deref_mut(&mut self) -> &mut MemoryManager {
        match &mut self.0 {
            Place::Own(own) => own,
            Place::Lent(lent) => unsafe { &mut *lent.memory.get() },
        }
    }
}
