//! `xtask vfs-image lay-out-kegs`: Homebrew packages as an image's own files.
//!
//! Homebrew installs a formula in a directory of its own, its keg
//! (`/usr/local/Cellar/git/2.98.0`), and links the keg's files into
//! `/usr/local`. An image's base system has its files at the usual paths
//! instead (`/usr/bin/git`), without kegs or links, so that a `brew` in the
//! image starts with an empty Cellar and no links in its way.
//!
//! This makes a ZIP archive of each named keg, with every file at its path in
//! the image, and prints the manifest lines that declare the archives. Programs
//! record the paths they were configured with, so those are changed in the
//! files' contents too. In a binary file a string must keep its length, because
//! offsets and lengths elsewhere in the file depend on it: slashes fill the
//! difference, and several slashes mean the same as one.
//!
//! Opening one file of an archive fetches all of it, so a large program or
//! library is a compressed file of its own. Otherwise whoever starts `php` also
//! waits for every other program of the formulae whose libraries it uses.
//!
//! What this writes for a keg depends only on that keg, the kegs its receipt
//! says it needs at run time, and which of those are private (see
//! [`Keg::root`]). Every image that has the package therefore has the same
//! files, so they need storing only once.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{BufWriter, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use regex::bytes::{Captures, Regex};
use sha2::{Digest, Sha256};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// The prefix Kandelo's bottles are built for. It is in their files' contents.
const PREFIX: &str = "/usr/local";

/// Where a computer finds the files that this command writes.
const URL: &str = "kandelo-lazy:programs/homebrew";

const USAGE: &str = "usage: xtask vfs-image lay-out-kegs --out DIR [--cellar DIR] [--private FORMULA]... [--setuid PATH]... [--without PATH]... [--base IMAGE] FORMULA...\n\
Writes DIR/<formula>.zip for each installed formula, with its files at their\n\
paths in an image: /usr, /etc and /var. Static libraries, which only linking a\n\
program needs, are in DIR/<formula>-static.zip. A large program or shared\n\
library is a file of its own, such as DIR/php/usr/bin/php.zst. Prints the\n\
manifest lines that declare all of them, for `vfs-image build`.\n\
  --cellar DIR       where the kegs are (default /usr/local/Cellar), beside opt\n\
  --private FORMULA  a keg-only formula, whose files Homebrew doesn't link:\n\
                     they go in /usr/lib/<formula>-<major version>\n\
  --setuid PATH      a program in the image, such as /usr/bin/sudo, that runs as\n\
                     its owner, root. A keg's files can't say so: Homebrew\n\
                     removes that permission\n\
  --without PATH     a file the image has its own version of, such as\n\
                     /etc/sudoers\n\
  --base IMAGE       the image the archives are for. The lines say which of its\n\
                     files they replace.";

/// The directories of a keg that a system has too.
const SHARED: [&str; 5] = ["bin", "sbin", "lib", "include", "share"];

/// What the Filesystem Hierarchy Standard has in `/var`. Anything else a formula
/// puts there is its own data, which belongs in `/var/lib`.
const VAR: [&str; 11] = [
    "cache", "games", "lib", "local", "lock", "log", "mail", "opt", "run", "spool", "tmp",
];

/// A `libexec` with one of these holds a tree the program finds its files in,
/// not helper programs with names of their own.
const TREE: [&str; 15] = [
    "bin", "sbin", "lib", "lib64", "include", "share", "etc", "src", "pkg", "vendor", "venv",
    "api", "misc", "test", "doc",
];

/// A program or library that is larger than this when compressed is a file of its
/// own. A smaller one is not worth a request and a place in the image's list.
const LARGE: usize = 64 * 1024;

/// How hard to compress those. They are written once and downloaded often, and
/// this makes them a fifth smaller than zstd's usual level does.
const LEVEL: i32 = 19;

/// How every WebAssembly file starts: programs and shared libraries.
const WASM: &[u8] = b"\0asm";

/// Homebrew's own records of a keg, which mean nothing outside the Cellar.
const RECORDS: [&str; 2] = ["INSTALL_RECEIPT.json", "sbom.spdx.json"];

struct Keg {
    name: String,
    version: String,
    directory: PathBuf,
    /// `/usr`, or a directory of its own for a private keg.
    root: String,
    libexec: String,
    /// The formulae it needs at run time, itself included.
    needs: BTreeSet<String>,
    /// Every file and symlink of the keg, with its path in the image.
    files: BTreeMap<String, Option<String>>,
    /// Empty directories in the image's `/etc` and `/var`.
    directories: Vec<String>,
}

impl Keg {
    fn read(directory: PathBuf, name: &str, private: bool) -> Result<(Self, Vec<String>), String> {
        let receipt = directory.join(RECORDS[0]);
        let receipt: serde_json::Value = fs::read(&receipt)
            .map_err(|error| format!("{}: {error}", receipt.display()))
            .and_then(|bytes| {
                serde_json::from_slice(&bytes)
                    .map_err(|error| format!("{}: {error}", receipt.display()))
            })?;
        let strings = |value: &serde_json::Value, key: Option<&str>| -> Vec<String> {
            let items = value.as_array().into_iter().flatten();
            items
                .filter_map(|item| key.map_or(Some(item), |key| item.get(key))?.as_str())
                .map(|text| text.rsplit('/').next().unwrap_or(text).to_owned())
                .collect()
        };
        let mut needs: BTreeSet<_> = strings(&receipt["runtime_dependencies"], Some("full_name"))
            .into_iter()
            .collect();
        needs.insert(name.to_owned());

        let (paths, empty) = list(&directory)?;
        let version = directory
            .file_name()
            .and_then(|version| version.to_str())
            .ok_or_else(|| format!("{}: not a keg", directory.display()))?
            .to_owned();
        // With the major version, as Linux distributions name such directories:
        // `/usr/lib/llvm-23`.
        let root = match (private, name.split_once('@')) {
            (false, _) => "/usr".to_owned(),
            (true, Some((name, major))) => format!("/usr/lib/{name}-{major}"),
            (true, None) => {
                format!(
                    "/usr/lib/{name}-{}",
                    version.split(['.', '_']).next().unwrap_or("")
                )
            }
        };
        let tree = paths.iter().any(|path| {
            path.strip_prefix("libexec/").is_some_and(|rest| {
                !rest.contains('/') || TREE.contains(&rest.split('/').next().unwrap_or(""))
            })
        });
        let libexec = match (private, tree) {
            (true, _) => format!("{root}/libexec"),
            (false, true) => format!("/usr/lib/{name}"),
            (false, false) => "/usr/libexec".to_owned(),
        };
        let mut keg = Self {
            name: name.to_owned(),
            version,
            directory,
            root,
            libexec,
            needs,
            files: BTreeMap::new(),
            directories: Vec::new(),
        };
        keg.directories = empty
            .iter()
            .filter(|path| path.starts_with(".bottle/"))
            .filter_map(|path| keg.destination(path, &paths))
            // A system empties this one when it starts, so programs make theirs.
            .filter(|path| !path.starts_with("/var/run/"))
            .collect();
        keg.files = paths
            .iter()
            .map(|path| (path.clone(), keg.destination(path, &paths)))
            .collect();
        if !private {
            keg.use_plain_names(&paths);
        }
        Ok((keg, strings(&receipt["aliases"], None)))
    }

