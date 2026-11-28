//! Emitted names (see the module documentation of [`super`]).
//!
//! WebGL refuses identifiers longer than 1024 characters (WebGL 2.0,
//! "Maximum GLSL Token Size"). Uniform paths have the same limit, which
//! renaming cannot meet for deep structures (see the boundaries in
//! [`super`]). A name whose emitted
//! form would pass it is replaced by `_l<n>` (`_ls<n>` for a structure),
//! where `n` is its position among the long spellings of both shaders in
//! sorted order: the same spelling gets the same name in both stages, as
//! uniforms, varyings and their structures need, and no two spellings
//! share one.

use alloc::collections::BTreeMap;
use alloc::string::String;
use core::fmt::Write;

use crate::symbol::Symbols;

/// The longest identifier WebGL 2 accepts.
pub(crate) const MAX_IDENTIFIER: usize = 1024;

/// The longest prefix a renamed name takes (`_gs`).
const MAX_PREFIX: usize = 3;

/// The program's spellings too long to keep under a prefix.
pub(crate) struct LongNames {
    index: BTreeMap<String, usize>,
}

impl LongNames {
    pub(crate) fn new(tables: &[&Symbols]) -> Self {
        let mut index: BTreeMap<String, usize> = BTreeMap::new();
        for s in tables.iter().flat_map(|t| t.spellings()) {
            if s.len() + MAX_PREFIX > MAX_IDENTIFIER {
                index.insert(String::from(s), 0);
            }
        }
        // Number them in sorted order.
        for (i, n) in index.values_mut().enumerate() {
            *n = i;
        }
        LongNames { index }
    }

    fn push(&self, out: &mut String, prefix: &str, long_prefix: &str, name: &str) {
        match self.index.get(name) {
            Some(i) => {
                let _ = write!(out, "{long_prefix}{i}");
            }
            None => {
                out.push_str(prefix);
                out.push_str(name);
            }
        }
    }

    /// A user variable, function or structure field.
    pub(crate) fn user(&self, out: &mut String, name: &str) {
        self.push(out, "_k", "_l", name);
    }

    /// A user structure declared at global scope.
    pub(crate) fn structure(&self, out: &mut String, name: &str) {
        self.push(out, "_gs", "_ls", name);
    }
}
