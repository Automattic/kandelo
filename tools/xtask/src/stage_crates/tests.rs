use super::*;
use crate::repo_root;
use std::collections::BTreeSet;

/// Each script of a package: its path, its text, and the package's `build.toml`.
fn recipes() -> Vec<(String, String, String)> {
    let root = repo_root();
    let listed = std::process::Command::new("git").args(["ls-files", "packages/registry"])
        .current_dir(&root).output().unwrap();
    assert!(listed.status.success(), "git ls-files: {}", String::from_utf8_lossy(&listed.stderr));
    let found: Vec<_> = String::from_utf8(listed.stdout).unwrap().lines()
        .filter(|path| path.ends_with(".sh") || path.ends_with(".py"))
        .filter_map(|path| {
            let package: Vec<&str> = path.split('/').take(3).collect();
            let inputs = fs::read_to_string(root.join(package.join("/")).join("build.toml")).ok()?;
            Some((path.to_string(), String::from_utf8_lossy(&fs::read(root.join(path)).unwrap()).into_owned(), inputs))
        })
        .collect();
    assert!(found.len() > 100, "found only {} recipes", found.len());
    found
}

/// Whether a line of a recipe copies a whole crate of the repository.
fn copies_a_crate(line: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    let copies = words.iter().any(|word| ["cp", "rsync", "tar", "ditto"].contains(word))
        || line.contains("copytree(");
    copies && words.iter().any(|word| {
        word.split_once("crates/").is_some_and(|(_, rest)| {
            !rest.trim_end_matches(['"', '\'', '/', ')', ',']).contains('/')
        })
    })
}

#[test]
fn a_line_that_copies_a_crate_is_found() {
    for line in [
        r#"cp -R "$root/crates/fork-instrument" "$src/crates/fork-instrument""#,
        r#"    cp -R "$REPO_ROOT/crates/$member" "$SRC_DIR/crates/$member""#,
        r#"shutil.copytree(root / f"crates/{member}", target)"#,
    ] {
        assert!(copies_a_crate(line), "{line}");
    }
    for line in [
        r#"cp "$repo/crates/kandelo-rustc/licenses/"* "$stage/share/licenses/rust-docs/""#,
        r#"install -m644 "$src/crates/fork-instrument-capi/include/a.h" "$out/include/""#,
        "# Build the SDK driver (crates/kandelo-cc) for wasm32-unknown-kandelo-std,",
    ] {
        assert!(!copies_a_crate(line), "{line}");
    }
}

#[test]
fn recipes_take_crates_from_cargo_and_name_them_as_inputs() {
    let mut staged = 0;
    for (name, recipe, inputs) in recipes() {
        for line in recipe.lines() {
            assert!(
                !copies_a_crate(line),
                "{name} copies a crate by hand: `{}`. Use kandelo_stage_crates \
                 (scripts/package-stage-crates.sh), which copies what Cargo needs too",
                line.trim(),
            );
            let words: Vec<&str> = line.split_whitespace().map(|word| word.trim_matches('"')).collect();
            let mut built = Vec::new();
            if let ["kandelo_stage_crates", _, crate_name, ..] = words[..] {
                staged += 1;
                built.push(crate_name);
            }
            // One of our crates, built where it is or in a copy. xtask only
            // helps with the build.
            built.extend(words.windows(2).filter(|pair| ["-p", "--package"].contains(&pair[0])).map(|pair| pair[1])
                .filter(|name| *name != "xtask" && cargo_closure_crates(&repo_root(), name).is_ok()));
            for crate_name in built {
                assert!(
                    inputs.contains(&format!("\"cargo:{crate_name}\"")),
                    "{name} builds {crate_name}, so its build.toml must name the input cargo:{crate_name}",
                );
            }
        }
    }
    assert!(staged >= 5, "found only {staged} recipes that stage crates");
}

#[test]
fn a_staged_workspace_has_every_crate_that_its_manifests_name() {
    for name in ["kandelo-cc", "kandelo-rustc", "fork-instrument", "kandelo-ffi-adapter", "kandelo-memgroup"] {
        let directory = std::env::temp_dir().join(format!("kandelo-stage-crates-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        stage(&repo_root(), name, &directory, true).unwrap();
        let workspace: toml::Value = toml::from_str(&read(&directory.join("Cargo.toml")).unwrap()).unwrap();
        assert!(workspace["workspace"]["package"]["version"].is_str() && workspace["profile"]["release"].is_table());
        let members = workspace["workspace"]["members"].as_array().unwrap();
        for member in members {
            let member = directory.join(member.as_str().unwrap());
            let text = read(&member.join("Cargo.toml")).unwrap();
            assert!(!text.contains("dev-dependencies]"), "{name}: {}", member.display());
            let manifest: toml::Value = toml::from_str(&text).unwrap();
            let mut paths = BTreeSet::new();
            dependency_paths(&manifest, &mut paths);
            for path in paths {
                let dependency = member.join(&path).join("Cargo.toml");
                assert!(dependency.is_file(), "{name}: {} needs {path}, which is not staged", member.display());
            }
        }
        fs::remove_dir_all(&directory).unwrap();
    }
}

/// The paths of all dependencies, whatever their kind and condition.
fn dependency_paths(value: &toml::Value, paths: &mut BTreeSet<String>) {
    let Some(table) = value.as_table() else { return };
    for (key, value) in table {
        if key == "dependencies" || key == "build-dependencies" {
            paths.extend(value.as_table().into_iter().flatten()
                .filter_map(|(_, dependency)| dependency.get("path")?.as_str().map(String::from)));
        } else {
            dependency_paths(value, paths);
        }
    }
}

#[test]
fn the_kernel_package_names_every_crate_that_the_kernel_embeds() {
    // The kernel's build script builds these crates as Wasm modules. They
    // are no dependencies of the kernel crate, so `cargo:kandelo` leaves
    // them out, and a change in one that is not named here would leave an
    // old kernel in the cache.
    let root = repo_root();
    let read = |path: &str| fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let inputs = read("packages/registry/kernel/build.toml");
    let mut embedded = 0;
    for (path, field, prefix) in [
        ("crates/kernel/build/private_module.rs", "    package: \"", ""),
        ("crates/kernel/build/program_module.rs", "    name: \"", "kandelo-"),
    ] {
        for name in read(path).lines().filter_map(|line| line.strip_prefix(field)?.strip_suffix("\",")) {
            embedded += 1;
            assert!(
                inputs.contains(&format!("\"cargo:{prefix}{name}\"")),
                "packages/registry/kernel/build.toml does not name cargo:{prefix}{name}, which {path} embeds",
            );
        }
    }
    assert!(embedded >= 6, "found only {embedded} embedded modules");
}
