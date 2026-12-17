//! Expand recipe-supplied trees into ordinary manifest nodes before assembly.

use super::{Content, Entry, artifact, canonical_path, valid_name};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug)]
enum Modes {
    Default,
    Executable,
    Preserve,
}

#[derive(Debug)]
enum Symlinks {
    Reject,
    Preserve,
    Dereference,
}

#[derive(Debug)]
enum Exclusion {
    Path(String),
    Descendants(String),
    Suffix(String),
}

impl Exclusion {
    fn parse(pattern: &str) -> Result<Self, String> {
        if let Some(suffix) = pattern.strip_prefix('*') {
            if suffix.len() < 2 || !suffix.starts_with('.') || suffix.contains(['/', '\\', '*']) {
                return Err(format!("invalid staged tree exclusion {pattern:?}"));
            }
            return Ok(Self::Suffix(suffix.into()));
        }
        let path = pattern.trim_end_matches('/');
        if pattern.contains('*') || pattern.len() - path.len() > 1 {
            return Err(format!("invalid staged tree exclusion {pattern:?}"));
        }
        artifact::portable(Path::new(path))?;
        if pattern.ends_with('/') {
            Ok(Self::Descendants(pattern.into()))
        } else {
            Ok(Self::Path(pattern.into()))
        }
    }

    fn matches(&self, relative: &str) -> bool {
        match self {
            Self::Path(path) => relative == path,
            Self::Descendants(prefix) => relative.starts_with(prefix),
            Self::Suffix(suffix) => relative.ends_with(suffix),
        }
    }
}

#[derive(Debug)]
pub(super) struct Declaration {
    name: String,
    relative: Option<PathBuf>,
    modes: Modes,
    symlinks: Symlinks,
    exclusions: Vec<Exclusion>,
}

impl Declaration {
    pub(super) fn parse(fields: &mut BTreeMap<&str, &str>) -> Result<Self, String> {
        let name = fields.remove("artifact").expect("checked artifact=");
        if !valid_name(name, true) {
            return Err(format!("invalid staged tree artifact name {name:?}"));
        }
        let relative = fields.remove("artifact_src").map(PathBuf::from);
        if let Some(relative) = &relative {
            artifact::portable(relative)?;
        }
        let modes = match fields.remove("tree_modes") {
            None | Some("default") => Modes::Default,
            Some("preserve-executable") => Modes::Executable,
            Some("preserve") => Modes::Preserve,
            Some(value) => return Err(format!("invalid tree_modes={value}")),
        };
        let symlinks = match fields.remove("tree_symlinks") {
            None | Some("reject") => Symlinks::Reject,
            Some("preserve") => Symlinks::Preserve,
            Some("dereference") => Symlinks::Dereference,
            Some(value) => return Err(format!("invalid tree_symlinks={value}")),
        };
        let exclusions = fields
            .remove("tree_exclude")
            .into_iter()
            .flat_map(|patterns| patterns.split(','))
            .map(Exclusion::parse)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            name: name.into(),
            relative,
            modes,
            symlinks,
            exclusions,
        })
    }

    /// The tree's declared fields for `vfs-image entries --json`.
    pub(super) fn describe(&self, out: &mut serde_json::Map<String, serde_json::Value>) {
        out.insert("artifact".into(), self.name.clone().into());
        if let Some(relative) = &self.relative {
            out.insert(
                "artifactSrc".into(),
                relative.to_string_lossy().into_owned().into(),
            );
        }
        let modes = match self.modes {
            Modes::Default => "default",
            Modes::Executable => "preserve-executable",
            Modes::Preserve => "preserve",
        };
        out.insert("treeModes".into(), modes.into());
        let symlinks = match self.symlinks {
            Symlinks::Reject => "reject",
            Symlinks::Preserve => "preserve",
            Symlinks::Dereference => "dereference",
        };
        out.insert("treeSymlinks".into(), symlinks.into());
        if !self.exclusions.is_empty() {
            let patterns = self.exclusions.iter().map(|exclusion| match exclusion {
                Exclusion::Path(path) | Exclusion::Descendants(path) => path.clone(),
                Exclusion::Suffix(suffix) => format!("*{suffix}"),
            });
            out.insert("treeExclude".into(), patterns.collect::<Vec<_>>().into());
        }
    }

    fn child_mode(&self, stat: &fs::Metadata) -> u32 {
        let mode = stat.permissions().mode();
        match self.modes {
            Modes::Preserve => mode & 0o7777,
            Modes::Executable if mode & 0o111 != 0 => 0o755,
            _ if stat.is_dir() => 0o755,
            _ => 0o644,
        }
    }
}

