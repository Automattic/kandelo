//! glslang as a differential oracle for compile status (plan decision
//! E4).
//!
//! Every shader of the staged dEQP corpus (see `tests/deqp_corpus.rs`)
//! is compiled by `kandelo_glsl::compile` and by `glslangValidator`, which
//! the dev shell provides from nixpkgs (`flake.nix`; host tools come only
//! from Nix). glslang reads a shader without `#version` as GLSL ES 1.00,
//! as the corpus intends. Its resource limits are set to the values
//! kandelo-gl reports (the `gl_Max*` constants, plan "Limits"). Its
//! Appendix A switches allow the whole of GLSL ES 1.00 (ruling E8):
//! `nonInductiveForLoops`, `whileLoops`, `doWhileLoops` and the
//! `general*Indexing` switches are on, except `generalSamplerIndexing`,
//! the one limit this checker keeps. The rest of its configuration is its
//! own default (`glslangValidator -c`), read at test time.
//!
//! The two must agree on each shader's compile status, except for the
//! shaders `tests/glslang-disagreements.txt` lists, each with the
//! section of GLSL ES 1.00.17 (or the dEQP expectation) that decides it
//! and which side that supports. An unlisted disagreement, or a listed
//! shader that agrees, fails the test. A missing `glslangValidator`
//! fails it too; it is never skipped.

mod shader_library;
mod staged_corpus;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use kandelo_glsl::{Stage, Version, compile};

/// glslang's configuration: its defaults, with these replaced.
const OVERRIDES: &[(&str, i64)] = &[
    ("MaxVertexAttribs", 16),
    ("MaxVertexUniformVectors", 255),
    ("MaxVaryingVectors", 15),
    ("MaxVertexTextureImageUnits", 16),
    ("MaxCombinedTextureImageUnits", 32),
    ("MaxTextureImageUnits", 16),
    ("MaxFragmentUniformVectors", 223),
    ("MaxDrawBuffers", 1),
    // Appendix A: 1 allows more than the limit, 0 applies it. Ruling
    // E8 keeps only the sampler-array limit (§A.5).
    ("nonInductiveForLoops", 1),
    ("whileLoops", 1),
    ("doWhileLoops", 1),
    ("generalUniformIndexing", 1),
    ("generalAttributeMatrixVectorIndexing", 1),
    ("generalVaryingIndexing", 1),
    ("generalSamplerIndexing", 0),
    ("generalVariableIndexing", 1),
    ("generalConstantMatrixVectorIndexing", 1),
];

/// Shaders per glslangValidator run.
const BATCH: usize = 400;

fn glslang() -> String {
    let tool = "glslangValidator";
    match Command::new(tool).arg("--version").output() {
        Ok(out) if out.status.success() => tool.to_string(),
        _ => panic!(
            "{tool} is not on PATH. It comes from flake.nix (pkgs.glslang): run this test \
             through scripts/dev-shell.sh"
        ),
    }
}

/// glslang's default configuration with [`OVERRIDES`] applied.
fn config(tool: &str, dir: &Path) -> PathBuf {
    let out = Command::new(tool)
        .arg("-c")
        .output()
        .expect("glslangValidator -c");
    assert!(out.status.success(), "glslangValidator -c failed");
    let defaults = String::from_utf8(out.stdout).expect("UTF-8 configuration");
    let mut seen = BTreeSet::new();
    let mut text = String::new();
    for line in defaults.lines() {
        let key = line.split_whitespace().next().unwrap_or("");
        match OVERRIDES.iter().find(|(k, _)| *k == key) {
            Some((k, v)) => {
                seen.insert(*k);
                let _ = writeln!(text, "{k} {v}");
            }
            None => {
                let _ = writeln!(text, "{line}");
            }
        }
    }
    let missing: Vec<_> = OVERRIDES
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| !seen.contains(k))
        .collect();
    assert!(
        missing.is_empty(),
        "glslang's configuration has no {missing:?}"
    );
    let path = dir.join("kandelo.conf");
    std::fs::write(&path, text).unwrap();
    path
}

/// One shader of the corpus.
struct Shader {
    /// `<case name>:vertex` or `<case name>:fragment`.
    key: String,
    stage: Stage,
    source: String,
}