    /// Where a file of the keg goes, or `None` for one that an image leaves out.
    fn destination(&self, path: &str, paths: &[String]) -> Option<String> {
        let (top, rest) = path.split_once('/').unwrap_or(("", path));
        if top == ".brew" || RECORDS.contains(&path) {
            return None;
        }
        if let Some(path) = path.strip_prefix(".bottle/") {
            return match path.split_once('/') {
                Some(("etc", rest)) => Some(format!("/etc/{rest}")),
                Some(("var", rest)) => Some(var(rest)),
                _ => None,
            };
        }
        // Every package has a different index of its info files.
        if path == "share/info/dir" {
            return None;
        }
        // Homebrew copies a project's README and the like to the keg's top. Some
        // projects install them as documentation too.
        let documentation = format!("share/doc/{}/{path}", self.name);
        if top.is_empty() && paths.binary_search(&documentation).is_ok() {
            return None;
        }
        Some(match top {
            _ if self.root != "/usr" => format!("{}/{path}", self.root),
            "libexec" => format!("{}/{rest}", self.libexec),
            "etc" => format!("/etc/{rest}"),
            "var" => var(rest),
            "" => format!("/usr/{documentation}"),
            _ if SHARED.contains(&top) => format!("/usr/{path}"),
            _ => format!("/usr/lib/{}/{path}", self.name),
        })
    }

    /// Homebrew gives some GNU programs and their manual pages a `g` prefix, so as
    /// not to hide macOS's own, and has links with their usual names in
    /// `libexec/gnubin` and `libexec/gnuman`. In an image they are the system's
    /// own, with their usual names.
    fn use_plain_names(&mut self, paths: &[String]) {
        for path in paths {
            let (links, name) = match path
                .strip_prefix("libexec/gnu")
                .and_then(|rest| rest.split_once('/'))
            {
                Some(("bin", name)) => ("bin", name),
                Some(("man", name)) => ("share/man", name),
                _ => continue,
            };
            self.files.insert(path.clone(), None);
            let plain = format!("{links}/{name}");
            let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
            let Ok(target) = fs::read_link(self.directory.join(path)) else {
                continue;
            };
            let target = normalize(&format!("{directory}/{}", target.display()))[1..].to_owned();
            if target == plain || !self.files.contains_key(&target) {
                continue;
            }
            let place = Some(format!("/usr/{plain}"));
            let file = |path: &str| path.rsplit('/').next().unwrap_or(path).to_owned();
            // `gawk` is that program's own name, and `awk` another one.
            if file(&target) == format!("g{}", file(&plain)) && file(&target) != self.name {
                if self.files.contains_key(&plain) {
                    self.files.insert(plain, None);
                }
                self.files.insert(target, place);
            } else if !self.files.contains_key(&plain) {
                self.files.insert(path.clone(), place);
            }
        }
    }

    /// Where a path below the keg goes, whether or not the keg has it.
    fn place(&self, path: &str) -> String {
        if let Some(Some(place)) = self.files.get(path) {
            return place.clone();
        }
        match path.strip_prefix("libexec") {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                format!("{}{rest}", self.libexec)
            }
            _ => format!("{}/{path}", self.root),
        }
    }
}

/// Where a formula's data goes. macOS and the BSDs have `/var/db` for what the
/// hierarchy standard has in `/var/lib`.
fn var(path: &str) -> String {
    let path = match path.strip_prefix("db") {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => &format!("lib{rest}"),
        _ => path,
    };
    let top = path.split('/').next().unwrap_or("");
    match path {
        "" => "/var".to_owned(),
        _ if VAR.contains(&top) => format!("/var/{path}"),
        _ => format!("/var/lib/{path}"),
    }
}

/// The files and symlinks below `directory`, and the directories with none, each
/// sorted. Homebrew keeps an empty directory with a file named `.keepme`.
fn list(directory: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    fn walk(
        directory: &Path,
        prefix: &str,
        paths: &mut Vec<String>,
        empty: &mut Vec<String>,
    ) -> Result<(), String> {
        let fail = |error: std::io::Error| format!("{}: {error}", directory.display());
        let mut is_empty = true;
        for entry in fs::read_dir(directory).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| format!("{}: not UTF-8", entry.path().display()))?;
            if name.starts_with(".keepme") {
                continue;
            }
            is_empty = false;
            let path = format!("{prefix}{name}");
            if entry.file_type().map_err(fail)?.is_dir() {
                walk(&entry.path(), &format!("{path}/"), paths, empty)?;
            } else {
                paths.push(path);
            }
        }
        if is_empty {
            empty.push(prefix.trim_end_matches('/').to_owned());
        }
        Ok(())
    }
    let (mut paths, mut empty) = (Vec::new(), Vec::new());
    walk(directory, "", &mut paths, &mut empty)?;
    paths.sort();
    empty.sort();
    Ok((paths, empty))
}

struct Kegs {
    kegs: BTreeMap<String, Keg>,
    aliases: BTreeMap<String, String>,
    recorded: Regex,
    special: Special,
}

