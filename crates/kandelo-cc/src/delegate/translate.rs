//! Rewriting host paths back to the guest paths a guest tool would print.
//!
//! A native tool names files by the host paths it was given. Debug info and
//! `__FILE__` follow `-ffile-prefix-map`, but clang applies no prefix map to
//! preprocessor line markers, dependency files or diagnostics, so the
//! supervisor rewrites those. It replaces only a host root that starts a
//! path and ends at a path boundary, so `/w/src` never matches inside
//! `/x/w/src` or `/w/src2`.

/// Characters a delegated root may contain. Restricting roots to them keeps
/// every rewrite exact: none needs escaping in a dependency file, a line
/// marker or a prefix-map flag, and none splits a `-Wl,` list.
pub fn is_plain_path(path: &str) -> bool {
    path.starts_with('/')
        && path.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'+' | b'-' | b'@' | b'~')
        })
}

fn is_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'+' | b'-' | b'@' | b'~')
}

#[derive(Clone, Debug, Default)]
pub struct Translation {
    /// (host root, guest root), longest host root first.
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Translation {
    pub fn new(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = pairs
            .into_iter()
            .filter(|(host, guest)| host != guest)
            .map(|(h, g)| (h.into_bytes(), g.into_bytes()))
            .collect();
        pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        pairs.dedup_by(|a, b| a.0 == b.0);
        Translation { pairs }
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// The (host root, guest root) pairs, longest host root first.
    pub fn pairs(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.pairs.iter().map(|(host, guest)| {
            (String::from_utf8_lossy(host).into_owned(), String::from_utf8_lossy(guest).into_owned())
        })
    }

    /// The guest root for a host root starting at `text[at..]`, if one does
    /// and ends at a path boundary.
    fn root_at(&self, text: &[u8], at: usize) -> Option<(usize, &[u8])> {
        if at > 0 && is_path_byte(text[at - 1]) {
            return None;
        }
        self.pairs.iter().find_map(|(host, guest)| {
            let end = at + host.len();
            let rest_ok = text.get(at..end) == Some(host.as_slice())
                && text.get(end).is_none_or(|&b| b == b'/' || !is_path_byte(b));
            rest_ok.then_some((host.len(), guest.as_slice()))
        })
    }

    /// Rewrite every host root that starts a path in `text`.
    pub fn paths(&self, text: &[u8]) -> Vec<u8> {
        if self.pairs.is_empty() {
            return text.to_vec();
        }
        let mut out = Vec::with_capacity(text.len());
        let mut i = 0;
        while i < text.len() {
            if text[i] == b'/' {
                if let Some((len, guest)) = self.root_at(text, i) {
                    out.extend_from_slice(guest);
                    i += len;
                    continue;
                }
            }
            out.push(text[i]);
            i += 1;
        }
        out
    }

    /// Rewrite the file name of a preprocessor line marker (`# 12 "path"`
    /// or `#line 12 "path"`); any other line is returned unchanged.
    pub fn line_marker(&self, line: &[u8]) -> Vec<u8> {
        let Some(rest) = line.strip_prefix(b"#") else {
            return line.to_vec();
        };
        let rest = rest.strip_prefix(b"line").unwrap_or(rest);
        let Some(rest) = rest.strip_prefix(b" ") else {
            return line.to_vec();
        };
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || rest.get(digits..digits + 2) != Some(b" \"") {
            return line.to_vec();
        }
        let name_start = line.len() - rest.len() + digits + 2;
        match self.root_at(line, name_start) {
            Some((len, guest)) => {
                let mut out = line[..name_start].to_vec();
                out.extend_from_slice(guest);
                out.extend_from_slice(&line[name_start + len..]);
                out
            }
            None => line.to_vec(),
        }
    }
}

impl Translation {
    /// Rewrite the paths in clang's Make-style dependency rules (`-M`,
    /// `-MD` and their kin), then lay each rule out again as clang would
    /// have for the paths it now names.
    ///
    /// WHY: clang breaks a rule's line before a file name that would pass
    /// column 75, counting the length of each path it names. The native tool
    /// named host paths, whose lengths are not the guest's, so rewriting the
    /// paths in place would leave the breaks where the host paths put them
    /// and the file would differ from the one the guest tool writes. Text
    /// that is not a rule clang would write keeps the in-place rewrite.
    pub fn dependency_rules(&self, text: &[u8]) -> Vec<u8> {
        let rewritten = self.paths(text);
        lay_out_rules(&rewritten).unwrap_or(rewritten)
    }
}

/// clang's column limit for Make-style dependency output.
const DEPENDENCY_COLUMNS: usize = 75;

/// Lay out Make rules as clang's `DependencyFileGenerator` writes them, or
/// `None` when `text` is not a sequence of such rules.
fn lay_out_rules(text: &[u8]) -> Option<Vec<u8>> {
    if !text.ends_with(b"\n") {
        return None;
    }
    let mut out = Vec::with_capacity(text.len());
    for line in logical_lines(text) {
        let tokens = split_tokens(&line);
        let colon = tokens.iter().position(|token| token.ends_with(b":"))?;
        let (targets, files) = tokens.split_at(colon + 1);
        let mut columns = 0;
        for (index, target) in targets.iter().enumerate() {
            let target = if index == colon { &target[..target.len() - 1] } else { target };
            // Targets were quoted by whoever named them; clang counts them as
            // written.
            let n = target.len();
            if target.is_empty() {
                return None;
            }
            if columns == 0 {
                columns += n;
            } else if columns + n + 2 > DEPENDENCY_COLUMNS {
                columns = n + 2;
                out.extend_from_slice(b" \\\n  ");
            } else {
                columns += n + 1;
                out.push(b' ');
            }
            out.extend_from_slice(target);
        }
        out.push(b':');
        columns += 1;
        for file in files {
            // clang counts a file name before escaping it, and keeps room for
            // the " \\" that would end the line.
            let n = unescaped_len(file);
            if columns + (n + 1) + 2 > DEPENDENCY_COLUMNS {
                out.extend_from_slice(b" \\\n ");
                columns = 2;
            }
            out.push(b' ');
            out.extend_from_slice(file);
            columns += n + 1;
        }
        out.push(b'\n');
    }
    Some(out)
}

/// The rules in `text`, each with its continuation lines joined by a space.
fn logical_lines(text: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    let mut line = Vec::new();
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            b'\\' if text.get(i + 1) == Some(&b'\n') => {
                line.push(b' ');
                i += 2;
            }
            b'\n' => {
                lines.push(std::mem::take(&mut line));
                i += 1;
            }
            b => {
                line.push(b);
                i += 1;
            }
        }
    }
    lines
}