fn source(root: &Path, relative: Option<&Path>, directory: bool) -> Result<PathBuf, String> {
    let path = match relative {
        Some(relative) => {
            artifact::portable(relative)?;
            root.join(relative)
        }
        None => root.to_owned(),
    };
    artifact::checked_absolute(&path)?;
    let meta =
        fs::symlink_metadata(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        let expected = if directory {
            "a directory"
        } else {
            "a regular file"
        };
        return Err(format!("expected {expected} at {}", path.display()));
    }
    Ok(path)
}

#[derive(Default)]
struct Nodes {
    entries: Vec<Entry>,
    // Identical directories can be shared by staged trees. Everything else is
    // checked as an ordinary manifest path after expansion.
    directories: BTreeMap<String, (u32, u32, u32, Option<String>)>,
}

impl Nodes {
    fn push(&mut self, entry: Entry) {
        if matches!(entry.content, Content::Directory) {
            let meta = (entry.mode, entry.uid, entry.gid, entry.group.clone());
            if self.directories.get(&entry.path) == Some(&meta) {
                return;
            }
            self.directories.insert(entry.path.clone(), meta);
        }
        self.entries.push(entry);
    }
}

struct Tree<'a> {
    declaration: Declaration,
    artifact_root: &'a Path,
    entry: &'a Entry,
}

impl Tree<'_> {
    fn index(
        &self,
        source: &Path,
        guest_path: &str,
        active: &mut BTreeSet<PathBuf>,
        output: &mut Nodes,
    ) -> Result<(), String> {
        if !active.insert(source.to_owned()) {
            return Err(format!(
                "staged tree has a directory cycle at {}",
                source.display()
            ));
        }
        let error = |error| format!("{}: {error}", source.display());
        let mut children = fs::read_dir(source)
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        children.sort_by_key(fs::DirEntry::file_name);
        for child in children {
            let mut host = child.path();
            let name = child.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path in {}", source.display()))?;
            let path = format!("{}/{name}", guest_path.trim_end_matches('/'));
            if !canonical_path(&path) {
                return Err(format!("invalid staged tree guest path {path:?}"));
            }
            let relative = &path[self.entry.path.trim_end_matches('/').len() + 1..];
            if self
                .declaration
                .exclusions
                .iter()
                .any(|rule| rule.matches(relative))
            {
                continue;
            }
            let error = |error| format!("{}: {error}", child.path().display());
            let mut stat = fs::symlink_metadata(&host).map_err(error)?;
            if stat.is_symlink() && matches!(self.declaration.symlinks, Symlinks::Dereference) {
                host = host.canonicalize().map_err(error)?;
                if !host.starts_with(self.artifact_root) {
                    return Err(format!(
                        "staged symlink escapes artifact at {}",
                        child.path().display()
                    ));
                }
                stat = fs::symlink_metadata(&host).map_err(error)?;
            }
            let directory = stat.is_dir();
            let (content, mode) = if directory {
                (Content::Directory, self.declaration.child_mode(&stat))
            } else if stat.is_file() {
                (
                    Content::File(Some(host.clone())),
                    self.declaration.child_mode(&stat),
                )
            } else if stat.is_symlink() && matches!(self.declaration.symlinks, Symlinks::Preserve) {
                let target = fs::read_link(&host).map_err(error)?;
                let target = target
                    .to_str()
                    .ok_or_else(|| format!("non-UTF-8 symlink at {}", host.display()))?;
                (Content::Link(target.into()), 0o777)
            } else {
                return Err(format!("unsupported staged tree entry {}", host.display()));
            };
            output.push(Entry {
                location: format!("{} ({})", self.entry.location, child.path().display()),
                path: path.clone(),
                mode,
                uid: self.entry.uid,
                gid: self.entry.gid,
                group: self.entry.group.clone(),
                package: self.entry.package.clone(),
                id: None,
                requires: Vec::new(),
                replaces: Vec::new(),
                materialize: false,
                inheritance: None,
                chmod: false,
                content,
            });
            if directory {
                self.index(&host, &path, active, output)?;
            }
        }
        active.remove(source);
        Ok(())
    }
}