/// Files that an image treats in a way of its own, by their paths in it.
#[derive(Default)]
struct Special {
    /// Programs that run as root.
    setuid: BTreeSet<String>,
    /// Files that the image has its own version of.
    without: BTreeSet<String>,
}

impl Kegs {
    fn get(&self, name: &str) -> Option<&Keg> {
        self.kegs
            .get(name)
            .or_else(|| self.kegs.get(self.aliases.get(name)?))
    }

    /// Every path in the image of the kegs that `keg` needs, and their parents.
    fn paths(&self, keg: &Keg) -> HashSet<&str> {
        let mut paths = HashSet::new();
        for need in keg.needs.iter().filter_map(|name| self.get(name)) {
            for file in need.files.values().flatten() {
                let mut path = file.as_str();
                while !path.is_empty() && paths.insert(path) {
                    path = path.rfind('/').map_or("", |end| &path[..end]);
                }
            }
        }
        paths
    }

    /// `bytes` with the Homebrew paths they contain changed to the image's.
    fn rewrite(&self, keg: &Keg, paths: &HashSet<&str>, bytes: Vec<u8>) -> Vec<u8> {
        // A PHP archive has a signature of its contents.
        let marker = b"__HALT_COMPILER";
        let script = bytes.starts_with(b"#!") || bytes.starts_with(b"<?php");
        if script && bytes.windows(marker.len()).any(|window| window == marker) {
            return bytes;
        }
        let binary =
            bytes.starts_with(b"!<arch>\n") || bytes[..bytes.len().min(65536)].contains(&0);
        let (mut changed, mut copied, mut next) = (Vec::new(), 0, 0);
        while let Some(found) = self.recorded.captures_at(&bytes, next) {
            let old = found.get(0).expect("group 0 is the match");
            next = old.end();
            // The path in the image can be for less than was found, such as
            // without a sentence's full stop, or for more.
            let Some((new, used)) = self.replacement(keg, paths, &bytes, &found) else {
                continue;
            };
            let mut new = new.into_bytes();
            if binary {
                let Some(fill) = used.checked_sub(new.len()) else {
                    continue;
                };
                // Fill as early as possible, because a linker can let another
                // string share the end of this one.
                let end = same_end(&bytes[old.start()..old.start() + used], &new);
                new.splice(end..end, std::iter::repeat_n(b'/', fill));
            }
            changed.extend_from_slice(&bytes[copied..old.start()]);
            changed.append(&mut new);
            copied = old.start() + used;
            next = next.max(copied);
        }
        if copied == 0 {
            return bytes;
        }
        changed.extend_from_slice(&bytes[copied..]);
        changed
    }

    /// The image's path for a recorded one, and how many bytes of that it is for.
    fn replacement(
        &self,
        keg: &Keg,
        paths: &HashSet<&str>,
        bytes: &[u8],
        found: &Captures,
    ) -> Option<(String, usize)> {
        let text = |name| {
            found
                .name(name)
                .and_then(|part| std::str::from_utf8(part.as_bytes()).ok())
        };
        let start = found.get(0)?.start();
        let next = |end: usize| bytes.get(start + end).copied();
        let word = |byte: Option<u8>| {
            byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        };
        if let Some(name) = text("keg").or(text("opt")) {
            let mut end = found
                .name("keg")
                .and(found.name("version"))
                .or(found.name("opt"))?
                .end()
                - start;
            // A formula's name can have a full stop in it but not at its end.
            let trimmed = name.trim_end_matches('.');
            if found.name("opt").is_some() {
                end -= name.len() - trimmed.len();
            }
            let other = self
                .get(trimmed)
                .filter(|other| keg.needs.contains(&other.name))?;
            let libexec = "/libexec";
            if bytes[start + end..].starts_with(libexec.as_bytes())
                && !word(next(end + libexec.len()))
            {
                return Some((other.libexec.clone(), end + libexec.len()));
            }
            return Some((other.root.clone(), end));
        }
        let (directory, rest) = (text("directory")?, text("rest")?);
        let trimmed = rest.trim_end_matches('.');
        let end = PREFIX.len() + 1 + directory.len() + trimmed.len();
        if word(next(end)) {
            return None;
        }
        let new = match directory {
            "etc" => format!("/etc{trimmed}"),
            "var" => var(trimmed.trim_start_matches('/')),
            _ => format!("/usr/{directory}{trimmed}"),
        };
        if matches!(directory, "etc" | "var") {
            return Some((new, end));
        }
        // A search path that already has the system's directory has Homebrew's
        // for what `brew` installs in the image.
        if in_search_path(bytes, start, &new) {
            return None;
        }
        let known = || {
            let mut path = new.as_str();
            while path.len() > "/usr/".len() + directory.len() {
                if paths.contains(path) {
                    return true;
                }
                path = &path[..path.rfind('/').unwrap_or(0)];
            }
            false
        };
        // A run path names the library directory by itself.
        ((directory == "lib" && trimmed.is_empty()) || known()).then_some((new, end))
    }

    /// The new target of the symlink `path` of `keg`, or `None` for a link to
    /// something that an image leaves out.
    fn link(&self, keg: &Keg, path: &str, place: &str, target: &str) -> Option<String> {
        let directory = path.rfind('/').map_or("", |end| &path[..end]);
        let base = format!("{PREFIX}/Cellar/{}/{}/{directory}", keg.name, keg.version);
        let absolute = normalize(&match target.starts_with('/') {
            true => target.to_owned(),
            false => format!("{base}/{target}"),
        });
        let Some(inside) = absolute.strip_prefix(&format!("{PREFIX}/")) else {
            return Some(target.to_owned());
        };
        let mut parts = inside.splitn(4, '/');
        let (top, name) = (parts.next()?, parts.next().unwrap_or(""));
        let (other, inner) = match top {
            "Cellar" => (self.get(name), parts.nth(1).unwrap_or("")),
            "opt" => (self.get(name), inside.splitn(3, '/').nth(2).unwrap_or("")),
            _ => (None, ""),
        };
        let place_of_target = match (other, top) {
            (Some(other), _) if other.files.get(inner) == Some(&None) => {
                // The same program, which this links to under another name.
                return None;
            }
            (Some(other), _) => other.place(inner),
            (None, "etc") => format!("/etc{}", &inside["etc".len()..]),
            (None, "var") => var(inside["var".len()..].trim_start_matches('/')),
            (None, _) => format!("/usr/{inside}"),
        };
        (place_of_target != place).then(|| relative(&place_of_target, place))
    }

