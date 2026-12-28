//! `xtask vfs-image entries`: a manifest's parsed, validated declarations as
//! JSON.
//!
//! Rust is the only reader of `.kandelo-manifest` files. A build step that
//! needs manifest data outside the image builder -- a recipe listing the
//! programs a stage installs, a page that needs a product's writable
//! directories -- asks this command instead of parsing the grammar again, so
//! a manifest cannot mean one thing to the builder and another to its
//! neighbour.
//!
//! The output reports what the builder's parser accepted, after the checks
//! that need nothing but the manifest: field syntax, duplicate paths, and
//! paths below a non-directory within each stage. Checks that need the
//! build's inputs -- a base image, `--artifact` bindings, archive contents,
//! source files -- still happen when the image is built.

use super::{Content, Entry, inherit, read_entries, read_sectioned_manifest};
use serde_json::{Map, Value, json};
use std::path::Path;

const USAGE: &str = "usage: xtask vfs-image entries <manifest> [--section <name>|--section '*'] --json\n\
       xtask vfs-image entries <manifest>[#<section>] <manifest>[#<section>]... --json\n\
Prints the manifest's parsed and validated declarations as JSON.\n\
Without --section, every declaration in the file is one stage; '# @section'\n\
headings are comments and '# @include' lines are refused.\n\
--section <name> selects one stage of a sectioned manifest.\n\
--section '*' reports every stage in order, with '# @include' stages resolved.\n\
Several manifests, each optionally narrowed to one section with #<section>,\n\
are read in order and validated as one set, as a build combines fragments.";

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if args.iter().any(|arg| arg == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let mut manifests = Vec::new();
    let mut section = None;
    let mut json = false;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--json" if !json => json = true,
            "--section" if section.is_none() => {
                section = Some(args.next().ok_or("--section requires a value")?);
            }
            _ if arg.starts_with('-') => {
                return Err(format!("unknown or repeated option {arg}\n{USAGE}"));
            }
            _ => manifests.push(arg),
        }
    }
    if !json {
        // JSON is the only format, and the flag says so at the call site: a
        // reader of a build script should not have to know the default.
        return Err(format!("--json is required\n{USAGE}"));
    }
    let report = match manifests[..] {
        [] => return Err(USAGE.into()),
        [manifest] if !manifest.contains('#') => report(manifest, section)?,
        _ if section.is_some() => {
            return Err(format!(
                "--section reads one manifest; use <manifest>#<section>\n{USAGE}"
            ));
        }
        _ => report_together(&manifests)?,
    };
    crate::vfs_image_describe::print_stdout(&format!(
        "{}\n",
        serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?
    ))
}

