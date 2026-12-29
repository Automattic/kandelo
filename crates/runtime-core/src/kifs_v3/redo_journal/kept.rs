//! What a computer that is not saved changed: index pages and file blocks, by
//! their place after the image. A page or block takes about as much memory as
//! it has contents, because most files are smaller than a block.
use crate::filesystem_tree::PAGE_BYTES;
use crate::kifs_v3::BLOCK_BYTES;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ops::Range;
use wasm_posix_shared::Errno;

const BLOCK_PAGES: u64 = (BLOCK_BYTES / PAGE_BYTES) as u64;
/// A list of items for 16 pages, and a list of such lists for 4 MiB. Each edit
/// takes new places, so most lists are empty after a while, and take no memory.
const ITEMS: usize = 16;
const GROUPS: usize = 256;

/// One index page, or one file block, without the zeros at its end. An index
/// page has free space between its records and its slots, and goes without that.
/// Two bytes come first: where the zeros start, and [`BLOCK`].
#[derive(Default)]
struct Item(Box<[u8]>);

const HEADER: usize = 2;
const BLOCK: u16 = 0x8000;

impl Item {
    fn new(bytes: &[u8]) -> Result<Self, Errno> {
        let block = bytes.len() == BLOCK_BYTES;
        let (front, back) = if block { (used(bytes), &[][..]) } else { parts(bytes) };
        let mut item = Vec::new();
        item.try_reserve_exact(HEADER + front + back.len()).map_err(|_| Errno::ENOMEM)?;
        item.extend_from_slice(&(front as u16 | if block { BLOCK } else { 0 }).to_le_bytes());
        item.extend_from_slice(&bytes[..front]);
        item.extend_from_slice(back);
        Ok(Self(item.into_boxed_slice()))
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn header(&self) -> u16 {
        u16::from_le_bytes([self.0[0], self.0[1]])
    }

    /// How long the page or block is.
    fn length(&self) -> usize {
        if self.header() & BLOCK != 0 { BLOCK_BYTES } else { PAGE_BYTES }
    }

    fn front(&self) -> usize {
        usize::from(self.header() & !BLOCK)
    }

    fn read(&self, within: usize, dst: &mut [u8]) {
        let (front, back) = self.0[HEADER..].split_at(self.front());
        let copied = front.len().saturating_sub(within).min(dst.len());
        if copied != 0 {
            dst[..copied].copy_from_slice(&front[within..within + copied]);
        }
        dst[copied..].fill(0);
        let back_start = self.length() - back.len();
        let end = within + dst.len();
        if end > back_start {
            let from = within.max(back_start);
            dst[from - within..].copy_from_slice(&back[from - back_start..end - back_start]);
        }
    }

    /// Get the memory to change `range`. What the item holds stays the same.
    fn reserve(&mut self, range: Range<usize>) -> Result<(), Errno> {
        let (length, front) = (self.length(), self.front());
        let has_back = self.0.len() > HEADER + front;
        if range.end <= front && !has_back {
            return Ok(());
        }
        // A file that grows by a little at a time is not copied each time.
        let larger = if has_back { length } else { range.end.max(front + front / 4).next_multiple_of(64).min(length) };
        let mut item = Vec::new();
        item.try_reserve_exact(HEADER + larger).map_err(|_| Errno::ENOMEM)?;
        item.resize(HEADER + larger, 0);
        item[..HEADER].copy_from_slice(&(larger as u16 | self.header() & BLOCK).to_le_bytes());
        self.read(0, &mut item[HEADER..]);
        self.0 = item.into_boxed_slice();
        Ok(())
    }

    /// Change a part that [`Self::reserve`] got memory for, or zeros to zeros.
    fn write(&mut self, within: usize, src: &[u8]) {
        let front = self.front();
        let count = front.saturating_sub(within).min(src.len());
        if count != 0 {
            self.0[HEADER + within..HEADER + within + count].copy_from_slice(&src[..count]);
        }
        debug_assert!(src[count..].iter().all(|&byte| byte == 0));
    }
}

/// How many bytes there are up to the zeros at the end.
fn used(bytes: &[u8]) -> usize {
    // Most blocks are of small files. Skip the empty part in larger steps.
    let is_used = |line: &[u8; 64]| line.as_chunks::<8>().0.iter().fold(0, |all, word| all | u64::from_le_bytes(*word)) != 0;
    let Some(line) = bytes.as_chunks::<64>().0.iter().rposition(is_used) else { return 0 };
    let words = bytes[64 * line..64 * (line + 1)].as_chunks::<8>().0;
    let last = words.iter().rposition(|word| u64::from_le_bytes(*word) != 0).unwrap_or(0);
    64 * line + 8 * (last + 1)
}

/// An index page without its free space.
fn parts(page: &[u8]) -> (usize, &[u8]) {
    let field = |at: usize| usize::from(u16::from_le_bytes([page[at], page[at + 1]]));
    let slots = PAGE_BYTES.saturating_sub(2 * field(2));
    match page.get(field(4)..slots) {
        Some(free) if free.iter().all(|&byte| byte == 0) => (field(4), &page[slots..]),
        _ => (used(page), &[]),
    }
}

/// Move a list to other memory, if there is some.
fn renew<T>(list: &mut Box<[T]>, take: impl Fn(&mut T) -> T) {
    let mut new = Vec::new();
    if !list.is_empty() && new.try_reserve_exact(list.len()).is_ok() {
        new.extend(list.iter_mut().map(take));
        *list = new.into_boxed_slice();
    }
}

/// Places, and how many of them hold something. Without any, it has no memory.
struct List<T> {
    places: Box<[T]>,
    used: u16,
}

impl<T> Default for List<T> {
    fn default() -> Self {
        Self { places: Box::default(), used: 0 }
    }
}

impl<T: Default> List<T> {
    fn reserve(&mut self, count: usize) -> Result<(), Errno> {
        if self.places.is_empty() {
            let mut places = Vec::new();
            places.try_reserve_exact(count).map_err(|_| Errno::ENOMEM)?;
            places.resize_with(count, T::default);
            self.places = places.into_boxed_slice();
        }
        Ok(())
    }

