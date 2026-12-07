//! Interned token spellings.
//!
//! A token does not own its text: it holds a [`Symbol`], an index into
//! the compilation unit's [`Symbols`], where every distinct spelling is
//! stored once. A token is then a small `Copy` value with no heap
//! allocation of its own, so the tokens of a 1 MiB hostile shader take a
//! fixed number of bytes each, and copying a token during macro
//! replacement copies no text however long its spelling is (plan ruling
//! E6).
//!
//! [`Symbols::new`] interns the punctuators and the keywords first, at
//! fixed indices: the symbol of [`Punct`] `p` is `p as u32`, and the
//! lexer (`crate::lex`) recognizes a keyword by its symbol's index alone.
//!
//! The table is open addressing over a fixed, public hash, so hostile
//! source could choose identifiers that collide (FNV-1a's low bits depend
//! only on the low bits of its state, which makes such sets cheap to
//! find). A probe therefore stops after [`MAX_PROBE`] slots, and a
//! spelling that finds no free slot within them goes to an ordered
//! overflow map. Each lookup costs at most `MAX_PROBE` comparisons plus a
//! logarithmic search, whatever the input (Task 2 review).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::pp::token::Punct;

/// An interned spelling. Compare symbols to compare spellings; read the
/// text with [`Symbols::get`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Symbol(u32);

impl Symbol {
    pub fn index(self) -> usize {
        self.0 as usize
    }

    pub(crate) const fn of_punct(p: Punct) -> Symbol {
        Symbol(p as u32)
    }
}

/// The spelling of a new-line token (preprocessing only).
pub(crate) const NEWLINE: Symbol = Symbol(Punct::COUNT as u32);
/// The first keyword's symbol: keyword `k` of `crate::lex::KEYWORDS` is
/// `KEYWORD_BASE + k`, and the reserved words of `crate::lex::RESERVED`
/// follow them.
pub(crate) const KEYWORD_BASE: u32 = Punct::COUNT as u32 + 1;

/// The spellings of one compilation unit.
#[derive(Clone, Debug)]
pub struct Symbols {
    /// Every spelling, concatenated.
    text: String,
    /// The end offset in `text` of each symbol's spelling; it starts where
    /// the previous one ends.
    ends: Vec<u32>,
    /// An open-addressing hash table of symbol index + 1 (0 is empty). Its
    /// length is a power of two, at least twice the symbol count.
    slots: Vec<u32>,
    /// The spellings whose first [`MAX_PROBE`] slots were all taken.
    overflow: BTreeMap<Box<str>, Symbol>,
    hash: fn(&str) -> u32,
}

/// The most slots a lookup probes before it consults the overflow map.
pub(crate) const MAX_PROBE: usize = 32;

impl Default for Symbols {
    fn default() -> Self {
        Self::new()
    }
}

/// FNV-1a.
fn hash(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

impl Symbols {
    pub fn new() -> Self {
        Self::with_hash(hash)
    }

    /// A table over `hash`; tests use a colliding one.
    pub(crate) fn with_hash(hash: fn(&str) -> u32) -> Self {
        let mut symbols = Symbols {
            text: String::new(),
            ends: Vec::new(),
            slots: vec![0; 512],
            overflow: BTreeMap::new(),
            hash,
        };
        // `Punct::ALL` is checked at compile time to list every
        // punctuator at its own index (pp/token.rs).
        for p in Punct::ALL {
            let s = symbols.intern(p.as_str());
            assert_eq!(s, Symbol::of_punct(*p));
        }
        let s = symbols.intern("\n");
        assert_eq!(s, NEWLINE);
        let words = crate::lex::KEYWORDS
            .iter()
            .map(|(k, _)| *k)
            .chain(crate::lex::RESERVED.iter().copied());
        for (i, word) in words.enumerate() {
            let s = symbols.intern(word);
            assert_eq!(s.0, KEYWORD_BASE + i as u32);
        }
        symbols
    }

    /// The number of distinct spellings.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    pub fn get(&self, s: Symbol) -> &str {
        let end = self.ends[s.index()] as usize;
        let start = match s.index() {
            0 => 0,
            i => self.ends[i - 1] as usize,
        };
        &self.text[start..end]
    }

    /// Every spelling, in symbol order.
    pub fn spellings(&self) -> impl Iterator<Item = &str> {
        (0..self.len()).map(|i| self.get(Symbol(i as u32)))
    }

    /// The symbol of `s`, if it has been interned.
    pub fn lookup(&self, s: &str) -> Option<Symbol> {
        let mask = self.slots.len() - 1;
        let mut i = (self.hash)(s) as usize & mask;
        for _ in 0..MAX_PROBE {
            match self.slots[i] {
                // Slots are never emptied, so a spelling placed later
                // than this slot's emptiness would have taken it.
                0 => return None,
                id => {
                    let sym = Symbol(id - 1);
                    if self.get(sym) == s {
                        return Some(sym);
                    }
                }
            }
            i = (i + 1) & mask;
        }
        self.overflow.get(s).copied()
    }

    pub fn intern(&mut self, s: &str) -> Symbol {
        if let Some(sym) = self.lookup(s) {
            return sym;
        }
        if (self.ends.len() + 1) * 2 > self.slots.len() {
            self.grow();
        }
        let sym = Symbol(self.ends.len() as u32);
        self.text.push_str(s);
        self.ends.push(self.text.len() as u32);
        self.place(sym);
        sym
    }

    fn place(&mut self, sym: Symbol) {
        let mask = self.slots.len() - 1;
        let mut i = (self.hash)(self.get(sym)) as usize & mask;
        for _ in 0..MAX_PROBE {
            if self.slots[i] == 0 {
                self.slots[i] = sym.0 + 1;
                return;
            }
            i = (i + 1) & mask;
        }
        let text: Box<str> = self.get(sym).into();
        self.overflow.insert(text, sym);
    }

    fn grow(&mut self) {
        self.slots = vec![0; self.slots.len() * 2];
        self.overflow.clear();
        for i in 0..self.ends.len() {
            self.place(Symbol(i as u32));
        }
    }

    /// Heap bytes held, for the memory bound tests.
    pub fn heap_bytes(&self) -> usize {
        let overflow: usize = self.overflow.keys().map(|k| k.len() + 48).sum();
        self.text.capacity() + (self.ends.capacity() + self.slots.capacity()) * 4 + overflow
    }
}

impl core::ops::Index<Symbol> for Symbols {
    type Output = str;

    fn index(&self, s: Symbol) -> &str {
        self.get(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    /// Task 2 review: interning stays fast when every spelling collides.
    #[test]
    fn colliding_spellings_intern_in_bounded_time() {
        let mut symbols = Symbols::with_hash(|_| 7);
        let n = 100_000;
        let start = std::time::Instant::now();
        let ids: Vec<Symbol> = (0..n).map(|i| symbols.intern(&format!("v{i}"))).collect();
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(symbols.lookup(&format!("v{i}")), Some(*id));
            assert_eq!(&symbols[*id], format!("v{i}"));
        }
        assert_eq!(symbols.lookup("absent"), None);
        assert_eq!(symbols.intern("v5"), ids[5]);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }

    #[test]
    fn interning_round_trips() {
        let mut symbols = Symbols::new();
        let a = symbols.intern("alpha");
        let b = symbols.intern("beta");
        assert_ne!(a, b);
        assert_eq!(symbols.intern("alpha"), a);
        assert_eq!(&symbols[b], "beta");
        assert_eq!(
            symbols.lookup("float").map(|s| s.0),
            Some(KEYWORD_BASE + 14)
        );
    }
}
