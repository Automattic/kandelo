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
}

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
        let mut symbols = Symbols {
            text: String::new(),
            ends: Vec::new(),
            slots: vec![0; 512],
        };
        for p in Punct::ALL {
            let s = symbols.intern(p.as_str());
            debug_assert_eq!(s, Symbol::of_punct(*p));
        }
        let s = symbols.intern("\n");
        debug_assert_eq!(s, NEWLINE);
        let words = crate::lex::KEYWORDS
            .iter()
            .map(|(k, _)| *k)
            .chain(crate::lex::RESERVED.iter().copied());
        for (i, word) in words.enumerate() {
            let s = symbols.intern(word);
            debug_assert_eq!(s.0, KEYWORD_BASE + i as u32);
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

    /// The symbol of `s`, if it has been interned.
    pub fn lookup(&self, s: &str) -> Option<Symbol> {
        let mask = self.slots.len() - 1;
        let mut i = hash(s) as usize & mask;
        loop {
            match self.slots[i] {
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
        let mut i = hash(self.get(sym)) as usize & mask;
        while self.slots[i] != 0 {
            i = (i + 1) & mask;
        }
        self.slots[i] = sym.0 + 1;
    }

    fn grow(&mut self) {
        self.slots = vec![0; self.slots.len() * 2];
        for i in 0..self.ends.len() {
            self.place(Symbol(i as u32));
        }
    }

    /// Heap bytes held, for the memory bound tests.
    pub fn heap_bytes(&self) -> usize {
        self.text.capacity() + (self.ends.capacity() + self.slots.capacity()) * 4
    }
}

impl core::ops::Index<Symbol> for Symbols {
    type Output = str;

    fn index(&self, s: Symbol) -> &str {
        self.get(s)
    }
}
