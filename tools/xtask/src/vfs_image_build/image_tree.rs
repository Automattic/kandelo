//! Expand declared copies from a verified component disk as ordinary nodes.

use super::image_file::{ImageFile, Spool};
use super::{Content, Entry, canonical_path, edit, parse_replacements, valid_name};
use runtime_core::rootfs;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use wasm_posix_shared::platform_limits::{NAME_MAX_BYTES, PATH_MAX_BYTES};
use wasm_posix_shared::{WasmStat, mode};

#[derive(Debug)]
pub(super) struct Declaration {
    artifact: String,
    source: String,
    pub(super) directory: bool,
}

impl Declaration {
    /// The copy's declared fields for `vfs-image entries --json`.
    pub(super) fn describe(&self, out: &mut serde_json::Map<String, serde_json::Value>) {
        out.insert("image".into(), self.artifact.clone().into());
        out.insert("src".into(), self.source.clone().into());
        out.insert("type".into(), if self.directory { "d" } else { "f" }.into());
    }
}

pub(super) fn parse<'a>(
    mut words: impl Iterator<Item = &'a str>,
    location: &str,
) -> Result<Entry, String> {
    let path = words
        .next()
        .filter(|path| *path != "/" && canonical_path(path))
        .ok_or("copy requires a canonical destination below /")?;
    let mut fields = BTreeMap::new();
    for field in words {
        let (key, value) = field.split_once('=').ok_or("copy expects key=value")?;
        if fields.insert(key, value).is_some() {
            return Err(format!("duplicate copy field {key:?}"));
        }
    }
    let artifact = fields
        .remove("image")
        .filter(|name| valid_name(name, true))
        .ok_or("copy requires image=<artifact>")?;
    let source = fields
        .remove("src")
        .filter(|path| *path != "/" && canonical_path(path))
        .ok_or("copy requires a canonical src= path below /")?;
    let directory = match fields.remove("type") {
        Some("d") => true,
        Some("f") => false,
        _ => return Err("copy requires type=f or type=d".into()),
    };
    let package = fields
        .remove("package")
        .filter(|name| valid_name(name, false))
        .ok_or("copy requires package=<owner>")?;
    let replaces = fields
        .remove("replaces")
        .map(parse_replacements)
        .transpose()?
        .unwrap_or_default();
    if let Some(key) = fields.keys().next() {
        return Err(format!("unsupported copy field {key:?}"));
    }
    Ok(Entry {
        location: location.into(),
        path: path.into(),
        mode: 0,
        uid: 0,
        gid: 0,
        group: None,
        package: Some(package.into()),
        id: None,
        requires: Vec::new(),
        replaces,
        materialize: false,
        inheritance: None,
        chmod: false,
        content: Content::ImageCopy(Declaration {
            artifact: artifact.into(),
            source: source.into(),
            directory,
        }),
    })
}

pub(super) fn bind(
    entries: Vec<Entry>,
    artifacts: &BTreeMap<String, PathBuf>,
) -> Result<Vec<Entry>, String> {
    if !entries
        .iter()
        .any(|entry| matches!(entry.content, Content::ImageCopy(_)))
    {
        return Ok(entries);
    }
    let result = bind_copies(entries, artifacts);
    rootfs::reset();
    result
}

fn bind_copies(
    entries: Vec<Entry>,
    artifacts: &BTreeMap<String, PathBuf>,
) -> Result<Vec<Entry>, String> {
    let mut bound = Vec::new();
    let mut previous = None::<&Path>;
    let mut spool = Spool::create()?;
    for entry in entries {
        let Content::ImageCopy(declaration) = &entry.content else {
            bound.push(entry);
            continue;
        };
        let result = (|| {
            let input = artifacts.get(&declaration.artifact).ok_or_else(|| {
                format!("missing --artifact binding for {}", declaration.artifact)
            })?;
            if previous != Some(input.as_path()) {
                rootfs::reset();
                rootfs::open_image(ImageFile::open(input)?.storage())
                    .map_err(|error| format!("load component {}: {error:?}", input.display()))?;
                previous = Some(input.as_path());
            }
            for (end, _) in declaration.source.match_indices('/').skip(1) {
                let ancestor = &declaration.source[..end];
                if stat(ancestor)?.st_mode & mode::S_IFMT != mode::S_IFDIR {
                    return Err(format!(
                        "component path descends through non-directory {ancestor:?}"
                    ));
                }
            }
            let expected = if declaration.directory {
                mode::S_IFDIR
            } else {
                mode::S_IFREG
            };
            if stat(&declaration.source)?.st_mode & mode::S_IFMT != expected {
                return Err(format!(
                    "component entry has the wrong type at {:?}",
                    declaration.source
                ));
            }
            let first = bound.len();
            copy_tree(&entry, &declaration.source, &entry.path, &mut spool, &mut bound)?;
            for path in &entry.replaces {
                if !bound[first..]
                    .iter()
                    .any(|node| &node.path == path && !node.content.is_directory())
                {
                    return Err(format!(
                        "copy replaces= names no copied file or symlink at {path:?}"
                    ));
                }
            }
            Ok(())
        })();
        result.map_err(|error: String| format!("{}: {error}", entry.location))?;
    }
    Ok(bound)
}

