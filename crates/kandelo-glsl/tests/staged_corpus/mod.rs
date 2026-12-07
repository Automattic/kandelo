//! The staged dEQP GLES 2 shader corpus, shared by the corpus test and
//! the glslang oracle. See `tests/deqp_corpus.rs` for how it is staged.

use std::path::{Path, PathBuf};

use crate::shader_library::{self, Case};

pub const CORPUS_ENV: &str = "KANDELO_DEQP_GLSL_CORPUS";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn stage_command() -> String {
    format!(
        "scripts/dev-shell.sh cargo run -q -p xtask --target \"$(rustc -vV | awk '/^host/ {{print $2}}')\" \
         -- deqp-glsl-corpus target/deqp-glsl-corpus, then run the test with \
         {CORPUS_ENV}=target/deqp-glsl-corpus set inside the dev shell"
    )
}

/// The `[source]` url and sha256 of the graphics-cts package, read with a
/// line scan (the test has no TOML dependency).
fn pinned_source() -> (String, String) {
    let path = repo_root().join("packages/registry/graphics-cts/package.toml");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut in_source = false;
    let (mut url, mut sha) = (None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_source = line == "[source]";
            continue;
        }
        if !in_source {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let value = value.trim().trim_matches('"').to_string();
            match key.trim() {
                "url" => url = Some(value),
                "sha256" => sha = Some(value),
                _ => {}
            }
        }
    }
    (
        url.expect("graphics-cts [source].url"),
        sha.expect("graphics-cts [source].sha256"),
    )
}

/// The corpus directory, checked against the pinned source.
pub fn corpus_dir() -> PathBuf {
    let Some(value) = std::env::var_os(CORPUS_ENV) else {
        panic!(
            "{CORPUS_ENV} is not set. Stage the dEQP shader corpus: {}",
            stage_command()
        );
    };
    let mut dir = PathBuf::from(value);
    if dir.is_relative() {
        dir = repo_root().join(dir);
    }
    if !dir.is_dir() {
        panic!(
            "{CORPUS_ENV}={} is not a directory. Stage the dEQP shader corpus: {}",
            dir.display(),
            stage_command()
        );
    }
    let stamp_path = dir.join("SOURCE");
    let stamp = std::fs::read_to_string(&stamp_path).unwrap_or_else(|e| {
        panic!(
            "read {}: {e}. Restage the corpus: {}",
            stamp_path.display(),
            stage_command()
        )
    });
    let (url, sha) = pinned_source();
    let expected = format!("url = {url}\nsha256 = {sha}\n");
    if stamp != expected {
        panic!(
            "{} was staged from a different source than graphics-cts pins:\n{stamp}\nexpected:\n{expected}\
             Restage the corpus: {}",
            dir.display(),
            stage_command()
        );
    }
    dir
}

/// The staged corpus at the pinned revision.
pub const CORPUS_FILES: usize = 19;
pub const CORPUS_CASES: usize = 2793;

/// Every `.test` file of the staged corpus, by stem, with its cases.
pub fn corpus() -> Vec<(String, Vec<Case>)> {
    let dir = corpus_dir();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "test"))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "{} holds no .test files. Restage: {}",
        dir.display(),
        stage_command()
    );
    files
        .iter()
        .map(|path| {
            let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            let cases = shader_library::parse_file(&stem, &text).unwrap_or_else(|e| panic!("{e}"));
            (stem, cases)
        })
        .collect()
}