    fn release(&mut self) {
        if self.used == 0 {
            self.places = Box::default();
        }
    }
}

#[derive(Default)]
pub(super) struct Kept {
    lists: Vec<List<List<Item>>>,
    /// The size of all items, and of those that went since the last
    /// [`Self::gather`].
    bytes: usize,
    freed: usize,
}

/// A program that needs more than what is left free elsewhere.
const MUCH_FREED: usize = 1024 * 1024;

fn place(page: u64) -> Option<(usize, usize, usize)> {
    let page_in = |count: usize, page: u64| (page % count as u64) as usize;
    Some((
        usize::try_from(page / (GROUPS * ITEMS) as u64).ok()?,
        page_in(GROUPS, page / ITEMS as u64),
        page_in(ITEMS, page),
    ))
}

impl Kept {
    fn at(&self, page: u64) -> Option<&Item> {
        let (list, group, item) = place(page)?;
        self.lists.get(list)?.places.get(group)?.places.get(item).filter(|item| !item.is_empty())
    }

    /// Whether [`Self::gather`] is worth it, and less work than the deletions
    /// before it were.
    pub(super) fn is_scattered(&self) -> bool {
        self.freed >= MUCH_FREED.max(self.bytes)
    }

    /// Files that were deleted leave free memory with a few other items in it.
    /// Copy these one after the other, so that the allocator puts them next to
    /// each other or into small gaps, and the rest becomes one large piece.
    /// Nobody has the address of an item: what is read is copied out, and what
    /// is written is copied in, while the kernel lock is held.
    pub(super) fn gather(&mut self) {
        self.freed = 0;
        for groups in &mut self.lists {
            for items in &mut groups.places {
                for item in &mut items.places {
                    renew(&mut item.0, |byte| *byte);
                }
                renew(&mut items.places, |item| Item(core::mem::take(&mut item.0)));
            }
        }
    }

    /// The item that `page` is in, and its first page.
    #[inline]
    fn item(&self, page: u64) -> Result<(u64, &Item), Errno> {
        for back in 0..BLOCK_PAGES.min(page + 1) {
            if let Some(item) = self.at(page - back) {
                let is_inside = back < (item.length() / PAGE_BYTES) as u64;
                return if is_inside { Ok((page - back, item)) } else { Err(Errno::EIO) };
            }
        }
        Err(Errno::EIO)
    }