    /// Write the archives of one keg and return the lines that declare them.
    fn archive(&self, keg: &Keg, base: &Base, out: &Path) -> Result<String, String> {
        let paths = self.paths(keg);
        let mut members: Vec<_> = keg
            .files
            .iter()
            .filter_map(|(path, place)| Some((place.as_deref()?, path)))
            .collect();
        members.sort();
        if let Some(pair) = members.windows(2).find(|pair| pair[0].0 == pair[1].0) {
            return Err(format!(
                "{}: {} and {} have the same path {}",
                keg.name, pair[0].1, pair[1].1, pair[0].0
            ));
        }
        let mut lines = String::new();
        for (name, fixed) in [
            (keg.name.clone(), false),
            (format!("{}-static", keg.name), true),
        ] {
            let of_this = |place: &str| place.ends_with(".a") == fixed;
            if !members.iter().any(|(place, _)| of_this(place)) {
                continue;
            }
            let file = out.join(format!("{name}.zip"));
            let fail = |error: &dyn std::fmt::Display| format!("{}: {error}", file.display());
            let mut zip = ZipWriter::new(BufWriter::new(
                fs::File::create(&file).map_err(|e| fail(&e))?,
            ));
            let mut in_zip = Vec::new();
            for (place, path) in members.iter().filter(|(place, _)| of_this(place)) {
                let source = keg.directory.join(path);
                let fail = |error: &dyn std::fmt::Display| format!("{}: {error}", source.display());
                let metadata = source.symlink_metadata().map_err(|e| fail(&e))?;
                let options = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Zstd)
                    .last_modified_time(zip::DateTime::default());
                if metadata.is_symlink() {
                    let target = fs::read_link(&source).map_err(|e| fail(&e))?;
                    let target = target
                        .to_str()
                        .ok_or_else(|| fail(&"link target is not UTF-8"))?;
                    if let Some(target) = self.link(keg, path, place, target) {
                        zip.add_symlink(&place[1..], target, options)
                            .map_err(|e| fail(&e))?;
                    }
                    in_zip.push(*place);
                    continue;
                }
                let bytes = self.rewrite(keg, &paths, fs::read(&source).map_err(|e| fail(&e))?);
                if self.special.setuid.contains(*place) {
                    // A file of its own: an archive can't give a member this
                    // permission.
                    let name = place.rsplit('/').next().unwrap_or(place);
                    let name = format!("{}-{name}.wasm", keg.name);
                    fs::write(out.join(&name), &bytes)
                        .map_err(|error| format!("{}: {error}", out.join(&name).display()))?;
                    lines += &format!(
                        "{place} f 4755 0 0 lazy_url={URL}/{name} \
                         lazy_size={} lazy_sha256={:x}{}\n",
                        bytes.len(),
                        Sha256::digest(&bytes),
                        base.replaces([*place])
                    );
                    continue;
                }
                let mode = mode(metadata.permissions().mode());
                if bytes.starts_with(WASM) {
                    let packed = zstd::bulk::compress(&bytes, LEVEL).map_err(|e| fail(&e))?;
                    if packed.len() > LARGE {
                        let name = format!("{}{place}.zst", keg.name);
                        let file = out.join(&name);
                        let written = fs::create_dir_all(file.parent().unwrap_or(out))
                            .and_then(|()| fs::write(&file, packed));
                        written.map_err(|error| format!("{}: {error}", file.display()))?;
                        lines += &format!(
                            "lazy-archive url={URL}/{name} base=/ member={} format=zstd \
                             uid=0 gid=0 fmode={mode:04o}{}\n",
                            &place[1..],
                            base.replaces([*place])
                        );
                        continue;
                    }
                }
                in_zip.push(*place);
                let options = options
                    .unix_permissions(mode)
                    .large_file(bytes.len() >= u32::MAX as usize);
                zip.start_file(&place[1..], options).map_err(|e| fail(&e))?;
                zip.write_all(&bytes).map_err(|e| fail(&e))?;
            }
            zip.finish()
                .map_err(|e| fail(&e))?
                .flush()
                .map_err(|e| fail(&e))?;
            if in_zip.is_empty() {
                fs::remove_file(&file).map_err(|e| fail(&e))?;
                continue;
            }
            let id = name.replace(
                |c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit(),
                "-",
            );
            lines += &format!(
                "lazy-archive url={URL}/{name}.zip base=/ uid=0 gid=0 fmode_policy=preserve \
                 id=brew-{id}{}\n",
                base.replaces(in_zip)
            );
        }
        Ok(lines)
    }
}

/// Homebrew's files belong to the user who runs it, an image's to root. So
/// everyone may read what that user could.
fn mode(mode: u32) -> u32 {
    let execute = if mode & 0o100 != 0 { 0o111 } else { 0 };
    mode & 0o777 | 0o644 | execute
}

/// Where in `new` the names start that `old` ends with too.
fn same_end(old: &[u8], new: &[u8]) -> usize {
    let pairs = old.iter().rev().zip(new.iter().rev());
    let same = new.len() - pairs.take_while(|(old, new)| old == new).count();
    let slash = new[same..].iter().position(|byte| *byte == b'/');
    slash.map_or(new.len(), |slash| same + slash)
}

/// Whether the colon-separated list around `start` has `directory` too.
fn in_search_path(bytes: &[u8], start: usize, directory: &str) -> bool {
    let outside = |byte: &u8| *byte < b' ' || b" \"'`<>".contains(byte) || *byte >= 0x7f;
    let from = bytes[..start]
        .iter()
        .rposition(outside)
        .map_or(0, |at| at + 1);
    let to = bytes[start..]
        .iter()
        .position(outside)
        .map_or(bytes.len(), |at| start + at);
    let mut items = bytes[from..to].split(|byte| *byte == b':');
    items.any(|item| {
        let end = item
            .iter()
            .rposition(|byte| *byte != b'/')
            .map_or(0, |at| at + 1);
        &item[..end] == directory.as_bytes()
    })
}

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `target` as a symlink at `link` names it.
fn relative(target: &str, link: &str) -> String {
    let from: Vec<_> = link.split('/').collect();
    let from = &from[..from.len() - 1];
    let to: Vec<_> = target.split('/').collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let up = std::iter::repeat_n("..", from.len() - common);
    up.chain(to[common..].iter().copied())
        .collect::<Vec<_>>()
        .join("/")
}

