//! The shared libraries that a process has loaded, and what the program changed
//! in its function table since.
//!
//! Every thread and every fork child runs in a Worker with instances and a
//! function table of its own, so each has to load the same libraries at the same
//! places. The thread that calls `dlopen` or `dlclose` tells the kernel, and the
//! others read what is new before they go on.
//!
//! WHY the kernel has it: it is state of the process, like its mappings. The
//! program cannot damage it, a fork child gets it together with the memory it
//! describes, and exec and exit drop it.

use wasm_posix_shared::Errno;
use wasm_posix_shared::libraries::{CHUNK_BYTES, MAX_CHANGE_BYTES, MAX_CHANGES, MAX_LIBRARIES, change, header, library};

use crate::IoBuffer;
use crate::io_owner::IoArc;

/// As the Workers exchange it. The kernel reads only its number.
type Library = [u8; library::BYTES];

/// Shared by a process and its fork children until one of them changes it. The
/// changes of the table stay shared even then.
struct List {
    generation: u64,
    table: u64,
    table_generation: u64,
    libraries: IoBuffer<Library>,
    changes: IoBuffer<IoArc<IoBuffer<u8>>>,
}

static EMPTY: List =
    List { generation: 0, table: 0, table_generation: 0, libraries: IoBuffer::new(), changes: IoBuffer::new() };

