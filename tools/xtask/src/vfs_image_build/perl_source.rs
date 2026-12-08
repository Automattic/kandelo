//! Project the standalone Perl image's historical stdlib subset from Perl source.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn read_children(root: &Path) -> Result<Vec<fs::DirEntry>, String> {
    let explain = |error| format!("{}: {error}", root.display());
    let mut children = fs::read_dir(root)
        .map_err(explain)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(explain)?;
    children.sort_by_key(fs::DirEntry::file_name);
    Ok(children)
}

fn include_file(name: &str) -> bool {
    let matches_library = name.starts_with("Config_")
        || [".pm", ".pl", ".ph"]
            .iter()
            .any(|suffix| name.ends_with(suffix));
    matches_library
        && !name.contains("README")
        && !name.contains("LICENSE")
        && ![
            ".t",
            ".pod",
            ".bs",
            ".o",
            ".c",
            ".h",
            ".xs",
            "Makefile",
            "Makefile.PL",
            "MANIFEST",
            "META.json",
            "META.yml",
            "Changes",
            "ChangeLog",
            "COPYING",
            ".gitignore",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

fn index(
    root: &Path,
    relative: &Path,
    selected: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> Result<(), String> {
    for child in read_children(root)? {
        let source = child.path();
        let name = child.file_name();
        let relative_path = relative.join(&name);
        let name = name
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 Perl source file at {}", source.display()))?;
        let kind = child
            .file_type()
            .map_err(|error| format!("{}: {error}", source.display()))?;
        if kind.is_dir() {
            if !matches!(
                name,
                "t" | "test"
                    | "tests"
                    | ".git"
                    | "blib"
                    | "hints"
                    | "eg"
                    | "demo"
                    | "benchmark"
                    | "benchmarks"
                    | "corpus"
                    | "xt"
            ) {
                index(&source, &relative_path, selected)?;
            }
        } else if kind.is_file() && include_file(name) {
            let mut bytes =
                fs::read(&source).map_err(|error| format!("{}: {error}", source.display()))?;
            if relative_path == Path::new("warnings.pm") {
                // This branch still uses Perl's source tree rather than the
                // installed runtime bundle. Preserve its reviewed workaround.
                const DELETE: &str = "delete @warnings::{qw(NORMAL FATAL MESSAGE LEVEL)};";
                let text = String::from_utf8_lossy(&bytes);
                if text.contains(DELETE) {
                    bytes = text
                        .replacen(DELETE, &format!("# {DELETE} # patched for wasm32"), 1)
                        .into_bytes();
                }
            }
            selected.insert(relative_path, bytes);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_perl_libraries_in_override_order_and_keeps_only_runtime_files() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        for name in ["lib/t", "cpan/Module/lib", "dist", "ext/Module/lib"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        for (path, bytes) in [
            ("lib/core.pm", "core"),
            ("lib/t/fixture.pm", "skip"),
            ("lib/Config_build.c", "skip"),
            (
                "lib/warnings.pm",
                "delete @warnings::{qw(NORMAL FATAL MESSAGE LEVEL)};",
            ),
            ("cpan/Module/lib/core.pm", "cpan"),
            ("ext/Module/lib/core.pm", "extension"),
        ] {
            fs::write(root.join(path), bytes).unwrap();
        }
        let out = root.join("out");
        run(&[root.display().to_string(), out.display().to_string()]).unwrap();
        assert_eq!(fs::read(out.join("core.pm")).unwrap(), b"extension");
        assert_eq!(
            fs::read(out.join("warnings.pm")).unwrap(),
            b"# delete @warnings::{qw(NORMAL FATAL MESSAGE LEVEL)}; # patched for wasm32"
        );
        assert!(!out.join("t").exists());
        assert!(!out.join("Config_build.c").exists());
    }
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let [source, output] = args else {
        return Err(
            "usage: xtask vfs-image prepare-perl-source <source> <output-directory>".into(),
        );
    };
    let source = Path::new(source);
    let output = Path::new(output);
    let mut selected = BTreeMap::new();
    index(&source.join("lib"), Path::new(""), &mut selected)?;
    for parent in ["cpan", "dist", "ext"] {
        for module in read_children(&source.join(parent))? {
            let library = module.path().join("lib");
            if library.is_dir() {
                index(&library, Path::new(""), &mut selected)?;
            }
        }
    }
    if selected.is_empty() {
        return Err("Perl source contains no standard library files".into());
    }
    fs::create_dir(output).map_err(|error| format!("{}: {error}", output.display()))?;
    for (relative, bytes) in &selected {
        let path = output.join(relative);
        fs::create_dir_all(path.parent().expect("staged Perl file has a parent"))
            .and_then(|()| fs::write(&path, bytes))
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    println!("Staged {} Perl standard library files", selected.len());
    Ok(())
}