    /// Each item that `length` bytes at `at` touch: its first page, the part of
    /// it, and the part of the bytes.
    fn each(
        &mut self,
        at: u64,
        length: usize,
        mut visit: impl FnMut(&mut Item, usize, Range<usize>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let mut done = 0;
        while done < length {
            let (start, _) = self.item((at + done as u64) / PAGE_BYTES as u64)?;
            let within = (at + done as u64 - start * PAGE_BYTES as u64) as usize;
            let (list, group, item) = place(start).ok_or(Errno::EIO)?;
            let item = &mut self.lists[list].places[group].places[item];
            let count = (item.length() - within).min(length - done);
            visit(item, within, done..done + count)?;
            done += count;
        }
        Ok(())
    }

    pub(super) fn read(&self, at: u64, dst: &mut [u8]) -> Result<(), Errno> {
        let mut done = 0;
        while done < dst.len() {
            let (start, item) = self.item((at + done as u64) / PAGE_BYTES as u64)?;
            let within = (at + done as u64 - start * PAGE_BYTES as u64) as usize;
            let count = (item.length() - within).min(dst.len() - done);
            item.read(within, &mut dst[done..done + count]);
            done += count;
        }
        Ok(())
    }

    /// The two parts of the index page at `at`.
    pub(super) fn page_parts(&self, at: u64) -> Option<(&[u8], &[u8])> {
        let item = self.at(at / PAGE_BYTES as u64).filter(|item| item.header() & BLOCK == 0)?;
        Some(item.0[HEADER..].split_at(item.front()))
    }

    /// Get the memory for the bytes that need some.
    fn reserve_in_each(&mut self, at: u64, length: usize, needs: impl Fn(usize) -> bool) -> Result<(), Errno> {
        let mut added = 0;
        let result = self.each(at, length, |item, within, part| {
            let before = item.0.len();
            let first = part.start;
            let end = part.rev().find(|&byte| needs(byte)).map_or(0, |last| within + last - first + 1);
            item.reserve(0..end)?;
            added += item.0.len() - before;
            Ok(())
        });
        self.bytes += added;
        result
    }

    /// Get the memory to write `length` bytes over what is at `at`, so that the
    /// write cannot fail.
    pub(super) fn reserve(&mut self, at: u64, length: usize) -> Result<(), Errno> {
        self.reserve_in_each(at, length, |_| true)
    }

    /// Write over what is there. A refused write changes nothing.
    pub(super) fn overwrite(&mut self, at: u64, src: &[u8]) -> Result<(), Errno> {
        self.reserve_in_each(at, src.len(), |byte| src[byte] != 0)?;
        self.each(at, src.len(), |item, within, part| {
            item.write(within, &src[part]);
            Ok(())
        })
    }

    /// Add file blocks when `src` has whole ones, or else index pages. A refused
    /// write changes nothing.
    pub(super) fn append(&mut self, at: u64, src: &[u8]) -> Result<(), Errno> {
        let length = if src.len() % BLOCK_BYTES == 0 { BLOCK_BYTES } else { PAGE_BYTES };
        if at % PAGE_BYTES as u64 != 0 || src.len() % length != 0 {
            return Err(Errno::EIO);
        }
        for (index, bytes) in src.chunks_exact(length).enumerate() {
            let page = (at + (index * length) as u64) / PAGE_BYTES as u64;
            if let Err(error) = self.add(page, bytes) {
                self.discard(at, src.len());
                return Err(error);
            }
        }
        Ok(())
    }

    fn add(&mut self, page: u64, bytes: &[u8]) -> Result<(), Errno> {
        let new = Item::new(bytes)?;
        let (list, group, item) = place(page).ok_or(Errno::ENOMEM)?;
        if list >= self.lists.len() {
            self.lists.try_reserve(list + 1 - self.lists.len()).map_err(|_| Errno::ENOMEM)?;
            self.lists.resize_with(list + 1, List::default);
        }
        let groups = &mut self.lists[list];
        groups.reserve(GROUPS)?;
        let items = &mut groups.places[group];
        let was_empty = items.used == 0;
        if let Err(error) = items.reserve(ITEMS) {
            groups.release();
            return Err(error);
        }
        self.bytes += new.0.len();
        items.places[item] = new;
        items.used += 1;
        groups.used += u16::from(was_empty);
        Ok(())
    }

    /// Give back the memory of the items that start in these bytes.
    pub(super) fn discard(&mut self, at: u64, length: usize) {
        let first = at / PAGE_BYTES as u64;
        for page in first..first + (length / PAGE_BYTES) as u64 {
            if self.at(page).is_none() {
                continue;
            }
            let Some((list, group, item)) = place(page) else { return };
            let groups = &mut self.lists[list];
            let items = &mut groups.places[group];
            let gone = core::mem::take(&mut items.places[item]).0.len();
            self.bytes = self.bytes.saturating_sub(gone);
            self.freed += gone;
            items.used -= 1;
            if items.used == 0 {
                items.release();
                groups.used -= 1;
                groups.release();
            }
        }
    }

    #[cfg(test)]
    pub(super) fn bytes_in_memory(&self) -> usize {
        let mut bytes = self.lists.len() * size_of::<List<List<Item>>>();
        for groups in &self.lists {
            bytes += groups.places.len() * size_of::<List<Item>>();
            for items in &groups.places {
                bytes += items.places.len() * size_of::<Item>();
                bytes += items.places.iter().map(|item| item.0.len()).sum::<usize>();
            }
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem_tree::PageBuilder;

    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % limit as u64) as usize
        }

        /// A block of a file, or an index page.
        fn item(&mut self) -> Vec<u8> {
            if self.below(2) == 0 {
                let mut page = PageBuilder::new(0);
                for key in 0..self.below(20) {
                    page.push_bytes(&[key as u8 + 1; 20], &[key as u8; 30]);
                }
                page.finish();
                return page.bytes.to_vec();
            }
            let mut block = alloc::vec![0; BLOCK_BYTES];
            let (from, to) = (self.below(BLOCK_BYTES), self.below(BLOCK_BYTES));
            if from < to {
                block[from..to].fill(self.below(256) as u8);
            }
            block
        }
    }