/// The JSON report for one manifest; split from [`run`] for tests.
pub(crate) fn report(manifest: &str, section: Option<&str>) -> Result<Value, String> {
    let stages = match section {
        Some("*") => read_sectioned_manifest(Path::new(manifest))?,
        Some(name) => vec![(name.to_owned(), read_entries(manifest, Some(name))?)],
        None => vec![(String::new(), read_entries(manifest, None)?)],
    };
    for (_, entries) in &stages {
        super::validate_manifest_entries(entries)?;
    }
    let stages = stages
        .into_iter()
        .map(|(name, entries)| {
            let entries = entries
                .iter()
                .map(describe)
                .collect::<Result<Vec<_>, _>>()?;
            Ok((name, entries))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(match section {
        Some("*") => json!({
            "manifest": manifest,
            "stages": stages
                .into_iter()
                .map(|(name, entries)| json!({ "name": name, "entries": entries }))
                .collect::<Vec<_>>(),
        }),
        Some(name) => json!({
            "manifest": manifest,
            "section": name,
            "entries": stages.into_iter().next().map(|(_, entries)| entries),
        }),
        None => json!({
            "manifest": manifest,
            "entries": stages.into_iter().next().map(|(_, entries)| entries),
        }),
    })
}

/// Several manifests or sections read as one set: what a build sees when it
/// combines fragments, so a path declared twice across them is refused.
pub(crate) fn report_together(specs: &[&str]) -> Result<Value, String> {
    let mut entries = Vec::new();
    for spec in specs {
        let (path, section) = match spec.split_once('#') {
            Some((_, "*")) => return Err(format!("{spec}: '#*' reports stages; pass it alone")),
            Some((path, section)) => (path, Some(section)),
            None => (*spec, None),
        };
        entries.extend(read_entries(path, section)?);
    }
    super::validate_manifest_entries(&entries)?;
    Ok(json!({
        "manifests": specs,
        "entries": entries.iter().map(describe).collect::<Result<Vec<_>, _>>()?,
    }))
}

/// One declaration. Field names are the manifest's keys in camelCase; modes
/// are numbers, so `0755` reads back as `493`.
fn describe(entry: &Entry) -> Result<Value, String> {
    let mut out = Map::new();
    let kind = match &entry.content {
        Content::Archive(archive) if archive.lazy_url().is_some() => "lazy-archive",
        Content::Archive(_) => "archive",
        Content::ImageCopy(_) => "copy",
        Content::Remove => "remove",
        Content::RetireArchive(_) => "replace-archive",
        _ => "node",
    };
    out.insert("kind".into(), kind.into());
    out.insert("location".into(), entry.location.clone().into());
    match &entry.content {
        Content::Archive(archive) => archive.describe(&mut out),
        Content::RetireArchive(url) => {
            out.insert("url".into(), url.clone().into());
        }
        Content::ImageCopy(copy) => {
            out.insert("path".into(), entry.path.clone().into());
            copy.describe(&mut out);
        }
        Content::Remove => {
            out.insert("path".into(), entry.path.clone().into());
        }
        content => {
            let node_type = match content {
                Content::Directory | Content::Tree(_) => "d",
                Content::Link(_) => "l",
                _ => "f",
            };
            out.insert("path".into(), entry.path.clone().into());
            out.insert("type".into(), node_type.into());
            out.insert("mode".into(), entry.mode.into());
            out.insert("uid".into(), entry.uid.into());
            out.insert("gid".into(), entry.gid.into());
            describe_content(content, &mut out)
                .map_err(|error| format!("{}: {error}", entry.location))?;
        }
    }
    let optional = [
        ("group", entry.group.as_ref()),
        ("package", entry.package.as_ref()),
        ("id", entry.id.as_ref()),
    ];
    for (key, value) in optional {
        if let Some(value) = value {
            out.insert(key.into(), value.clone().into());
        }
    }
    if !entry.requires.is_empty() {
        out.insert("requires".into(), entry.requires.clone().into());
    }
    if !entry.replaces.is_empty() {
        out.insert("replaces".into(), entry.replaces.clone().into());
    }
    if entry.materialize {
        out.insert("materialize".into(), "in-place".into());
    }
    if let Some(rule) = &entry.inheritance {
        let rule = match rule {
            inherit::File::Required => "required".to_owned(),
            inherit::File::Prefer => "prefer".to_owned(),
            inherit::File::Set(name) => format!("set:{name}"),
        };
        out.insert("inherit".into(), rule.into());
    }
    if entry.chmod {
        out.insert("chmod".into(), "always".into());
    }
    Ok(Value::Object(out))
}

fn describe_content(content: &Content, out: &mut Map<String, Value>) -> Result<(), String> {
    match content {
        Content::Directory => {}
        Content::Tree(tree) => tree.describe(out),
        Content::File(src) => {
            if let Some(src) = src {
                out.insert("src".into(), src.to_string_lossy().into_owned().into());
            }
        }
        Content::Artifact {
            path,
            source_path,
            lazy_url,
        } => {
            out.insert(
                "artifact".into(),
                path.to_string_lossy().into_owned().into(),
            );
            if let Some(source) = source_path {
                out.insert(
                    "artifactSrc".into(),
                    source.to_string_lossy().into_owned().into(),
                );
            }
            if let Some(url) = lazy_url {
                out.insert("lazyUrl".into(), url.clone().into());
            }
        }
        Content::Lazy { url, size, digest } => {
            out.insert("lazyUrl".into(), url.clone().into());
            out.insert("lazySize".into(), (*size).into());
            if let Some(digest) = digest {
                let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                out.insert("lazySha256".into(), hex.into());
            }
        }
        Content::ArchiveMemberMetadata { url } => {
            out.insert("archiveMember".into(), url.clone().into());
        }
        Content::Link(target) => {
            out.insert("target".into(), target.clone().into());
        }
        // Built from other declarations during composition, never parsed.
        Content::ImportedDirectory
        | Content::Generated(_)
        | Content::Copied(_)
        | Content::InheritedLazy { .. }
        | Content::InheritedResident
        | Content::Archive(_)
        | Content::ImageCopy(_)
        | Content::Remove
        | Content::RetireArchive(_) => {
            return Err("declaration has no manifest spelling".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, name: &str, text: &str) -> String {
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    }

    #[test]
    fn reports_each_directive_with_its_declared_fields() {
        let dir = tempfile::tempdir().unwrap();
        let digest = "ab".repeat(32);
        let manifest = write(
            dir.path(),
            "image.kandelo-manifest",
            &format!(
                "/etc d 0755\n\
                 /home/maker d 0700 1000 1000 package=shell\n\
                 /etc/passwd f 0644 src=images/rootfs/etc/passwd # comment\n\
                 /bin/sh l 0777 target=/usr/bin/dash\n\
                 /usr/bin/su f 4755 lazy_url=kandelo-lazy:su.wasm lazy_size=9 lazy_sha256={digest}\n\
                 /usr/bin/tool f 0755 artifact=programs/tool.wasm lazy_url=kandelo-lazy:tool.wasm package=tool requires=shell\n\
                 archive url=runtime.zip base=/usr fmode=0644 dmode=0755 uid=2 gid=3\n\
                 lazy-archive url=kandelo-lazy:man.zip base=/usr/share/man package=man\n"
            ),
        );
        let report = report(&manifest, None).unwrap();
        let entries = report["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 8);
        assert_eq!(
            entries[1],
            json!({
                "kind": "node", "location": format!("{manifest} line 2"),
                "path": "/home/maker", "type": "d", "mode": 0o700,
                "uid": 1000, "gid": 1000, "package": "shell",
            })
        );
        assert_eq!(entries[2]["src"], "images/rootfs/etc/passwd");
        assert_eq!(entries[3]["target"], "/usr/bin/dash");
        assert_eq!(entries[3]["type"], "l");
        assert_eq!(entries[4]["lazySha256"], digest.as_str());
        assert_eq!(entries[4]["lazySize"], 9);
        assert_eq!(entries[4]["mode"], 0o4755);
        assert_eq!(entries[5]["artifact"], "programs/tool.wasm");
        assert_eq!(entries[5]["requires"], json!(["shell"]));
        assert_eq!(
            entries[6],
            json!({
                "kind": "archive", "location": format!("{manifest} line 7"),
                "url": "runtime.zip", "base": "/usr", "fmode": 0o644,
                "dmode": 0o755, "fmodePolicy": "fixed", "uid": 2, "gid": 3,
            })
        );
        assert_eq!(entries[7]["kind"], "lazy-archive");
        assert_eq!(entries[7]["format"], "zip");
        // The resolver path a lazy archive is indexed from: its address
        // without the scheme, when it declares no src=.
        assert_eq!(entries[7]["artifact"], "man.zip");
        assert!(entries[6].get("artifact").is_none());
        assert_eq!(entries[7]["package"], "man");
    }

    #[test]
    fn reports_overlay_directives_without_judging_their_base() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = write(
            dir.path(),
            "overlay.kandelo-manifest",
            "# @section base\n\
             /srv d 0755 chmod=always\n\
             /srv/www d 0755 artifact=SITE tree_modes=preserve tree_exclude=cache/,*.log package=site\n\
             /etc/app.conf f 0644 src=app.conf inherit=prefer\n\
             /etc/new.conf f 0644 src=new.conf replaces=/etc/old.conf\n\
             remove /etc/obsolete package=site\n\
             replace-archive kandelo-lazy:old.zip\n\
             copy /opt/tool image=COMPONENT src=/usr/bin/tool type=f package=site\n",
        );
        let report = report(&manifest, Some("base")).unwrap();
        assert_eq!(report["section"], "base");
        let entries = report["entries"].as_array().unwrap();
        assert_eq!(entries[0]["chmod"], "always");
        assert_eq!(entries[1]["artifact"], "SITE");
        assert_eq!(entries[1]["treeModes"], "preserve");
        assert_eq!(entries[1]["treeSymlinks"], "reject");
        assert_eq!(entries[1]["treeExclude"], json!(["cache/", "*.log"]));
        assert_eq!(entries[2]["inherit"], "prefer");
        assert_eq!(entries[3]["replaces"], json!(["/etc/old.conf"]));
        assert_eq!(
            entries[4],
            json!({
                "kind": "remove", "location": format!("{manifest} line 6"),
                "path": "/etc/obsolete", "package": "site",
            })
        );
        assert_eq!(entries[5]["kind"], "replace-archive");
        assert_eq!(entries[5]["url"], "kandelo-lazy:old.zip");
        assert_eq!(entries[6]["kind"], "copy");
        assert_eq!(entries[6]["image"], "COMPONENT");
        assert_eq!(entries[6]["type"], "f");
    }

    #[test]
    fn reports_every_stage_with_includes_resolved() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "shared.kandelo-manifest",
            "# @section users\n/home/maker d 0755 1000 1000\n# @section other\n/other d 0755\n",
        );
        let manifest = write(
            dir.path(),
            "product.kandelo-manifest",
            "# @section first\n/srv d 0755\n\
             # @include shared.kandelo-manifest#users\n\
             # @section last\n/srv d 0750\n",
        );
        let stages_report = report(&manifest, Some("*")).unwrap();
        let stages = stages_report["stages"].as_array().unwrap();
        let names: Vec<_> = stages.iter().map(|stage| stage["name"].clone()).collect();
        assert_eq!(names, ["first", "shared.kandelo-manifest#users", "last"]);
        assert_eq!(stages[1]["entries"][0]["path"], "/home/maker");
        // The same path in two stages is an overlay replacing it, not a
        // duplicate; it is still a duplicate within one stage.
        assert_eq!(stages[2]["entries"][0]["mode"], 0o750);
        let Err(error) = report(&manifest, None) else {
            panic!("an include read as one stage was accepted");
        };
        assert!(
            error.contains("# @include") || error.contains("--base"),
            "{error}"
        );
    }

    #[test]
    fn validates_several_sections_and_files_as_one_set() {
        let dir = tempfile::tempdir().unwrap();
        let shell = write(
            dir.path(),
            "shell.kandelo-manifest",
            "# @section programs\n/bin/tool f 0755\n# @section dev\n/bin/cc f 0755\n",
        );
        let aliases = write(
            dir.path(),
            "aliases.kandelo-manifest",
            "# @section aliases\n/bin/cc2 l 0777 target=/bin/cc\n",
        );
        let specs = [
            format!("{shell}#programs"),
            format!("{shell}#dev"),
            format!("{aliases}#aliases"),
        ];
        let specs: Vec<&str> = specs.iter().map(String::as_str).collect();
        let together = report_together(&specs).unwrap();
        let paths: Vec<_> = together["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].clone())
            .collect();
        assert_eq!(paths, ["/bin/tool", "/bin/cc", "/bin/cc2"]);

        // Each section alone is valid; together they declare /bin/tool twice.
        let clash = write(
            dir.path(),
            "clash.kandelo-manifest",
            "# @section a\n/bin/tool f 0755\n# @section b\n/bin/tool f 0700\n",
        );
        let specs = [format!("{clash}#a"), format!("{clash}#b")];
        let specs: Vec<&str> = specs.iter().map(String::as_str).collect();
        let error = report_together(&specs).unwrap_err();
        assert!(error.contains("duplicate path"), "{error}");
        let error = report_together(&[&format!("{shell}#*")]).unwrap_err();
        assert!(error.contains("pass it alone"), "{error}");
    }

    #[test]
    fn refuses_what_the_builder_refuses() {
        let dir = tempfile::tempdir().unwrap();
        for (text, expected) in [
            ("/etc d 0755\n/etc d 0700\n", "duplicate path"),
            (
                "/bin l 0777 target=/usr/bin\n/bin/sh f 0755\n",
                "descends through non-directory",
            ),
            (
                "/dev/null c 0666 major=1 minor=3\n",
                "unsupported node type",
            ),
            ("relative d 0755\n", "canonical absolute POSIX path"),
            ("/a//b d 0755\n", "canonical absolute POSIX path"),
            ("/x f 0644 bogus=1\n", "unsupported field"),
        ] {
            let manifest = write(dir.path(), "bad.kandelo-manifest", text);
            let error = report(&manifest, None).unwrap_err();
            assert!(error.contains(expected), "{text:?}: {error}");
            assert!(error.contains(&manifest), "{error}");
        }
        let manifest = write(
            dir.path(),
            "one.kandelo-manifest",
            "# @section a\n/x d 0755\n",
        );
        let error = report(&manifest, Some("b")).unwrap_err();
        assert!(error.contains("missing section b"), "{error}");
    }
}
