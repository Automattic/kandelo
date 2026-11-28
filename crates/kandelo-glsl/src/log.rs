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
use core::fmt::Write;

use crate::source::SourceLoc;

/// At most this many diagnostics are kept. A hostile source (a megabyte
/// of invalid characters, say) would otherwise grow the log without bound;
/// once the cap is reached the compiler stops (see [`Diagnostics::full`]),
/// and the log says the rest were dropped.
pub const MAX_DIAGNOSTICS: usize = 100;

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

/// Ordered errors and warnings for one compilation.
#[derive(Clone, Debug, Default)]
pub struct Diagnostics {
    items: Vec<Diagnostic>,
    errors: usize,
    dropped: usize,
    first_dropped: Option<SourceLoc>,
}

impl Diagnostics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn error(&mut self, loc: SourceLoc, message: impl Into<String>) {
        self.errors += 1;
        self.push(Severity::Error, loc, message.into());
    }

    pub fn warning(&mut self, loc: SourceLoc, message: impl Into<String>) {
        self.push(Severity::Warning, loc, message.into());
    }

    fn push(&mut self, severity: Severity, loc: SourceLoc, message: String) {
        if self.items.len() < MAX_DIAGNOSTICS {
            self.items.push(Diagnostic {
                severity,
                loc,
                message,
            });
        } else {
            self.dropped += 1;
            self.first_dropped.get_or_insert(loc);
        }
    }

    pub fn has_errors(&self) -> bool {
        self.errors > 0
    }

    /// Errors reported so far, including any past the cap.
    pub fn error_count(&self) -> usize {
        self.errors
    }

    /// True once the cap is reached. The compiler stops at that point: the
    /// shader has already failed and nothing more will be recorded.
    pub fn full(&self) -> bool {
        self.items.len() >= MAX_DIAGNOSTICS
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
        if let Some(loc) = self.first_dropped {
            out.push_str(&format!(
                "ERROR: {}:{}: {} more diagnostics were not recorded\n",
                loc.string, loc.line, self.dropped
            ));
        }
        out
    }
}