    #[test]
    fn what_is_kept_agrees_with_a_plain_buffer() {
        let mut random = Random(7);
        for _ in 0..50 {
            let (mut kept, mut plain) = (Kept::default(), Vec::new());
            for _ in 0..200 {
                let item = random.item();
                kept.append(plain.len() as u64, &item).unwrap();
                plain.extend_from_slice(&item);
                let at = random.below(plain.len());
                let mut change = alloc::vec![random.below(3) as u8; 1 + random.below(300)];
                change.truncate(plain.len() - at);
                if random.below(2) == 0 {
                    kept.reserve(at as u64, change.len()).unwrap();
                }
                kept.overwrite(at as u64, &change).unwrap();
                plain[at..at + change.len()].copy_from_slice(&change);
                let from = random.below(plain.len());
                let mut read = alloc::vec![9; 1 + random.below((plain.len() - from).min(9000))];
                kept.read(from as u64, &mut read).unwrap();
                assert!(read == plain[from..from + read.len()]);
            }
            let mut read = alloc::vec![9; plain.len()];
            kept.read(0, &mut read).unwrap();
            assert!(read == plain);
            kept.discard(0, plain.len());
            assert_eq!(kept.read(0, &mut read[..1]), Err(Errno::EIO));
            assert!(kept.bytes_in_memory() <= size_of::<List<List<Item>>>());
        }
    }

    #[test]
    fn an_item_takes_little_more_memory_than_its_contents() {
        let mut block = [0; BLOCK_BYTES];
        assert_eq!(Item::new(&block).unwrap().0.len(), HEADER);
        block[..100].fill(1);
        assert_eq!(Item::new(&block).unwrap().0.len(), HEADER + 104);
        let mut page = PageBuilder::new(0);
        page.push_bytes(&[1; 20], &[2; 30]);
        page.finish();
        // A header, a record, and a slot.
        assert_eq!(Item::new(&page.bytes).unwrap().0.len(), HEADER + 8 + 4 + 50 + 2);
    }
}