/// Split a rule at spaces, keeping escaped spaces (an odd run of
/// backslashes before the space) inside their file name.
fn split_tokens(line: &[u8]) -> Vec<&[u8]> {
    let mut tokens = Vec::new();
    let mut start = None;
    let mut backslashes = 0;
    for (i, &b) in line.iter().enumerate() {
        let separator = matches!(b, b' ' | b'\t') && backslashes % 2 == 0;
        backslashes = if b == b'\\' { backslashes + 1 } else { 0 };
        match (separator, start) {
            (true, Some(s)) => {
                tokens.push(&line[s..i]);
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        tokens.push(&line[s..]);
    }
    tokens
}

/// The length of a file name clang escaped for Make: `$$` for `$`, `\\#` for
/// `#`, and a space after 2m+1 backslashes for m backslashes and a space.
fn unescaped_len(token: &[u8]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < token.len() {
        match token[i] {
            b'\\' => {
                let run = token[i..].iter().take_while(|&&b| b == b'\\').count();
                match token.get(i + run) {
                    Some(b' ') if run % 2 == 1 => {
                        n += run / 2 + 1;
                        i += run + 1;
                    }
                    Some(b'#') => {
                        n += run;
                        i += run + 1;
                    }
                    _ => {
                        n += run;
                        i += run;
                    }
                }
            }
            b'$' if token.get(i + 1) == Some(&b'$') => {
                n += 1;
                i += 2;
            }
            _ => {
                n += 1;
                i += 1;
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translation() -> Translation {
        Translation::new([
            ("/h/ws".to_string(), "/build".to_string()),
            ("/h/sdk/sysroot".to_string(), "/usr/lib/kandelo/wasm32-kandelo/sysroot".to_string()),
        ])
    }

    #[test]
    fn rewrites_roots_only_at_path_boundaries() {
        let t = translation();
        assert_eq!(t.paths(b"/h/ws/a.o: /h/ws/a.c \\\n /h/sdk/sysroot/include/stdio.h\n"),
            b"/build/a.o: /build/a.c \\\n /usr/lib/kandelo/wasm32-kandelo/sysroot/include/stdio.h\n");
        assert_eq!(t.paths(b"/h/ws2/a.c /x/h/ws/a.c a/h/ws"), b"/h/ws2/a.c /x/h/ws/a.c a/h/ws");
        assert_eq!(t.paths(b"In file included from /h/ws/a.c:1:"), b"In file included from /build/a.c:1:");
        assert_eq!(t.paths(b"'/h/ws'"), b"'/build'");
    }

    #[test]
    fn rewrites_only_line_marker_file_names() {
        let t = translation();
        assert_eq!(t.line_marker(b"# 1 \"/h/ws/a.c\" 2\n"), b"# 1 \"/build/a.c\" 2\n");
        assert_eq!(t.line_marker(b"#line 7 \"/h/ws/a.c\"\n"), b"#line 7 \"/build/a.c\"\n");
        assert_eq!(t.line_marker(b"const char *p = \"/h/ws/a.c\";\n"), b"const char *p = \"/h/ws/a.c\";\n");
        assert_eq!(t.line_marker(b"# 1 \"<built-in>\" 1\n"), b"# 1 \"<built-in>\" 1\n");
    }

    /// Rules exactly as clang 23 writes them for these paths (`-MD -MP`).
    const CLANG_RULE: &[u8] = b"sub.o: sub.c ../config.h \\\n  /usr/lib/kandelo/wasm32-kandelo/sysroot/include/stdio.h \\\n  /usr/lib/kandelo/wasm32-kandelo/sysroot/include/features.h \\\n  /usr/lib/kandelo/wasm32-kandelo/sysroot/include/bits/alltypes.h sub.h\n../config.h:\n/usr/lib/kandelo/wasm32-kandelo/sysroot/include/stdio.h:\n/usr/lib/kandelo/wasm32-kandelo/sysroot/include/features.h:\n/usr/lib/kandelo/wasm32-kandelo/sysroot/include/bits/alltypes.h:\nsub.h:\n";

    #[test]
    fn dependency_rules_keep_clangs_layout() {
        // clang's own output for the guest paths lays out unchanged.
        assert_eq!(lay_out_rules(CLANG_RULE).as_deref(), Some(CLANG_RULE));
        // The native tool named the longer host sysroot and broke its lines
        // earlier; after the rewrite the layout is the guest tool's.
        let t = translation();
        let native = b"sub.o: sub.c ../config.h \\\n  /h/sdk/sysroot/include/stdio.h \\\n  /h/sdk/sysroot/include/features.h \\\n  /h/sdk/sysroot/include/bits/alltypes.h \\\n  sub.h\n../config.h:\n/h/sdk/sysroot/include/stdio.h:\n/h/sdk/sysroot/include/features.h:\n/h/sdk/sysroot/include/bits/alltypes.h:\nsub.h:\n";
        assert_eq!(t.dependency_rules(native), CLANG_RULE);
    }

    #[test]
    fn dependency_rules_count_escaped_names_unescaped() {
        assert_eq!(unescaped_len(b"a\\ b"), 3);
        assert_eq!(unescaped_len(b"a\\\\\\ b"), 4);
        assert_eq!(unescaped_len(b"a\\#b"), 3);
        assert_eq!(unescaped_len(b"a$$b"), 3);
        assert_eq!(split_tokens(b"x.o: a\\ b.c c.h"), [&b"x.o:"[..], b"a\\ b.c", b"c.h"]);
        // Several targets, and text that is not a rule, which keeps the
        // in-place rewrite.
        let rule = b"a.o b.o: a.c\n";
        assert_eq!(lay_out_rules(rule).as_deref(), Some(&rule[..]));
        assert_eq!(lay_out_rules(b"no rule here\n"), None);
        assert_eq!(lay_out_rules(b"x.o: a.c"), None);
    }

    #[test]
    fn plain_paths_need_no_escaping() {
        assert!(is_plain_path("/var/folders/x_1/T/ws-1.2"));
        assert!(!is_plain_path("/Users/A Name/ws"));
        assert!(!is_plain_path("relative"));
        assert!(!is_plain_path("/a=b"));
        assert!(!is_plain_path("/a,b"));
    }
}
