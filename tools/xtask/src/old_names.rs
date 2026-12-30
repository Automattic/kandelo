//! The names from before the project was called Kandelo.
//!
//! There are no aliases for them. A recipe from outside this repository that
//! still reads an old variable would get an empty value and might build
//! something wrong, so the resolver refuses it and says what to write.
use std::path::{Path, PathBuf};

/// What an old name begins with, and what the new one begins with. In two
/// parts, so that a search for the old names finds no line here.
const PREFIXES: [(&str, &str); 3] = [
    (concat!("WASM_", "POSIX_"), "KANDELO_"),
    (concat!("wasm32", "posix"), "wasm32-kandelo"),
    (concat!("wasm64", "posix"), "wasm64-kandelo"),
];

fn is_name(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// The old names in `line`, each with its new one.
fn in_line(line: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for (old, new) in PREFIXES {
        for (start, _) in line.match_indices(old) {
            if line[..start].chars().next_back().is_some_and(is_name) {
                continue;
            }
            let rest = &line[start + old.len()..];
            let more = &rest[..rest.find(|c| !is_name(c)).unwrap_or(rest.len())];
            found.push((format!("{old}{more}"), format!("{new}{more}")));
        }
    }
    found
}

/// Refuse a command whose caller sets a variable by its old name.
pub(crate) fn check_environment() -> Result<(), String> {
    check_variables(std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()))
}

fn check_variables(names: impl Iterator<Item = String>) -> Result<(), String> {
    let mut old: Vec<String> = names
        .filter_map(|name| {
            let rest = name.strip_prefix(PREFIXES[0].0)?;
            Some(format!("{name} is now {}{rest}", PREFIXES[0].1))
        })
        .collect();
    if old.is_empty() {
        return Ok(());
    }
    old.sort();
    Err(format!("the environment has variables with old names: {}", old.join(", ")))
}

/// Refuse a recipe that uses an old name in one of `inputs`: its script, and
/// the files and directories it declares.
pub(crate) fn check_recipe(inputs: &[PathBuf]) -> Result<(), String> {
    let mut old = Vec::new();
    for input in inputs {
        scan(input, &mut old)?;
    }
    if old.is_empty() {
        return Ok(());
    }
    old.sort();
    old.dedup();
    Err(format!("the recipe uses old names:\n  {}", old.join("\n  ")))
}

fn scan(path: &Path, old: &mut Vec<String>) -> Result<(), String> {
    let fail = |error: std::io::Error| format!("read {}: {error}", path.display());
    let kind = std::fs::symlink_metadata(path).map_err(fail)?.file_type();
    if kind.is_dir() {
        for entry in std::fs::read_dir(path).map_err(fail)? {
            scan(&entry.map_err(fail)?.path(), old)?;
        }
    } else if kind.is_file() {
        let bytes = std::fs::read(path).map_err(fail)?;
        for (index, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            for (name, new) in in_line(line) {
                old.push(format!("{}:{}: {name} is now {new}", path.display(), index + 1));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recipe_with_an_old_name_is_refused_with_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("build.sh");
        let old = PREFIXES[0].0;
        std::fs::write(&script, format!("set -e\ncp a \"${old}DEP_OUT_DIR\"\n")).unwrap();
        let error = check_recipe(&[dir.path().to_path_buf()]).unwrap_err();
        assert!(error.contains(&format!("build.sh:2: {old}DEP_OUT_DIR is now KANDELO_DEP_OUT_DIR")), "{error}");

        std::fs::write(&script, format!("{}-cc a.c\n", PREFIXES[2].0)).unwrap();
        let error = check_recipe(&[script.clone()]).unwrap_err();
        assert!(error.contains("build.sh:1:") && error.contains("is now wasm64-kandelo"), "{error}");

        std::fs::write(&script, "wasm32-kandelo-cc a.c -o \"$KANDELO_DEP_OUT_DIR/a\"\n").unwrap();
        assert_eq!(check_recipe(&[script]), Ok(()));
    }

    #[test]
    fn a_variable_with_an_old_name_is_refused() {
        let names = |name: &str| std::iter::once(name.to_string());
        let error = check_variables(names(&format!("{}BUILD_JOBS", PREFIXES[0].0))).unwrap_err();
        assert!(error.contains("is now KANDELO_BUILD_JOBS"), "{error}");
        assert_eq!(check_variables(names("KANDELO_BUILD_JOBS")), Ok(()));
    }
}