/// What the base image has that an archive can take the place of.
#[derive(Default)]
struct Base {
    files: BTreeSet<String>,
    /// Symlinks and empty directories.
    others: BTreeSet<String>,
    /// Everything else.
    parents: HashSet<String>,
}

impl Base {
    fn read(image: &Path) -> Result<Self, String> {
        let entries = crate::vfs_image_describe::describe(image)?.entries;
        let parents: HashSet<_> = entries
            .iter()
            .filter_map(|entry| entry.path.rsplit_once('/'))
            .map(|(parent, _)| parent.to_owned())
            .collect();
        let mut base = Self::default();
        for entry in entries {
            if entry.kind == "file" {
                base.files.insert(entry.path);
            } else if parents.contains(&entry.path) {
                base.parents.insert(entry.path);
            } else {
                base.others.insert(entry.path);
            }
        }
        Ok(base)
    }

    fn has(&self, path: &str) -> bool {
        self.files.contains(path) || self.others.contains(path) || self.parents.contains(path)
    }

    /// What of the base a keg's file replaces: what has its path, and a file
    /// where it needs a directory.
    fn replaced<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a str> {
        let parents = path.match_indices('/').skip(1).map(|(end, _)| &path[..end]);
        parents.filter(|parent| self.files.contains(*parent)).chain(
            Some(path).filter(|path| self.files.contains(*path) || self.others.contains(*path)),
        )
    }

    /// The end of a manifest line that declares these files.
    fn replaces<'a>(&'a self, paths: impl IntoIterator<Item = &'a str>) -> String {
        let replaced: BTreeSet<_> = paths
            .into_iter()
            .flat_map(|path| self.replaced(path))
            .collect();
        if replaced.is_empty() {
            return String::new();
        }
        let replaced = replaced.into_iter().collect::<Vec<_>>().join(",");
        format!(" package=homebrew replaces={replaced}")
    }
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if args.iter().any(|arg| arg == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let (mut out, mut base) = (None, None);
    let mut cellar = PathBuf::from(format!("{PREFIX}/Cellar"));
    let (mut private, mut names) = (BTreeSet::new(), Vec::new());
    let mut special = Special::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("{arg} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(value()?)),
            "--cellar" => cellar = value()?.into(),
            "--private" => {
                private.insert(value()?.clone());
            }
            "--setuid" => {
                special.setuid.insert(value()?.clone());
            }
            "--without" => {
                special.without.insert(value()?.clone());
            }
            "--base" => base = Some(PathBuf::from(value()?)),
            _ if arg.starts_with('-') => return Err(format!("unknown option {arg}\n{USAGE}")),
            _ => names.push(arg.clone()),
        }
    }
    let out = out.filter(|_| !names.is_empty()).ok_or(USAGE)?;
    fs::create_dir_all(&out).map_err(|error| format!("{}: {error}", out.display()))?;
    let base = base
        .as_deref()
        .map(Base::read)
        .transpose()?
        .unwrap_or_default();
    print!(
        "{}",
        lay_out(&cellar, &names, &private, special, &base, &out)?
    );
    Ok(())
}

