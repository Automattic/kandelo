//! Which pages of each table the program changed since it started.
//!
//! A child builds its tables again from the program, so only changed pages
//! need a record. The list lives as long as the program: a child marks what it
//! restores, and its own children need that too.

use crate::list::List;
use crate::{Error, ensure, fault};

/// Tables with changes, or that several modules share.
pub const TABLES: usize = 288;
/// Runs of changed pages in all tables. When there is no room for one more,
/// the two nearest runs of a table become one: some unchanged pages are saved,
/// and none that changed is missed.
pub const RANGES: usize = 320;

/// A table as one module names it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Table {
    module: u32,
    owner: u32,
    /// Another module's name for the same table, which has its pages; or this.
    same: u16,
    /// Whether this module's records hold the table's contents.
    saves: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Range {
    table: u16,
    start: u32,
    end: u32,
}

pub struct Tables {
    tables: List<Table, TABLES>,
    /// Sorted, and apart from each other within a table.
    ranges: List<Range, RANGES>,
}

impl Tables {
    pub const fn new() -> Self {
        Self {
            tables: List::new(Table { module: 0, owner: 0, same: 0, saves: false }),
            ranges: List::new(Range { table: 0, start: 0, end: 0 }),
        }
    }

    fn find(&self, module: u32, owner: u32) -> Option<usize> {
        self.tables.iter().position(|table| (table.module, table.owner) == (module, owner))
    }

    fn add(&mut self, module: u32, owner: u32) -> Result<usize, Error> {
        if let Some(at) = self.find(module, owner) {
            return Ok(at);
        }
        ensure(owner != 0, "a table has no owner", module.into(), 0)?;
        let at = self.tables.len();
        let table = Table { module, owner, same: at as u16, saves: true };
        ensure(self.tables.insert(at, table), "the program has too many tables", TABLES as u64, 0)?;
        Ok(at)
    }

    /// The entry with the pages of table `at`.
    fn root(&self, mut at: usize) -> u16 {
        while usize::from(self.tables[at].same) != at {
            at = self.tables[at].same.into();
        }
        at as u16
    }

    pub fn mark(&mut self, module: u32, owner: u32, first: u64, count: u64) -> Result<(), Error> {
        if count == 0 {
            return Ok(());
        }
        let last = first.checked_add(count).and_then(|end| u32::try_from(end).ok());
        let end = last.ok_or(fault("a changed page is beyond every table", first, count))?;
        let table = self.add(module, owner)?;
        let table = self.root(table);
        self.insert(Range { table, start: first as u32, end });
        Ok(())
    }

    fn insert(&mut self, mut range: Range) {
        let before = |other: &Range| (other.table, other.end) < (range.table, range.start);
        let at = self.ranges.iter().take_while(|&other| before(other)).count();
        while let Some(&next) = self.ranges.get(at)
            && next.table == range.table
            && next.start <= range.end
        {
            range.start = range.start.min(next.start);
            range.end = range.end.max(next.end);
            self.ranges.remove(at);
        }
        if self.ranges.is_full() {
            self.join(range, at);
        } else {
            let _has_room = self.ranges.insert(at, range);
        }
    }

    /// Make room by joining two runs, of which `range`, which belongs at `at`,
    /// may be one.
    fn join(&mut self, range: Range, at: usize) {
        let gap = |left: &Range, right: &Range| {
            (left.table == right.table).then(|| right.start - left.end)
        };
        let left = at.checked_sub(1).and_then(|left| gap(&self.ranges[left], &range));
        let right = self.ranges.get(at).and_then(|right| gap(&range, right));
        let pairs = self.ranges.windows(2).enumerate();
        let inner = pairs.filter_map(|(at, pair)| Some((gap(&pair[0], &pair[1])?, at))).min();
        match (left.into_iter().chain(right).min(), inner) {
            (Some(own), inner) if inner.is_none_or(|(gap, _)| own <= gap) => {
                if left == Some(own) {
                    self.ranges[at - 1].end = range.end;
                } else {
                    self.ranges[at].start = range.start;
                }
            }
            (_, Some((_, pair))) => {
                self.ranges[pair].end = self.ranges[pair + 1].end;
                self.ranges.remove(pair + 1);
                self.insert(range);
            }
            // There are more ranges than tables, so two are of one table.
            (_, None) => const { assert!(RANGES > TABLES) },
        }
    }

    fn of(&self, module: u32, owner: u32) -> impl Iterator<Item = &Range> {
        let table = self.find(module, owner).map(|at| self.root(at));
        self.ranges.iter().filter(move |range| Some(range.table) == table)
    }

    /// How many pages of a table are changed.
    pub fn count(&self, module: u32, owner: u32) -> u32 {
        self.of(module, owner).map(|range| range.end - range.start).sum()
    }

    /// The changed page of a table at `ordinal`, in ascending order.
    pub fn page(&self, module: u32, owner: u32, ordinal: u32) -> Result<u64, Error> {
        let mut left = ordinal;
        for range in self.of(module, owner) {
            if left < range.end - range.start {
                return Ok((range.start + left).into());
            }
            left -= range.end - range.start;
        }
        Err(fault("a table has fewer changed pages", owner.into(), ordinal.into()))
    }

    /// Whether this module saves the table for all that share it.
    pub fn saves(&self, module: u32, owner: u32) -> bool {
        self.find(module, owner).is_none_or(|at| self.tables[at].saves)
    }

    pub fn set_saves(&mut self, module: u32, owner: u32, saves: bool) -> Result<(), Error> {
        let at = self.add(module, owner)?;
        self.tables[at].saves = saves;
        Ok(())
    }

    /// Two modules' names for one table: `source` saves it from now on.
    pub fn share(&mut self, name: (u32, u32), source: (u32, u32)) -> Result<(), Error> {
        let (name, source) = (self.add(name.0, name.1)?, self.add(source.0, source.1)?);
        self.tables[name].saves = false;
        self.tables[source].saves = true;
        let (from, to) = (self.root(name), self.root(source));
        if from != to {
            self.tables[usize::from(from)].same = to;
            self.rename(from, to);
        }
        Ok(())
    }

    /// Give the pages of table `from` to table `to`.
    fn rename(&mut self, from: u16, to: u16) {
        while let Some(at) = self.ranges.iter().position(|range| range.table == from) {
            let range = Range { table: to, ..self.ranges[at] };
            self.ranges.remove(at);
            self.insert(range);
        }
    }

    /// Forget a module. The pages of a table that others share stay.
    pub fn remove(&mut self, module: u32) {
        while let Some(at) = self.tables.iter().position(|table| table.module == module) {
            let gone = at as u16;
            let parent = self.tables[at].same;
            let shares = (0..self.tables.len()).find(|&other| other != at && self.tables[other].same == gone);
            // Who has its pages, if it had them itself.
            let heir = if parent == gone { shares.map(|other| other as u16) } else { Some(parent) };
            for table in self.tables.iter_mut().filter(|table| table.same == gone) {
                table.same = heir.unwrap_or(gone);
            }
            match heir {
                Some(heir) => self.rename(gone, heir),
                None => while let Some(range) = self.ranges.iter().position(|range| range.table == gone) {
                    self.ranges.remove(range);
                }
            }
            // The entries after it move down by one.
            self.tables.remove(at);
            for table in self.tables.iter_mut() {
                table.same -= u16::from(table.same > gone);
            }
            for range in self.ranges.iter_mut() {
                range.table -= u16::from(range.table > gone);
            }
        }
    }
}