#[derive(Default)]
pub struct Libraries(Option<IoArc<List>>);

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn long(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn copy<T: Clone>(items: impl Iterator<Item = T>, capacity: usize) -> Result<IoBuffer<T>, Errno> {
    let mut copy = IoBuffer::try_with_capacity(capacity)?;
    for item in items {
        copy.try_push(item)?;
    }
    Ok(copy)
}

impl Libraries {
    fn list(&self) -> &List {
        self.0.as_deref().unwrap_or(&EMPTY)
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
        Self(self.0.clone())
    }

    /// Copy from byte `from` what a Worker at generation `after` lacks
    /// (`op::READ`) into `out`, and return how many bytes that is.
    pub fn read(&self, from: usize, after: u64, out: &mut [u8]) -> usize {
        let list = self.list();
        let newer = || list.libraries.iter().filter(|one| long(*one, library::NUMBER) > after);
        let later = || list.changes.iter().filter(|one| long(one, change::GENERATION) > after);
        let mut first = [0; header::BYTES];
        for (at, value) in [
            (header::GENERATION, list.generation),
            (header::TABLE, list.table),
            (header::TABLE_GENERATION, list.table_generation),
        ] {
            first[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        for (at, count) in [
            (header::NUMBERS, list.libraries.len()),
            (header::LIBRARIES, newer().count()),
            (header::CHANGES, later().count()),
        ] {
            first[at..at + 4].copy_from_slice(&(count as u32).to_le_bytes());
        }
        let (mut skip, mut written) = (from, 0);
        let mut copy = |part: &[u8]| {
            let before = skip.min(part.len());
            skip -= before;
            let part = &part[before..];
            let count = part.len().min(out.len() - written);
            out[written..written + count].copy_from_slice(&part[..count]);
            written += count;
        };
        copy(&first);
        list.libraries.iter().for_each(|one| copy(&one[library::NUMBER..][..8]));
        newer().for_each(|one| copy(one));
        later().for_each(|one| copy(one));
        written
    }

    /// Add a library and return its number, the new generation.
    pub fn add(&mut self, library: &[u8]) -> Result<u64, Errno> {
        let mut library: Library = library.try_into().map_err(|_| Errno::EINVAL)?;
        let known = |one: &Library| {
            [library::RECORD, library::RECORD_GENERATION].iter().all(|at| long(one, *at) == long(&library, *at))
        };
        if long(&library, library::NUMBER) != 0
            || long(&library, library::RECORD) == 0
            || long(&library, library::RECORD_GENERATION) == 0
            || self.list().libraries.iter().any(known)
        {
            return Err(Errno::EINVAL);
        }
        if self.list().libraries.len() == MAX_LIBRARIES {
            return Err(Errno::ENOMEM);
        }
        self.replace(|list, generation| {
            library[library::NUMBER..][..8].copy_from_slice(&generation.to_le_bytes());
            let mut libraries = copy(list.libraries.iter().copied(), list.libraries.len() + 1)?;
            libraries.try_push(library)?;
            Ok(List { generation, libraries, changes: copy(list.changes.iter().cloned(), list.changes.len())?, ..*list })
        })
    }

    pub fn remove(&mut self, number: u64) -> Result<u64, Errno> {
        if !self.list().libraries.iter().any(|one| long(one, library::NUMBER) == number) {
            return Err(Errno::EINVAL);
        }
        self.replace(|list, generation| {
            let others = list.libraries.iter().filter(|one| long(*one, library::NUMBER) != number);
            let libraries = copy(others.copied(), list.libraries.len() - 1)?;
            Ok(List { generation, libraries, changes: copy(list.changes.iter().cloned(), list.changes.len())?, ..*list })
        })
    }

    /// Add a change of the table, and write its generation into it.
    pub fn change(&mut self, record: &mut [u8]) -> Result<u64, Errno> {
        if record.len() <= change::BYTES
            || record.len() > CHUNK_BYTES
            || !(record.len() - change::BYTES).is_multiple_of(change::RUN_BYTES)
            || word(record, change::LENGTH) as usize != record.len()
        {
            return Err(Errno::EINVAL);
        }
        let changes = &self.list().changes;
        let bytes: usize = changes.iter().map(|one| one.len()).sum();
        if changes.len() == MAX_CHANGES || bytes + record.len() > MAX_CHANGE_BYTES {
            return Err(Errno::ENOSPC);
        }
        self.replace(|list, generation| {
            record[change::GENERATION..][..8].copy_from_slice(&generation.to_le_bytes());
            let mut changes = copy(list.changes.iter().cloned(), list.changes.len() + 1)?;
            changes.try_push(IoArc::try_new(IoBuffer::copy_from(record)?)?)?;
            Ok(List { generation, libraries: copy(list.libraries.iter().copied(), list.libraries.len())?, changes, ..*list })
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
            let libraries = copy(list.libraries.iter().copied(), list.libraries.len())?;
            Ok(List { generation, table, table_generation: generation, libraries, changes: IoBuffer::new() })
        })?;
        Ok((generation, before))
    }

    fn replace(&mut self, change: impl FnOnce(&List, u64) -> Result<List, Errno>) -> Result<u64, Errno> {
        let list = self.list();
        let generation = list.generation + 1;
        self.0 = Some(IoArc::try_new(change(list, generation)?)?);
        Ok(generation)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn put(record: &mut [u8], at: usize, value: u64) {
        record[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    pub(crate) fn library(record: u64, generation: u64) -> Library {
        let mut library = [7; library::BYTES];
        put(&mut library, library::NUMBER, 0);
        put(&mut library, library::RECORD, record);
        put(&mut library, library::RECORD_GENERATION, generation);
        library
    }

    fn numbered(mut library: Library, number: u64) -> Library {
        put(&mut library, library::NUMBER, number);
        library
    }

    fn change_of(runs: usize) -> Vec<u8> {
        let mut record = vec![0; change::BYTES + runs * change::RUN_BYTES];
        let length = record.len() as u64;
        put(&mut record, change::LENGTH, length);
        record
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

    fn numbers(read: &[u8]) -> Vec<u64> {
        (0..word(read, header::NUMBERS) as usize).map(|index| long(read, header::BYTES + index * 8)).collect()
    }

    #[test]
    fn a_reader_gets_the_list_in_pieces_of_any_size() {
        let mut libraries = Libraries::default();
        assert_eq!(read(&libraries, 0, 7), [0; header::BYTES]);
        let (a, b) = (library(4096, 1), library(8192, 2));
        assert_eq!((libraries.add(&a), libraries.add(&b)), (Ok(1), Ok(2)));
        assert_eq!(libraries.change(&mut change_of(3)), Ok(3));
        assert_eq!(libraries.change(&mut change_of(1)), Ok(4));
        assert!(libraries.table_changed());
        let whole = read(&libraries, 0, CHUNK_BYTES);
        for chunk in 1..200 {
            assert_eq!(read(&libraries, 0, chunk), whole);
        }
        assert_eq!((long(&whole, header::GENERATION), word(&whole, header::CHANGES)), (4, 2));
        assert_eq!(numbers(&whole), [1, 2]);
        assert_eq!(whole[header::BYTES + 16..][..2 * library::BYTES], [numbered(a, 1), numbered(b, 2)].concat());
    }

    #[test]
    fn a_reader_gets_what_is_newer_and_the_numbers_of_all() {
        let mut libraries = Libraries::default();
        for record in 1..=3 {
            libraries.add(&library(record * 4096, record)).unwrap();
        }
        // One goes, and another comes to the same address.
        assert_eq!(libraries.remove(2), Ok(4));
        assert_eq!(libraries.remove(2), Err(Errno::EINVAL));
        let again = library(2 * 4096, 4);
        assert_eq!(libraries.add(&again), Ok(5));
        for after in [3, 4] {
            let read = read(&libraries, after, 100);
            assert_eq!((numbers(&read), word(&read, header::LIBRARIES)), (vec![1, 3, 5], 1));
            assert_eq!(read[header::BYTES + 24..], numbered(again, 5));
        }
        assert_eq!(word(&read(&libraries, 5, 100), header::LIBRARIES), 0);
    }

    #[test]
    fn a_child_shares_the_list_until_one_of_them_changes_it() {
        let mut parent = Libraries::default();
        parent.add(&library(4096, 1)).unwrap();
        parent.change(&mut change_of(1)).unwrap();
        let mut child = parent.of_child();
        assert_eq!(parent.0.as_ref().unwrap().identity(), child.0.as_ref().unwrap().identity());
        let before = read(&parent, 0, 512);
        assert_eq!(child.add(&library(8192, 2)), Ok(3));
        child.remove(1).unwrap();
        assert_eq!(read(&parent, 0, 512), before);
        assert_eq!(parent.list().changes[0].identity(), child.list().changes[0].identity());
        // Nothing is left when both are gone, but for the change held here.
        let change = parent.list().changes[0].clone();
        drop((parent, child));
        assert_eq!(change.strong_count(), 1);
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
    fn a_list_cannot_fill_the_kernels_memory() {
        let full = copy((1..=MAX_LIBRARIES as u64).map(|number| numbered(library(number, 1), number)), 0).unwrap();
        let generation = full.len() as u64;
        let list = List { generation, table: 0, table_generation: 0, libraries: full, changes: IoBuffer::new() };
        let mut libraries = Libraries(Some(IoArc::try_new(list).unwrap()));
        let another = library(1 << 20, 1);
        assert_eq!(libraries.add(&another), Err(Errno::ENOMEM));
        assert_eq!(libraries.generation(), generation);
        libraries.remove(1).unwrap();
        assert_eq!(libraries.add(&another), Ok(generation + 2));
    }

    #[test]
    fn a_record_of_another_form_is_refused() {
        let mut libraries = Libraries::default();
        let right = library(4096, 1);
        for wrong in [&right[1..], &[], &numbered(right, 1), &library(0, 1), &library(4096, 0)] {
            assert_eq!(libraries.add(wrong), Err(Errno::EINVAL));
        }
        let mut long = change_of(2);
        long.extend([0; 8]);
        for wrong in [&mut change_of(0)[..], &mut change_of(1)[..change::BYTES], &mut long] {
            assert_eq!(libraries.change(wrong), Err(Errno::EINVAL));
        }
        assert!(!libraries.table_changed());
        libraries.add(&right).unwrap();
        assert_eq!(libraries.add(&right), Err(Errno::EINVAL));
    }
}
