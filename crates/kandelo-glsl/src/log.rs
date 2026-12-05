//! Compiler diagnostics and the info log built from them.
//!
//! Every diagnostic carries the source position it is about. The info log
//! (`glGetShaderInfoLog`) prints one line per diagnostic, in the order they
//! were reported, as `ERROR: <source string>:<line>: <message>` or
//! `WARNING: <source string>:<line>: <message>` (plan: "Diagnostics").
//! GLSL ES 1.00.17 §3.2 requires a message to name both the source string
//! and the line within it.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{self, Write};

use crate::source::SourceLoc;

/// At most this many errors, and separately this many warnings, are kept.
/// A hostile source (a megabyte of invalid characters, say) would
/// otherwise grow the log without bound. Once the errors reach the cap
/// the compiler stops (see [`Diagnostics::full`]); warnings past their cap
/// are counted, not stored, and never stop compilation, so a shader with
/// many warnings still compiles in full. The log ends with one note per
/// kind for the ones it dropped.
pub const MAX_DIAGNOSTICS: usize = 100;

/// At most this many bytes of a token's spelling are quoted in a
/// diagnostic, so a hostile 1 MiB identifier cannot inflate the log.
pub const MAX_QUOTED_BYTES: usize = 64;

/// Displays `text` cut to [`MAX_QUOTED_BYTES`] (at a character boundary),
/// with `...` when it was cut. Messages quote token text through this.
pub struct Quoted<'a>(pub &'a str);

impl fmt::Display for Quoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.len() <= MAX_QUOTED_BYTES {
            return f.write_str(self.0);
        }
        let mut end = MAX_QUOTED_BYTES;
        while !self.0.is_char_boundary(end) {
            end -= 1;
        }
        f.write_str(&self.0[..end])?;
        f.write_str("...")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub loc: SourceLoc,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Default)]
struct Dropped {
    count: usize,
    first: Option<SourceLoc>,
}

/// Ordered errors and warnings for one compilation.
#[derive(Clone, Debug, Default)]
pub struct Diagnostics {
    items: Vec<Diagnostic>,
    errors: usize,
    warnings: usize,
    dropped_errors: Dropped,
    dropped_warnings: Dropped,
}

impl Diagnostics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn error(&mut self, loc: SourceLoc, message: impl Into<String>) {
        self.errors += 1;
        if self.errors <= MAX_DIAGNOSTICS {
            self.push(Severity::Error, loc, message.into());
        } else {
            self.dropped_errors.count += 1;
            self.dropped_errors.first.get_or_insert(loc);
        }
    }

    pub fn warning(&mut self, loc: SourceLoc, message: impl Into<String>) {
        self.warnings += 1;
        if self.warnings <= MAX_DIAGNOSTICS {
            self.push(Severity::Warning, loc, message.into());
        } else {
            self.dropped_warnings.count += 1;
            self.dropped_warnings.first.get_or_insert(loc);
        }
    }

    fn push(&mut self, severity: Severity, loc: SourceLoc, message: String) {
        self.items.push(Diagnostic {
            severity,
            loc,
            message,
        });
    }

    pub fn has_errors(&self) -> bool {
        self.errors > 0
    }

    /// Errors reported so far, including any past the cap.
    pub fn error_count(&self) -> usize {
        self.errors
    }

    /// True once the errors reach the cap. The compiler stops at that
    /// point: the shader has already failed. Warnings never make it true.
    pub fn full(&self) -> bool {
        self.errors >= MAX_DIAGNOSTICS
    }

    pub fn iter(&self) -> impl Iterator<Item = &Diagnostic> {
        self.items.iter()
    }

    /// The info log: one line per diagnostic, each ending in a new-line.
    pub fn log(&self) -> String {
        let mut out = String::new();
        for d in &self.items {
            let tag = match d.severity {
                Severity::Error => "ERROR",
                Severity::Warning => "WARNING",
            };
            let _ = writeln!(out, "{tag}: {}:{}: {}", d.loc.string, d.loc.line, d.message);
        }
        for (tag, kind, dropped) in [
            ("ERROR", "errors", self.dropped_errors),
            ("WARNING", "warnings", self.dropped_warnings),
        ] {
            if let Some(loc) = dropped.first {
                out.push_str(&format!(
                    "{tag}: {}:{}: {} more {kind} were not recorded\n",
                    loc.string, loc.line, dropped.count
                ));
            }
        }
        out
    }
}
