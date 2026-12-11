//! Source positions and the reader over a shader's source strings.
//!
//! GLSL ES 1.00.17 §3.2: a compilation unit is the concatenation of its
//! source strings, with nothing inserted between them, so a token may
//! begin in one string and end in the next. Diagnostics and `__LINE__` /
//! `__FILE__` still count per string: strings are numbered from 0, and a
//! line number is one more than the new-lines processed so far in the
//! current string. `#line` shifts both numberings (§3.4); the reader keeps
//! the offsets it sets.
//!
//! GLSL ES 3.00 adds line continuation (3.00.6 §3.1): a `\` immediately
//! followed by a new-line is removed with the new-line before anything
//! else reads the text, so a continued line joins comments, directives
//! and tokens alike. The lines still count, so diagnostics name the
//! physical line.

/// A position as diagnostics and the predefined macros report it: the
/// source-string number and the line within that string, both after any
/// `#line` directive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceLoc {
    pub string: u32,
    pub line: u32,
}

/// Reads the concatenated source strings one character at a time.
///
/// It tracks the physical position (string index, line within the string)
/// and the offsets `#line` applies to it.
pub(crate) struct SourceReader<'a> {
    sources: &'a [&'a str],
    /// The string holding the next character, and its byte offset there.
    /// Always at a character, except at the end of input.
    index: usize,
    offset: usize,
    physical_line: u32,
    /// `#line L` sets this so the line after the directive is `L`.
    line_offset: i64,
    /// `#line L S` sets this so the current string is numbered `S`, and the
    /// strings after it `S + 1`, `S + 2`, ... (§3.4).
    string_offset: i64,
    /// `\` + new-line is removed (GLSL ES 3.00).
    continuation: bool,
}

/// Whether `c` starts a new-line.
fn is_newline(c: char) -> bool {
    c == '\n' || c == '\r'
}

impl<'a> SourceReader<'a> {
    pub(crate) fn new(sources: &'a [&'a str]) -> Self {
        let mut reader = Self {
            sources,
            index: 0,
            offset: 0,
            physical_line: 1,
            line_offset: 0,
            string_offset: 0,
            continuation: false,
        };
        reader.skip_exhausted_strings();
        reader
    }

    /// Moves past empty and finished strings. Entering a string starts its
    /// line count at 1 and drops the line offset of a `#line` in the
    /// previous string; the string offset carries on (sequential numbering).
    fn skip_exhausted_strings(&mut self) {
        while self.index < self.sources.len() && self.offset >= self.sources[self.index].len() {
            if self.index + 1 == self.sources.len() {
                // Stay on the last string so the end of input reports it.
                return;
            }
            self.index += 1;
            self.offset = 0;
            self.physical_line = 1;
            self.line_offset = 0;
        }
    }

    /// Removes line continuations from now on: the rest of a GLSL ES 3.00
    /// unit, after its `#version` line.
    pub(crate) fn enable_line_continuation(&mut self) {
        self.continuation = true;
        self.skip_continuations();
    }

    /// The characters from the next one on, across strings, without
    /// removing continuations.
    fn raw_chars(&self) -> impl Iterator<Item = char> + '_ {
        let first = self.sources.get(self.index).map_or("", |s| &s[self.offset..]);
        first
            .chars()
            .chain(self.sources.iter().skip(self.index + 1).flat_map(|s| s.chars()))
    }

    /// The character `ahead` characters past the next one, possibly in a
    /// later string.
    pub(crate) fn peek_at(&self, ahead: usize) -> Option<char> {
        let mut chars = self.raw_chars().peekable();
        let mut remaining = ahead;
        while let Some(c) = chars.next() {
            if self.continuation && c == '\\' && chars.peek().copied().is_some_and(is_newline) {
                // Drop the new-line, both characters of a CR LF or LF CR
                // pair included.
                let nl = chars.next().unwrap_or('\n');
                if chars.peek().is_some_and(|&d| is_newline(d) && d != nl) {
                    chars.next();
                }
                continue;
            }
            if remaining == 0 {
                return Some(c);
            }
            remaining -= 1;
        }
        None
    }

    /// The character `ahead` past the next one, continuations kept.
    fn peek_raw_at(&self, ahead: usize) -> Option<char> {
        self.raw_chars().nth(ahead)
    }

    /// Moves past continuations at the current position.
    fn skip_continuations(&mut self) {
        while self.continuation
            && self.peek_raw_at(0) == Some('\\')
            && self.peek_raw_at(1).is_some_and(is_newline)
        {
            self.offset += 1;
            self.skip_exhausted_strings();
            self.bump_newline();
        }
    }

    pub(crate) fn peek(&self) -> Option<char> {
        self.peek_at(0)
    }

    /// Whether the character after the next one is in the same string.
    fn next_two_in_one_string(&self) -> bool {
        let Some(s) = self.sources.get(self.index) else {
            return false;
        };
        let mut chars = s[self.offset..].chars();
        chars.next().is_some() && chars.next().is_some()
    }

    pub(crate) fn bump(&mut self) -> Option<char> {
        let c = self.sources.get(self.index)?[self.offset..]
            .chars()
            .next()?;
        self.offset += c.len_utf8();
        if is_newline(c) {
            self.physical_line += 1;
        }
        self.skip_exhausted_strings();
        self.skip_continuations();
        Some(c)
    }

    /// Consumes a new-line: CR, LF, or CR and LF together in either order,
    /// which count as one line termination (§3.1).
    pub(crate) fn bump_newline(&mut self) {
        let pair = matches!(
            (self.peek_raw_at(0), self.peek_raw_at(1)),
            (Some('\r'), Some('\n')) | (Some('\n'), Some('\r'))
        ) && self.next_two_in_one_string();
        if pair {
            // Skip the first character without counting a line; the second
            // counts it.
            self.offset += 1;
        }
        self.bump();
    }

    pub(crate) fn loc(&self) -> SourceLoc {
        let line = i64::from(self.physical_line) + self.line_offset;
        let string = self.index as i64 + self.string_offset;
        SourceLoc {
            string: clamp_u32(string),
            line: clamp_u32(line),
        }
    }

    /// Applies `#line line [string]`, taking effect from the next character
    /// (the start of the line after the directive's new-line).
    pub(crate) fn set_line(&mut self, line: u32, string: Option<u32>) {
        self.line_offset = i64::from(line) - i64::from(self.physical_line);
        if let Some(string) = string {
            self.string_offset = i64::from(string) - self.index as i64;
        }
    }
}

fn clamp_u32(v: i64) -> u32 {
    v.clamp(0, i64::from(u32::MAX)) as u32
}