pub(super) fn bind(
    entries: Vec<Entry>,
    artifacts: &BTreeMap<String, PathBuf>,
) -> Result<Vec<Entry>, String> {
    let mut output = Nodes::default();
    for mut entry in entries {
        let location = entry.location.clone();
        let result = (|| {
            match &entry.content {
                Content::Artifact {
                    path,
                    source_path,
                    lazy_url,
                } if path
                    .to_str()
                    .is_some_and(|name| artifacts.contains_key(name)) =>
                {
                    let root = &artifacts[path.to_str().expect("matched artifact name")];
                    if lazy_url.is_some() {
                        return Err("explicit artifact bindings require an eager file".into());
                    }
                    entry.content =
                        Content::File(Some(source(root, source_path.as_deref(), false)?));
                }
                Content::Tree(_) => {
                    let Content::Tree(declaration) =
                        std::mem::replace(&mut entry.content, Content::Directory)
                    else {
                        unreachable!("matched staged tree")
                    };
                    let root = artifacts.get(&declaration.name).ok_or_else(|| {
                        format!("missing --artifact binding for {}", declaration.name)
                    })?;
                    let host = source(root, declaration.relative.as_deref(), true)?;
                    Tree {
                        artifact_root: root,
                        declaration,
                        entry: &entry,
                    }
                    .index(
                        &host,
                        &entry.path,
                        &mut BTreeSet::new(),
                        &mut output,
                    )?;
                }
                _ => {}
            }
            output.push(entry);
            Ok(())
        })();
        result.map_err(|error: String| format!("{location}: {error}"))?;
    }
    Ok(output.entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn entry(line: &str) -> Entry {
        super::super::parse_entry(line, "product line 1".into())
            .unwrap()
            .unwrap()
    }

    #[test]
    fn binds_tree_nodes_and_named_files_with_their_manifest_owners() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        fs::create_dir(root.join("share")).unwrap();
        let launcher = root.join("share/launcher");
        fs::write(&launcher, b"start").unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o751)).unwrap();
        symlink("launcher", root.join("share/alias")).unwrap();
        let artifacts = BTreeMap::from([("runtime".into(), root)]);
        let declarations = vec![
            entry(
                "/usr/share/demo d 0750 12 34 package=demo artifact=runtime artifact_src=share tree_modes=preserve-executable tree_symlinks=preserve",
            ),
            entry("/usr/bin/demo f 0755 artifact=runtime artifact_src=share/launcher package=demo"),
        ];
        let nodes = bind(declarations, &artifacts).unwrap();
        super::super::validate_manifest_entries(&nodes).unwrap();
        let find = |path| nodes.iter().find(|node| node.path == path).unwrap();
        let alias = find("/usr/share/demo/alias");
        let program = find("/usr/share/demo/launcher");
        assert!(matches!(&alias.content, Content::Link(target) if target == "launcher"));
        assert_eq!((program.mode, program.uid, program.gid), (0o755, 12, 34));
        assert_eq!(program.package.as_deref(), Some("demo"));
        assert!(
            matches!(&find("/usr/bin/demo").content, Content::File(Some(src)) if src == &launcher)
        );
        assert_eq!(find("/usr/share/demo").mode, 0o750);
    }

    #[test]
    fn exclusions_are_relative_and_checked_before_following_members() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        for dir in ["nested", "testfixture-build"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        for path in [
            "nested/.git",
            "nested/ignore.o",
            "testfixture-build/log",
            "main.test",
        ] {
            fs::write(root.join(path), b"data").unwrap();
        }
        symlink("unavailable", root.join(".git")).unwrap();
        let artifacts = BTreeMap::from([("data".into(), root)]);
        let entries = bind(
            vec![entry(
                "/var/test d 0755 artifact=data package=demo tree_exclude=.git,testfixture-build/,*.o",
            )],
            &artifacts,
        ).unwrap();
        let mut paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                "/var/test",
                "/var/test/main.test",
                "/var/test/nested",
                "/var/test/nested/.git",
                "/var/test/testfixture-build"
            ],
        );
    }

    #[test]
    fn rejects_ambiguous_exclusions() {
        for pattern in [
            "../unrelated",
            "a,,b",
            "test//",
            "*",
            "prefix*",
            "/absolute",
            "**/*.o",
        ] {
            let line =
                format!("/var/test d 0755 artifact=data package=demo tree_exclude={pattern}");
            assert!(
                super::super::parse_entry(&line, "product".into()).is_err(),
                "{pattern}"
            );
        }
    }

    #[test]
    fn rejects_bad_members_and_collisions() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        fs::create_dir(root.join("data")).unwrap();
        fs::write(root.join("data/a"), b"data").unwrap();
        let artifacts = BTreeMap::from([("data".into(), root.join("data"))]);
        let plan = "/usr/share/demo d 0755 artifact=data package=demo tree_symlinks=dereference";
        let expanded = bind(
            vec![entry(plan), entry("/usr/share/demo/a f 0644 src=other")],
            &artifacts,
        )
        .unwrap();
        assert!(super::super::validate_manifest_entries(&expanded).is_err());
        symlink(".", root.join("data/loop")).unwrap();
        assert!(
            bind(vec![entry(plan)], &artifacts)
                .err()
                .unwrap()
                .contains("cycle")
        );
        fs::remove_file(root.join("data/loop")).unwrap();
        symlink("..", root.join("data/outside")).unwrap();
        assert!(
            bind(vec![entry(plan)], &artifacts)
                .err()
                .unwrap()
                .contains("escapes")
        );
        assert!(
            super::super::parse_entry(
                "/usr/share/demo d 0755 artifact=data package=demo artifact_src=../data",
                "product".into(),
            )
            .is_err()
        );
    }
}