/// glslang's verdict on each file: whether it compiled.
fn run_glslang(tool: &str, conf: &Path, dir: &Path, shaders: &[Shader]) -> Vec<bool> {
    let mut verdicts = Vec::with_capacity(shaders.len());
    for (b, batch) in shaders.chunks(BATCH).enumerate() {
        let names: Vec<String> = batch
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let ext = match s.stage {
                    Stage::Vertex => "vert",
                    Stage::Fragment => "frag",
                };
                let name = format!("b{b}s{i}.{ext}");
                std::fs::write(dir.join(&name), &s.source).unwrap();
                name
            })
            .collect();
        let out = Command::new(tool)
            .current_dir(dir)
            .arg(conf)
            .args(&names)
            .output()
            .expect("run glslangValidator");
        let text = String::from_utf8_lossy(&out.stdout);
        // Each file's name on a line of its own, then its messages.
        let index: BTreeMap<&str, usize> = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i))
            .collect();
        let mut failed = vec![false; names.len()];
        let mut current = None;
        for line in text.lines() {
            if let Some(&i) = index.get(line.trim()) {
                current = Some(i);
            } else if line.starts_with("ERROR: ") {
                if let Some(i) = current {
                    failed[i] = true;
                }
            }
        }
        assert!(
            out.status.success() || failed.iter().any(|f| *f),
            "glslangValidator failed without reporting a shader error:\n{text}"
        );
        verdicts.extend(failed.into_iter().map(|f| !f));
    }
    verdicts
}

/// `tests/glslang-disagreements.txt`: `<case>:<stage> | <ruling>`.
fn listed() -> BTreeMap<String, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/glslang-disagreements.txt");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut out = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, ruling) = line.split_once('|').unwrap_or_else(|| {
            panic!(
                "{}:{}: expected '<case>:<stage> | <ruling>'",
                path.display(),
                n + 1
            )
        });
        assert!(
            ruling.contains('§') || ruling.contains("dEQP"),
            "{}:{}: a ruling names the spec section or dEQP expectation that decides it",
            path.display(),
            n + 1
        );
        out.insert(key.trim().to_string(), ruling.trim().to_string());
    }
    out
}

#[test]
fn glslang_agrees_on_compile_status() {
    let tool = glslang();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("glslang-oracle");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conf = config(&tool, &dir);

    let mut shaders = Vec::new();
    let corpus = staged_corpus::corpus();
    // The oracle compares the whole pinned corpus, not a part of it.
    assert_eq!(
        (
            corpus.len(),
            corpus.iter().map(|(_, cases)| cases.len()).sum::<usize>()
        ),
        staged_corpus::Corpus::Gles2.size(),
        "the staged corpus is not the pinned one. Restage: {}",
        staged_corpus::stage_command()
    );
    for (_, cases) in corpus {
        for case in cases {
            for (stage, source) in case.shaders {
                let stage_name = match stage {
                    Stage::Vertex => "vertex",
                    Stage::Fragment => "fragment",
                };
                shaders.push(Shader {
                    key: format!("{}:{stage_name}", case.name),
                    stage,
                    source,
                });
            }
        }
    }
    let theirs = run_glslang(&tool, &conf, &dir, &shaders);
    let listed = listed();

    let mut agree = 0;
    let mut unlisted = String::new();
    let mut seen = BTreeSet::new();
    let mut summary = String::new();
    for (shader, glslang_ok) in shaders.iter().zip(theirs) {
        let ours = compile(shader.stage, Version::V100, &[shader.source.as_str()]);
        if ours.ok() == glslang_ok {
            agree += 1;
            continue;
        }
        let verdict = |ok: bool| if ok { "compiles" } else { "fails" };
        let line = format!(
            "{}: kandelo {}, glslang {}",
            shader.key,
            verdict(ours.ok()),
            verdict(glslang_ok)
        );
        match listed.get(&shader.key) {
            Some(ruling) => {
                seen.insert(shader.key.clone());
                let _ = writeln!(summary, "  {line} | {ruling}");
            }
            None => {
                let first = ours.log().lines().next().unwrap_or("").to_string();
                let _ = writeln!(unlisted, "  {line} [{first}]");
            }
        }
    }
    let stale: Vec<_> = listed.keys().filter(|k| !seen.contains(*k)).collect();
    println!(
        "glslang {} agrees on {agree} of {} shaders; listed disagreements:\n{summary}",
        tool,
        shaders.len()
    );
    assert!(
        unlisted.is_empty(),
        "disagreements with glslang that tests/glslang-disagreements.txt does not list:\n{unlisted}"
    );
    assert!(
        stale.is_empty(),
        "listed disagreements where kandelo and glslang now agree: {stale:?}"
    );
}