fn lay_out(
    cellar: &Path,
    names: &[String],
    private: &BTreeSet<String>,
    special: Special,
    base: &Base,
    out: &Path,
) -> Result<String, String> {
    let mut kegs = Kegs {
        kegs: BTreeMap::new(),
        aliases: BTreeMap::new(),
        recorded: Regex::new(concat!(
            r#"(?-u)/usr/local/(?:Cellar/(?P<keg>[A-Za-z0-9@._+-]+)/(?P<version>[^/\s"':;,)\x00]+)"#,
            r"|opt/(?P<opt>[A-Za-z0-9@._+-]+)",
            r"|(?P<directory>etc|var|libexec|lib|include|share|sbin|bin)",
            r"(?P<rest>(?:/[A-Za-z0-9@_+.][A-Za-z0-9@_+.-]*)*))",
        ))
        .expect("the pattern is valid"),
        special,
    };
    for name in names {
        let rack = cellar.join(name);
        let fail = |error: &dyn std::fmt::Display| format!("{}: {error}", rack.display());
        let mut versions: Vec<_> = fs::read_dir(&rack)
            .map_err(|e| fail(&e))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()
            .map_err(|e| fail(&e))?;
        let keg = versions.pop().filter(|_| versions.is_empty());
        let keg = keg.ok_or_else(|| fail(&"needs exactly one installed version"))?;
        let (keg, aliases) = Keg::read(keg, name, private.contains(name))?;
        kegs.aliases
            .extend(aliases.into_iter().map(|alias| (alias, name.clone())));
        kegs.kegs.insert(name.clone(), keg);
    }
    // Homebrew links a keg by its formula's other names too, and a program can
    // have recorded one of them.
    let links = fs::read_dir(cellar.join("../opt"))
        .into_iter()
        .flatten()
        .flatten();
    for link in links {
        let target = fs::read_link(link.path()).unwrap_or_default();
        let name = target
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str());
        if let (Some(name), Ok(alias)) = (name, link.file_name().into_string())
            && kegs.kegs.contains_key(name)
        {
            kegs.aliases.insert(alias, name.to_owned());
        }
    }
    // What a keg needs decides its contents, so it can't be left out unseen.
    for keg in kegs.kegs.values() {
        if let Some(missing) = keg.needs.iter().find(|name| kegs.get(name).is_none()) {
            return Err(format!("{} needs {missing}, which is not named", keg.name));
        }
    }

    let Special { setuid, without } = &kegs.special;
    for path in setuid.iter().chain(without) {
        let mut places = kegs.kegs.values().flat_map(|keg| keg.files.values());
        if !places.any(|place| place.as_ref() == Some(path)) {
            return Err(format!("no formula has a file for {path}"));
        }
    }
    for place in kegs
        .kegs
        .values_mut()
        .flat_map(|keg| keg.files.values_mut())
    {
        if place.as_ref().is_some_and(|path| without.contains(path)) {
            *place = None;
        }
    }

    // Largest first, so that no thread is left with it at the end.
    let size = |keg: &Keg| -> u64 {
        let files = keg
            .files
            .keys()
            .filter_map(|path| keg.directory.join(path).symlink_metadata().ok());
        files.map(|metadata| metadata.len()).sum()
    };
    let mut queue: Vec<_> = kegs.kegs.values().map(|keg| (size(keg), keg)).collect();
    queue.sort_by_key(|(size, _)| *size);
    let queue = Mutex::new(queue);
    let lines = Mutex::new(BTreeMap::new());
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get().min(8));
    std::thread::scope(|scope| {
        let work = || -> Result<(), String> {
            loop {
                let Some((_, keg)) = queue.lock().unwrap().pop() else {
                    return Ok(());
                };
                let text = kegs.archive(keg, base, out)?;
                lines.lock().unwrap().insert(&keg.name, text);
            }
        };
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        workers
            .into_iter()
            .try_for_each(|worker| worker.join().expect("a worker panicked"))
    })?;
    // An archive has no empty directories. Several kegs can have the same one.
    let mut directories = BTreeSet::new();
    for mut path in kegs
        .kegs
        .values()
        .flat_map(|keg| &keg.directories)
        .map(String::as_str)
    {
        while !path.is_empty() && !base.has(path) && directories.insert(path) {
            path = path.rfind('/').map_or("", |end| &path[..end]);
        }
    }
    let directories = directories
        .into_iter()
        .map(|path| format!("{path} d 0755 0 0\n"));
    Ok(directories
        .chain(lines.into_inner().unwrap().into_values())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::fs::symlink;

    /// A Cellar with one version of each keg.
    struct Cellar(tempfile::TempDir);

    impl Cellar {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn keg(
            &self,
            name: &str,
            version: &str,
            needs: &[&str],
            files: &[(&str, &[u8])],
        ) -> PathBuf {
            let keg = self.0.path().join("Cellar").join(name).join(version);
            let needs: Vec<_> = needs
                .iter()
                .map(|name| serde_json::json!({"full_name": name, "version": "1"}))
                .collect();
            let receipt = serde_json::json!({"aliases": [], "runtime_dependencies": needs});
            let receipt = receipt.to_string();
            for (path, bytes) in files.iter().chain(&[(RECORDS[0], receipt.as_bytes())]) {
                let path = keg.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, bytes).unwrap();
            }
            keg
        }

        fn lay_out(&self, names: &[&str], private: &[&str]) -> Result<Output, String> {
            self.lay_out_special(names, private, &[], &[])
        }

        fn lay_out_special(
            &self,
            names: &[&str],
            private: &[&str],
            setuid: &[&str],
            without: &[&str],
        ) -> Result<Output, String> {
            let out = self.0.path().join(format!("out-{}", names.join("-")));
            fs::create_dir_all(&out).unwrap();
            let names: Vec<_> = names.iter().map(|name| (*name).to_owned()).collect();
            let private = private.iter().map(|name| (*name).to_owned()).collect();
            let set = |paths: &[&str]| paths.iter().map(|path| (*path).to_owned()).collect();
            let special = Special {
                setuid: set(setuid),
                without: set(without),
            };
            let base = Base::default();
            let cellar = self.0.path().join("Cellar");
            let lines = lay_out(&cellar, &names, &private, special, &base, &out)?;
            Ok(Output { out, lines })
        }
    }

    struct Output {
        out: PathBuf,
        lines: String,
    }

    impl Output {
        /// Every member of an archive, a symlink with its target.
        fn members(&self, archive: &str) -> BTreeMap<String, Vec<u8>> {
            let file = fs::File::open(self.out.join(format!("{archive}.zip"))).unwrap();
            let mut zip = zip::ZipArchive::new(file).unwrap();
            let mut members = BTreeMap::new();
            for index in 0..zip.len() {
                let mut member = zip.by_index(index).unwrap();
                let mut bytes = Vec::new();
                member.read_to_end(&mut bytes).unwrap();
                members.insert(member.name().to_owned(), bytes);
            }
            members
        }

        fn text(&self, archive: &str, path: &str) -> String {
            String::from_utf8(self.members(archive)[path].clone()).unwrap()
        }
    }

    #[test]
    fn a_named_program_runs_as_root() {
        let cellar = Cellar::new();
        cellar.keg("tool", "1", &[], &[("bin/tool", b"x"), ("bin/other", b"x")]);
        let output = cellar
            .lay_out_special(&["tool"], &[], &["/usr/bin/tool"], &[])
            .unwrap();
        assert_eq!(
            output.members("tool").into_keys().collect::<Vec<_>>(),
            ["usr/bin/other"]
        );
        assert_eq!(fs::read(output.out.join("tool-tool.wasm")).unwrap(), b"x");
        let line = "/usr/bin/tool f 4755 0 0 lazy_url=kandelo-lazy:programs/homebrew/tool-tool.wasm \
            lazy_size=1 lazy_sha256=2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881\n";
        assert!(output.lines.contains(line), "{}", output.lines);
        let missing = cellar.lay_out_special(&["tool"], &[], &["/usr/bin/toll"], &[]);
        assert_eq!(
            missing.err().unwrap(),
            "no formula has a file for /usr/bin/toll"
        );
    }

    #[test]
    fn an_image_keeps_its_own_version_of_a_file() {
        let cellar = Cellar::new();
        let files: [(&str, &[u8]); 2] = [("bin/tool", b"x"), (".bottle/etc/tool.conf", b"x")];
        cellar.keg("tool", "1", &[], &files);
        let output = cellar
            .lay_out_special(&["tool"], &[], &[], &["/etc/tool.conf"])
            .unwrap();
        assert_eq!(
            output.members("tool").into_keys().collect::<Vec<_>>(),
            ["usr/bin/tool"]
        );
    }

    #[test]
    fn files_go_where_the_hierarchy_standard_has_them() {
        let cellar = Cellar::new();
        let keg = cellar.keg(
            "tool",
            "1.2_3",
            &[],
            &[
                ("bin/tool", b"x"),
                ("sbin/toold", b"x"),
                ("lib/libtool.a", b"x"),
                ("libexec/lib/plugin", b"x"),
                ("share/info/dir", b"x"),
                ("share/doc/tool/README", b"x"),
                ("README", b"x"),
                ("NEWS", b"x"),
                ("sbom.spdx.json", b"x"),
                (".brew/tool.rb", b"x"),
                (".bottle/etc/tool.conf", b"x"),
                (".bottle/etc/tool.d/.keepme", b""),
                (".bottle/var/db/tool/data", b"x"),
                (".bottle/var/log/tool/.keepme", b""),
            ],
        );
        fs::create_dir_all(keg.join(".bottle/var/run/tool")).unwrap();
        cellar.keg("helper", "1", &[], &[("libexec/helper/run", b"x")]);
        let output = cellar.lay_out(&["helper", "tool"], &[]).unwrap();

        let expected = [
            "etc/tool.conf",
            "usr/bin/tool",
            "usr/lib/tool/lib/plugin",
            "usr/sbin/toold",
            "usr/share/doc/tool/NEWS",
            "usr/share/doc/tool/README",
            "var/lib/tool/data",
        ];
        assert!(output.members("tool").keys().eq(&expected));
        assert!(
            output
                .members("tool-static")
                .keys()
                .eq(&["usr/lib/libtool.a"])
        );
        assert!(
            output
                .members("helper")
                .keys()
                .eq(&["usr/libexec/helper/run"])
        );
        let mut lines = output.lines.lines();
        for directory in ["/etc", "/etc/tool.d", "/var", "/var/log", "/var/log/tool"] {
            assert_eq!(lines.next(), Some(&*format!("{directory} d 0755 0 0")));
        }
        assert_eq!(lines.count(), 3);
    }

    #[test]
    fn recorded_paths_change_to_the_images() {
        let cellar = Cellar::new();
        let script = b"#!/usr/local/opt/lang@3/bin/lang
prefix=/usr/local/Cellar/tool/1.2
data=/usr/local/share/tool. libexec=/usr/local/opt/tool/libexec/bin
conf=/usr/local/etc/tool.conf unknown=/usr/local/share/other /usr/local/opt/other
path=/usr/bin:/usr/local/bin:/bin
";
        cellar.keg(
            "tool",
            "1.2",
            &["lang"],
            &[
                ("bin/tool", script),
                ("libexec/bin/run", b"x"),
                ("share/tool/data", b"x"),
            ],
        );
        cellar.keg("lang", "3.1", &[], &[("bin/lang", b"x")]);
        cellar.keg("other", "1", &[], &[("share/other/data", b"x")]);
        fs::create_dir(cellar.0.path().join("opt")).unwrap();
        symlink("../Cellar/lang/3.1", cellar.0.path().join("opt/lang@3")).unwrap();
        let output = cellar.lay_out(&["lang", "other", "tool"], &[]).unwrap();
        // What `tool` doesn't need is `brew`'s to install in the image.
        assert_eq!(
            output.text("tool", "usr/bin/tool"),
            "#!/usr/bin/lang
prefix=/usr
data=/usr/share/tool. libexec=/usr/lib/tool/bin
conf=/etc/tool.conf unknown=/usr/local/share/other /usr/local/opt/other
path=/usr/bin:/usr/local/bin:/bin
"
        );
    }

    #[test]
    fn strings_in_binary_files_keep_their_length_and_their_ends() {
        let cellar = Cellar::new();
        let program = b"\0asm\0/usr/local/etc/tool.conf\0/usr/local/share/tool\0\
            /usr/local/Cellar/tool/1.2/share/tool\0/usr/local/Cellar/tool/1.2\0";
        cellar.keg(
            "tool",
            "1.2",
            &[],
            &[("bin/tool", program), ("share/tool/data", b"x")],
        );
        let output = cellar.lay_out(&["tool"], &[]).unwrap();
        assert_eq!(
            output.text("tool", "usr/bin/tool"),
            "\0asm\0///////////etc/tool.conf\0/usr///////share/tool\0\
             /usr///////////////////////share/tool\0/usr//////////////////////\0"
        );
        assert_eq!(output.members("tool")["usr/bin/tool"].len(), program.len());
    }

    #[test]
    fn a_signed_php_archive_is_left_alone() {
        let cellar = Cellar::new();
        let archive = b"#!/usr/local/bin/tool\n<?php __HALT_COMPILER(); ?>";
        cellar.keg(
            "tool",
            "1",
            &[],
            &[("bin/tool", b"x"), ("bin/app.phar", archive)],
        );
        let output = cellar.lay_out(&["tool"], &[]).unwrap();
        assert_eq!(output.members("tool")["usr/bin/app.phar"], archive);
    }

    #[test]
    fn a_private_keg_has_a_directory_of_its_own() {
        let cellar = Cellar::new();
        cellar.keg("llvm", "23.1.8", &[], &[("bin/clang", b"x")]);
        cellar.keg("llvm@22", "22.1.8", &[], &[("bin/clang", b"x")]);
        let zig = b"/usr/local/opt/llvm@22/bin/clang";
        let keg = cellar.keg("zig", "1", &["llvm@22"], &[("lib/config", zig)]);
        symlink("../../../llvm@22/22.1.8/bin/clang", keg.join("lib/clang")).unwrap();
        let output = cellar
            .lay_out(&["llvm", "llvm@22", "zig"], &["llvm", "llvm@22"])
            .unwrap();
        assert!(
            output
                .members("llvm")
                .keys()
                .eq(&["usr/lib/llvm-23/bin/clang"])
        );
        assert!(
            output
                .members("llvm@22")
                .keys()
                .eq(&["usr/lib/llvm-22/bin/clang"])
        );
        assert_eq!(
            output.text("zig", "usr/lib/config"),
            "/usr/lib/llvm-22/bin/clang"
        );
        assert_eq!(output.text("zig", "usr/lib/clang"), "llvm-22/bin/clang");
    }

    #[test]
    fn gnu_programs_have_their_usual_names() {
        let cellar = Cellar::new();
        let keg = cellar.keg(
            "coreutils",
            "9",
            &[],
            &[
                ("bin/gls", b"ls"),
                ("bin/b2sum", b"b2sum"),
                ("share/man/man1/gls.1", b"page"),
            ],
        );
        for (link, target) in [
            ("bin/ls", "../../bin/gls"),
            ("man/man1/ls.1", "../../../share/man/man1/gls.1"),
        ] {
            let link = keg.join("libexec/gnu".to_owned() + link);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(target, link).unwrap();
        }
        let keg = cellar.keg("gawk", "5", &[], &[("bin/gawk", b"awk")]);
        fs::create_dir_all(keg.join("libexec/gnubin")).unwrap();
        symlink("../../bin/gawk", keg.join("libexec/gnubin/awk")).unwrap();
        let output = cellar.lay_out(&["coreutils", "gawk"], &[]).unwrap();
        let expected = ["usr/bin/b2sum", "usr/bin/ls", "usr/share/man/man1/ls.1"];
        assert!(output.members("coreutils").keys().eq(&expected));
        assert_eq!(output.text("coreutils", "usr/bin/ls"), "ls");
        assert!(
            output
                .members("gawk")
                .keys()
                .eq(&["usr/bin/awk", "usr/bin/gawk"])
        );
        assert_eq!(output.text("gawk", "usr/bin/awk"), "gawk");
    }

    #[test]
    fn an_archive_is_the_same_in_every_image() {
        let cellar = Cellar::new();
        let path = b"/usr/local/share/tool /usr/local/share/other";
        cellar.keg(
            "tool",
            "1",
            &[],
            &[("bin/tool", path), ("share/tool/data", b"x")],
        );
        cellar.keg("other", "1", &[], &[("share/other/data", b"x")]);
        let alone = cellar.lay_out(&["tool"], &[]).unwrap();
        let together = cellar.lay_out(&["other", "tool"], &[]).unwrap();
        let bytes = |output: &Output| fs::read(output.out.join("tool.zip")).unwrap();
        assert_eq!(bytes(&alone), bytes(&together));
    }

    #[test]
    fn refuses_a_keg_without_what_it_needs() {
        let cellar = Cellar::new();
        cellar.keg("tool", "1", &["library"], &[("bin/tool", b"x")]);
        let error = cellar.lay_out(&["tool"], &[]).err().unwrap();
        assert_eq!(error, "tool needs library, which is not named");
        cellar.keg("library", "1", &[], &[("lib/a", b"x")]);
        cellar.keg("library", "2", &[], &[("lib/a", b"x")]);
        let error = cellar.lay_out(&["library", "tool"], &[]).err().unwrap();
        assert!(
            error.ends_with("needs exactly one installed version"),
            "{error}"
        );
    }

    #[test]
    fn a_large_program_is_a_file_of_its_own() {
        // Hashes, so that it doesn't get smaller.
        let hashes = (0..LARGE as u32 / 32).flat_map(|n| Sha256::digest(n.to_le_bytes()));
        let large: Vec<u8> = WASM.iter().copied().chain(hashes).collect();
        let cellar = Cellar::new();
        let files: [(&str, &[u8]); 3] = [
            ("bin/large", &large),
            ("bin/small", WASM),
            ("share/data", &large[1..]),
        ];
        let keg = cellar.keg("tool", "1", &[], &files);
        fs::set_permissions(keg.join("bin/large"), PermissionsExt::from_mode(0o555)).unwrap();
        symlink("large", keg.join("bin/alias")).unwrap();
        cellar.keg("only", "1", &[], &[("lib/libonly.so", &large)]);
        let output = cellar.lay_out(&["tool", "only"], &[]).unwrap();

        let members: Vec<_> = output.members("tool").into_keys().collect();
        assert_eq!(
            members,
            ["usr/bin/alias", "usr/bin/small", "usr/share/data"]
        );
        let packed = fs::read(output.out.join("tool/usr/bin/large.zst")).unwrap();
        assert_eq!(zstd::bulk::decompress(&packed, large.len()).unwrap(), large);
        assert!(!output.out.join("only.zip").exists());
        assert_eq!(
            output.lines,
            "lazy-archive url=kandelo-lazy:programs/homebrew/only/usr/lib/libonly.so.zst base=/ \
             member=usr/lib/libonly.so format=zstd uid=0 gid=0 fmode=0644\n\
             lazy-archive url=kandelo-lazy:programs/homebrew/tool/usr/bin/large.zst base=/ \
             member=usr/bin/large format=zstd uid=0 gid=0 fmode=0755\n\
             lazy-archive url=kandelo-lazy:programs/homebrew/tool.zip base=/ uid=0 gid=0 \
             fmode_policy=preserve id=brew-tool\n"
        );
    }

    #[test]
    fn a_declaration_names_what_it_replaces() {
        let cellar = Cellar::new();
        cellar.keg(
            "tool",
            "1",
            &[],
            &[
                ("bin/tool", b"x"),
                ("share/magic/data", b"x"),
                ("share/new", b"x"),
            ],
        );
        let out = cellar.0.path().join("out");
        fs::create_dir_all(&out).unwrap();
        let set = |paths: &[&str]| paths.iter().map(|path| (*path).to_owned()).collect();
        let base = Base {
            files: set(&["/usr/bin/tool", "/usr/share/magic", "/usr/bin/kept"]),
            others: set(&["/usr/share/new"]),
            parents: HashSet::new(),
        };
        let lines = lay_out(
            &cellar.0.path().join("Cellar"),
            &["tool".into()],
            &BTreeSet::new(),
            Special::default(),
            &base,
            &out,
        )
        .unwrap();
        assert_eq!(
            lines,
            "lazy-archive url=kandelo-lazy:programs/homebrew/tool.zip base=/ uid=0 gid=0 \
             fmode_policy=preserve id=brew-tool package=homebrew \
             replaces=/usr/bin/tool,/usr/share/magic,/usr/share/new\n"
        );
    }
}
