//! The shared libraries that a process has loaded, and what the program changed
//! in its function table since.
//!
//! Every thread and every fork child runs in a Worker with instances and a
//! function table of its own, so each has to load the same libraries at the same
//! places. The thread that calls `dlopen` or `dlclose` tells the kernel the new
//! list, and the others read it before they go on. A generation counts the
//! changes.
//!
//! WHY the kernel has it: it is state of the process, like its mappings. The
//! program cannot damage it, a fork child gets it together with the memory it
//! describes, and exec and exit drop it.
//!
//! WHY records and not fields: so far only the Workers read what is in them. The
//! kernel checks their form.

use wasm_posix_shared::Errno;
use wasm_posix_shared::libraries::{
    CHUNK_BYTES, MAX_CHANGE_BYTES, MAX_CHANGES, MAX_LIST_BYTES, change, header, kind, library, opening,
};

use crate::io_owner::IoArc;
use crate::{IoBox, IoBuffer};

type Record = IoArc<IoBuffer<u8>>;

/// Shared by a process and its fork children until one of them changes it. The
/// records stay shared even then.
struct List {
    generation: u64,
    next_handle: u64,
    table: u64,
    table_generation: u64,
    records: IoBuffer<Record>,
    changes: IoBuffer<Record>,
}

const FIRST_HANDLE: u64 = 2;
static EMPTY: List = List {
    generation: 0,
    next_handle: FIRST_HANDLE,
    table: 0,
    table_generation: 0,
    records: IoBuffer::new(),
    changes: IoBuffer::new(),
};