fn stat(path: &str) -> Result<WasmStat, String> {
    rootfs::lstat(path.as_bytes()).map_err(|error| format!("stat component {path:?}: {error:?}"))
}

fn children(path: &str) -> Result<Vec<String>, String> {
    let error = |cause| format!("read component directory {path:?}: {cause:?}");
    let handle = rootfs::opendir(path.as_bytes()).map_err(error)?;
    let list = || {
        let mut buffer = [0; NAME_MAX_BYTES];
        let mut names = Vec::new();
        while let Some((_, _, length)) = rootfs::readdir(handle, &mut buffer).map_err(error)? {
            let name = std::str::from_utf8(&buffer[..length])
                .map_err(|_| format!("component directory {path:?} has a non-UTF-8 name"))?;
            if matches!(name, "." | "..") {
                continue;
            }
            if name.is_empty() || name.contains(['/', '\\', '\0']) {
                return Err(format!("invalid component name {name:?} in {path:?}"));
            }
            names.push(name.to_owned());
        }
        Ok(names)
    };
    let result = list();
    rootfs::closedir(handle).map_err(error)?;
    result
}

fn copy_tree(
    entry: &Entry,
    source: &str,
    target: &str,
    spool: &mut Spool,
    bound: &mut Vec<Entry>,
) -> Result<(), String> {
    let stat = stat(source)?;
    let content = match stat.st_mode & mode::S_IFMT {
        mode::S_IFDIR => Content::ImportedDirectory,
        mode::S_IFREG => {
            let start = spool.length();
            edit::read_resident_parts(source, u64::MAX, |bytes| {
                spool.add(bytes).map_err(|error| format!("copy component file: {error}"))
            })?;
            Content::Copied(spool.since(start))
        }
        mode::S_IFLNK => {
            let mut bytes = [0; PATH_MAX_BYTES];
            let length = rootfs::readlink(source.as_bytes(), &mut bytes)
                .map_err(|error| format!("read component symlink {source:?}: {error:?}"))?;
            let target = std::str::from_utf8(&bytes[..length])
                .map_err(|_| format!("component symlink {source:?} is not UTF-8"))?;
            Content::Link(target.into())
        }
        _ => return Err(format!("unsupported component entry {source:?}")),
    };
    let directory = content.is_directory();
    bound.push(Entry {
        location: entry.location.clone(),
        path: target.into(),
        mode: stat.st_mode & 0o7777,
        uid: stat.st_uid,
        gid: stat.st_gid,
        group: None,
        package: entry.package.clone(),
        id: None,
        requires: Vec::new(),
        replaces: entry
            .replaces
            .iter()
            .filter(|path| path.as_str() == target)
            .cloned()
            .collect(),
        materialize: false,
        inheritance: None,
        chmod: directory,
        content,
    });
    if directory {
        for child in children(source)? {
            copy_tree(
                entry,
                &format!("{source}/{child}"),
                &format!("{target}/{child}"),
                spool,
                bound,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn copies_resident_trees_and_rejects_deferred_files_and_wrong_types() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let component = root.join("component.kandelo-disk");
        fs::write(root.join("file"), b"exact payload").unwrap();
        let file = |line| {
            super::super::parse_entry(line, "fixture".into())
                .unwrap()
                .unwrap()
        };
        let entries = [
            file("/tree d 0770 123 456"),
            file("/tree/program f 0750 456 123 src=file"),
            file("/tree/alias l 0777 target=program"),
            file("/lazy f 0755 lazy_url=kandelo-lazy:program lazy_size=4"),
        ];
        fs::write(
            &component,
            super::super::build(&entries, root, root, 4 << 20, 0, b"").unwrap(),
        )
        .unwrap();
        let bindings = BTreeMap::from([("sample".into(), component)]);
        let apply = |line| bind(vec![file(line)], &bindings);
        let nodes =
            apply("copy /new type=d src=/tree image=sample package=tools replaces=/new/program")
                .unwrap();
        assert_eq!(nodes.len(), 3);
        let find = |path| nodes.iter().find(|node| node.path == path).unwrap();
        let directory = find("/new");
        assert_eq!(
            (directory.mode, directory.uid, directory.gid),
            (0o770, 123, 456)
        );
        let program = find("/new/program");
        assert_eq!((program.mode, program.uid, program.gid), (0o750, 456, 123));
        assert_eq!(program.replaces, ["/new/program"]);
        assert!(matches!(&program.content, Content::Copied(bytes) if std::io::read_to_string(bytes.clone()).unwrap() == "exact payload"));
        assert!(
            matches!(&find("/new/alias").content, Content::Link(target) if target == "program")
        );
        assert!(apply("copy /new type=f src=/tree image=sample package=tools").is_err());
        assert!(apply("copy /new type=f src=/lazy image=sample package=tools").is_err());
        assert!(
            apply("copy /new type=d src=/tree image=sample package=tools replaces=/typo").is_err()
        );
        assert!(apply("copy /new type=f src=/tree/program image=missing package=tools").is_err());
    }
}