#[derive(Default)]
pub struct Libraries {
    now: Option<IoArc<List>>,
    /// The part of a new list that a thread has told.
    next: Option<IoBox<IoBuffer<Record>>>,
    /// How long that part is.
    next_bytes: usize,
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn long(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

const fn padded(bytes: usize) -> usize {
    bytes.next_multiple_of(8)
}

/// The kind of a record of the right length and form.
fn check(record: &[u8]) -> Result<u32, Errno> {
    let ensure = |right: bool| right.then_some(()).ok_or(Errno::EINVAL);
    ensure(record.len() >= 8 && record.len() <= CHUNK_BYTES && word(record, 0) as usize == record.len())?;
    let kind = word(record, 4);
    // Each part is shorter than 4 GiB, so the sums cannot overflow.
    let length = match kind {
        kind::LIBRARY => {
            ensure(record.len() >= library::BYTES)?;
            let names = word(record, library::NAME_BYTES) as usize + word(record, library::PROVIDERS_BYTES) as usize;
            ensure(word(record, library::NAME_BYTES) != 0)?;
            ensure(word(record, library::FLAGS) & !library::FLAGS_KNOWN == 0)?;
            ensure((word(record, library::HANDLE) == 0) == (word(record, library::REFERENCES) == 0))?;
            library::BYTES + padded(names) + word(record, library::MAPPINGS) as usize * 32
        }
        kind::OPENING => {
            ensure(record.len() >= opening::BYTES)?;
            ensure(word(record, opening::NAME_BYTES) != 0 && word(record, opening::TOKEN) != 0)?;
            ensure(word(record, opening::FLAGS) & !library::FLAG_GLOBAL == 0)?;
            opening::BYTES + padded(word(record, opening::NAME_BYTES) as usize)
        }
        kind::CHANGE => {
            ensure(record.len() > change::BYTES && (record.len() - change::BYTES).is_multiple_of(change::RUN_BYTES))?;
            record.len()
        }
        _ => return Err(Errno::EINVAL),
    };
    ensure(length == record.len())?;
    Ok(kind)
}

fn pointers(records: &IoBuffer<Record>, more: usize) -> Result<IoBuffer<Record>, Errno> {
    let mut copy = IoBuffer::try_with_capacity(records.len() + more)?;
    for record in records.iter() {
        copy.try_push(record.clone())?;
    }
    Ok(copy)
}

impl Libraries {
    fn list(&self) -> &List {
        self.now.as_deref().unwrap_or(&EMPTY)
    }

    pub fn generation(&self) -> u64 {
        self.list().generation
    }

    /// Whether the program changed the function table itself.
    pub fn table_changed(&self) -> bool {
        self.list().table != 0 || !self.list().changes.is_empty()
    }

    /// The list that a fork child begins with, which costs nothing.
    pub fn of_child(&self) -> Self {
        Self { now: self.now.clone(), ..Self::default() }
    }

    /// Copy the list from byte `from` into `out`, with the table changes later
    /// than generation `after`, and return how many bytes that is.
    pub fn read(&self, from: usize, after: u64, out: &mut [u8]) -> usize {
        let list = self.list();
        let later = |record: &&Record| long(record, change::GENERATION) > after;
        let mut first = [0; header::BYTES];
        for (at, value) in [
            (header::GENERATION, list.generation),
            (header::NEXT_HANDLE, list.next_handle),
            (header::TABLE, list.table),
            (header::TABLE_GENERATION, list.table_generation),
        ] {
            first[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        for (at, count) in
            [(header::RECORDS, list.records.len()), (header::CHANGES, list.changes.iter().filter(later).count())]
        {
            first[at..at + 4].copy_from_slice(&(count as u32).to_le_bytes());
        }
        let (mut skip, mut written) = (from, 0);
        let records = list.records.iter().chain(list.changes.iter().filter(later)).map(|record| &record[..]);
        for part in core::iter::once(&first[..]).chain(records) {
            let before = skip.min(part.len());
            skip -= before;
            let part = &part[before..];
            let count = part.len().min(out.len() - written);
            out[written..written + count].copy_from_slice(&part[..count]);
            written += count;
        }
        written
    }

    /// Append `records` to the `told` ones of the new list, or begin one.
    pub fn put(&mut self, told: u64, mut records: &[u8]) -> Result<(), Errno> {
        if told == 0 {
            self.next = Some(IoBox::try_new(IoBuffer::new())?);
            self.next_bytes = 0;
        } else if self.next.as_ref().is_none_or(|next| next.len() as u64 != told) {
            return Err(Errno::EINVAL);
        }
        while !records.is_empty() {
            let length = u32::from_le_bytes(*records.first_chunk().ok_or(Errno::EINVAL)?) as usize;
            if length == 0 {
                break;
            }
            let (record, rest) = records.split_at_checked(length).ok_or(Errno::EINVAL)?;
            self.put_one(record)?;
            records = rest;
        }
        Ok(())
    }

    fn put_one(&mut self, record: &[u8]) -> Result<(), Errno> {
        if check(record)? == kind::CHANGE {
            return Err(Errno::EINVAL);
        }
        self.next_bytes += record.len();
        if self.next_bytes > MAX_LIST_BYTES {
            self.next = None;
            return Err(Errno::ENOMEM);
        }
        // Nearly all of a list is as it was, and a parent or child has the same.
        let known = self.list().records.iter().find(|known| known[..] == *record).cloned();
        let next = self.next.as_mut().ok_or(Errno::EINVAL)?;
        let record = match known {
            Some(known) => known,
            None => IoArc::try_new(IoBuffer::copy_from(record)?)?,
        };
        next.try_push(record)
    }

    /// Append `records` too, and make the new list the process's.
    pub fn commit(&mut self, told: u64, records: &[u8], next_handle: u64) -> Result<u64, Errno> {
        if !(FIRST_HANDLE..=1 << 32).contains(&next_handle) {
            return Err(Errno::EINVAL);
        }
        self.put(told, records)?;
        let records = self.next.take().ok_or(Errno::EINVAL)?.into_inner();
        self.replace(|list, generation| {
            Ok(List { generation, next_handle, records, changes: pointers(&list.changes, 0)?, ..*list })
        })
    }

    /// Add a change of the table, and write its generation into it.
    pub fn change(&mut self, record: &mut [u8]) -> Result<u64, Errno> {
        if check(record)? != kind::CHANGE {
            return Err(Errno::EINVAL);
        }
        let changes = &self.list().changes;
        let bytes: usize = changes.iter().map(|change| change.len()).sum();
        if changes.len() == MAX_CHANGES || bytes + record.len() > MAX_CHANGE_BYTES {
            return Err(Errno::ENOSPC);
        }
        self.replace(|list, generation| {
            record[change::GENERATION..][..8].copy_from_slice(&generation.to_le_bytes());
            let mut changes = pointers(&list.changes, 1)?;
            changes.try_push(IoArc::try_new(IoBuffer::copy_from(record)?)?)?;
            Ok(List { generation, records: pointers(&list.records, 0)?, changes, ..*list })
        })
    }

    /// The whole table is saved at `table`. Returns the generation and where it
    /// was saved before.
    pub fn save(&mut self, table: u64) -> Result<(u64, u64), Errno> {
        if table == 0 {
            return Err(Errno::EINVAL);
        }
        let before = self.list().table;
        let generation = self.replace(|list, generation| {
            Ok(List {
                generation,
                table,
                table_generation: generation,
                records: pointers(&list.records, 0)?,
                changes: IoBuffer::new(),
                ..*list
            })
        })?;
        Ok((generation, before))
    }

    fn replace(&mut self, change: impl FnOnce(&List, u64) -> Result<List, Errno>) -> Result<u64, Errno> {
        let list = self.list();
        let generation = list.generation + 1;
        self.now = Some(IoArc::try_new(change(list, generation)?)?);
        Ok(generation)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn set(record: &mut [u8], at: usize, value: u32) {
        record[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    pub(crate) fn library(name: &str, memory: u64) -> Vec<u8> {
        let mut record = vec![0; library::BYTES + padded(name.len()) + 32];
        let length = record.len() as u32;
        for (at, value) in
            [(0, length), (4, kind::LIBRARY), (library::NAME_BYTES, name.len() as u32), (library::MAPPINGS, 1)]
        {
            set(&mut record, at, value);
        }
        record[library::MEMORY..][..8].copy_from_slice(&memory.to_le_bytes());
        record[library::BYTES..][..name.len()].copy_from_slice(name.as_bytes());
        record
    }

    fn change_of(runs: usize) -> Vec<u8> {
        let mut record = vec![0; change::BYTES + runs * change::RUN_BYTES];
        let length = record.len() as u32;
        set(&mut record, 0, length);
        set(&mut record, 4, kind::CHANGE);
        record
    }

    pub(crate) fn tell(libraries: &mut Libraries, records: &[Vec<u8>]) -> u64 {
        // The first alone, and the others together.
        let (first, others) = records.split_at(records.len().min(1));
        libraries.put(0, &first.concat()).unwrap();
        libraries.commit(first.len() as u64, &[&others.concat()[..], &[0; 16]].concat(), 5).unwrap()
    }

    /// Read in pieces of `chunk` bytes.
    pub(crate) fn read(libraries: &Libraries, after: u64, chunk: usize) -> Vec<u8> {
        let mut all = Vec::new();
        loop {
            let mut piece = vec![0xee; chunk];
            let count = libraries.read(all.len(), after, &mut piece);
            all.extend(&piece[..count]);
            if count < chunk {
                return all;
            }
        }
    }

    #[test]
    fn a_reader_gets_the_list_in_pieces_of_any_size() {
        let mut libraries = Libraries::default();
        let empty = read(&libraries, 0, 7);
        assert_eq!((empty.len(), long(&empty, header::NEXT_HANDLE)), (header::BYTES, 2));
        let records = [library("a.so", 65536), library("directory/b.so", 131072)];
        assert_eq!(tell(&mut libraries, &records), 1);
        assert_eq!(libraries.change(&mut change_of(3)), Ok(2));
        assert_eq!(libraries.change(&mut change_of(1)), Ok(3));
        assert!(libraries.table_changed());
        let whole = read(&libraries, 0, CHUNK_BYTES);
        for chunk in 1..200 {
            assert_eq!(read(&libraries, 0, chunk), whole);
        }
        assert_eq!((long(&whole, header::GENERATION), long(&whole, header::NEXT_HANDLE)), (3, 5));
        assert_eq!((word(&whole, header::RECORDS), word(&whole, header::CHANGES)), (2, 2));
        assert_eq!(whole[header::BYTES..][..records[0].len() + records[1].len()], records.concat());
        // One that has generation 2 gets only the change after it.
        let later = read(&libraries, 2, 64);
        assert_eq!(word(&later, header::CHANGES), 1);
        assert_eq!(later.len(), whole.len() - change_of(3).len());
    }

    #[test]
    fn a_child_shares_the_list_until_one_of_them_changes_it() {
        let mut parent = Libraries::default();
        let (a, b) = (library("a.so", 1), library("b.so", 2));
        tell(&mut parent, &[a.clone(), b.clone()]);
        let mut child = parent.of_child();
        assert_eq!(parent.now.as_ref().unwrap().identity(), child.now.as_ref().unwrap().identity());
        let before = read(&parent, 0, 512);
        tell(&mut child, &[b.clone(), library("c.so", 3)]);
        assert_eq!(read(&parent, 0, 512), before);
        assert_eq!((parent.generation(), child.generation()), (1, 2));
        assert_eq!(parent.list().records[1].identity(), child.list().records[0].identity());
        // Nothing is left when both are gone, but for the record held here.
        let record = parent.list().records[1].clone();
        drop((parent, child));
        assert_eq!(record.strong_count(), 1);
    }

    #[test]
    fn a_list_is_the_old_one_until_it_is_told_whole() {
        let mut libraries = Libraries::default();
        assert_eq!(libraries.put(1, &library("a.so", 1)), Err(Errno::EINVAL));
        assert_eq!(libraries.commit(1, &[], 2), Err(Errno::EINVAL));
        tell(&mut libraries, &[library("a.so", 1)]);
        let before = read(&libraries, 0, 512);
        libraries.put(0, &library("b.so", 2)).unwrap();
        for told in [2, u64::MAX] {
            assert_eq!(libraries.commit(told, &library("c.so", 3), 2), Err(Errno::EINVAL));
        }
        assert_eq!(read(&libraries, 0, 512), before);
        // A thread that ended meanwhile leaves nothing behind.
        assert_eq!(read(&libraries.of_child(), 0, 512), before);
        tell(&mut libraries, &[]);
        assert_eq!(word(&read(&libraries, 0, 512), header::RECORDS), 0);
        for handle in [0, 1, (1 << 32) + 1] {
            assert_eq!(libraries.commit(0, &[], handle), Err(Errno::EINVAL));
        }
    }

    #[test]
    fn a_list_cannot_fill_the_kernels_memory() {
        let mut libraries = Libraries::default();
        tell(&mut libraries, &[library("a.so", 1)]);
        let before = read(&libraries, 0, 512);
        let long = library(&"x".repeat(CHUNK_BYTES - library::BYTES - 32), 2);
        assert_eq!(long.len(), CHUNK_BYTES);
        for told in 0..(MAX_LIST_BYTES / CHUNK_BYTES) as u64 {
            libraries.put(told, &long).unwrap();
        }
        assert_eq!(libraries.commit((MAX_LIST_BYTES / CHUNK_BYTES) as u64, &library("b.so", 3), 2), Err(Errno::ENOMEM));
        // The rest of it is given back, and the old list stays.
        assert!(libraries.next.is_none());
        assert_eq!(read(&libraries, 0, 512), before);
        tell(&mut libraries, &[library("b.so", 3)]);
    }

    #[test]
    fn saving_the_table_drops_its_changes() {
        let mut libraries = Libraries::default();
        for _ in 0..MAX_CHANGES {
            libraries.change(&mut change_of(1)).unwrap();
        }
        assert_eq!(libraries.change(&mut change_of(1)), Err(Errno::ENOSPC));
        assert_eq!(libraries.save(0), Err(Errno::EINVAL));
        assert_eq!(libraries.save(4096), Ok((257, 0)));
        assert_eq!(libraries.save(8192), Ok((258, 4096)));
        let list = read(&libraries, 0, 512);
        assert_eq!((long(&list, header::TABLE), long(&list, header::TABLE_GENERATION)), (8192, 258));
        // Few large ones are too many, too.
        let runs = (CHUNK_BYTES - change::BYTES) / change::RUN_BYTES;
        let mut kept = 0;
        while libraries.change(&mut change_of(runs)).is_ok() {
            kept += change_of(runs).len();
        }
        assert!(kept <= MAX_CHANGE_BYTES && kept + CHUNK_BYTES > MAX_CHANGE_BYTES);
    }

    #[test]
    fn a_record_of_another_form_is_refused() {
        let mut libraries = Libraries::default();
        let right = library("a.so", 1);
        let wrong = |at: usize, value: u32| {
            let mut record = right.clone();
            set(&mut record, at, value);
            record
        };
        for record in [
            vec![0; 3], vec![1], right[..right.len() - 8].to_vec(), change_of(1), [&right[..], &[8; 8]].concat(),
            wrong(0, 8), wrong(4, 0), wrong(4, kind::OPENING), wrong(4, kind::CHANGE), wrong(4, 9),
            wrong(library::NAME_BYTES, 0), wrong(library::NAME_BYTES, u32::MAX), wrong(library::PROVIDERS_BYTES, u32::MAX),
            wrong(library::MAPPINGS, u32::MAX), wrong(library::FLAGS, 4), wrong(library::HANDLE, 2),
        ] {
            assert_eq!(libraries.put(0, &record), Err(Errno::EINVAL), "{record:?}");
        }
        libraries.put(0, &right).unwrap();
        assert!(!libraries.table_changed());
        assert_eq!(libraries.change(&mut change_of(0)), Err(Errno::EINVAL));
        assert_eq!(libraries.change(&mut right.clone()), Err(Errno::EINVAL));
    }
}
