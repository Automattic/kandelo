//! dEQP's GLES 2 shader corpus as a native test (plan decision E3).
//!
//! The corpus is `data/gles2/shaders/*.test` from the VK-GL-CTS revision
//! pinned in `packages/registry/graphics-cts/package.toml`, staged by
//!
//! ```text
//! scripts/dev-shell.sh cargo run -q -p xtask --target <host> -- \
//!     deqp-glsl-corpus target/deqp-glsl-corpus
//! ```
//!
//! and named by `KANDELO_DEQP_GLSL_CORPUS` (relative paths are taken from
//! the repository root). It is derived, not committed; a missing or stale
//! corpus fails this test with the command to run, never skips it.
//!
//! Every case's shaders run through `kandelo_glsl::check_shader`, which
//! runs the phases implemented so far (`Phase::IMPLEMENTED`). A case is
//!
//! - **agree** when the implemented phases decide its expectation and match
//!   it: a failing case fails in the phase whose allowlist
//!   (`tests/deqp-allowlist/<phase>.txt`) names it, with the message the
//!   entry expects, or, once every phase exists, a passing case passes;
//! - **disagree** when they contradict it: a case expected to build fails,
//!   a listed case does not fail where listed or fails for another reason
//!   (its first error lacks the entry's message fragment), or an unlisted
//!   case fails (the allowlists must name exactly the failures each phase
//!   decides);
//! - **unsupported** when a case that requires `full_glsl_es_100_support`
//!   fails to build: dEQP reports "not supported" for it, not a failure;
//! - **not yet checked** otherwise. Later tasks widen the allowlists.
//!
//! An allowlist line is `<case name> | <message fragment>`; a line that
//! starts with `#` is a comment (a fragment may contain `#`). The fragment
//! must occur in the case's first error message.
//!
//! The test asserts there is no disagreement. Cases are never removed.

mod shader_library;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};

use kandelo_glsl::{Phase, Severity, check_shader};
use shader_library::{Case, Expect, Requirement};

const CORPUS_ENV: &str = "KANDELO_DEQP_GLSL_CORPUS";
const PHASES: [Phase; 4] = [
    Phase::Preprocess,
    Phase::Parse,
    Phase::Semantic,
    Phase::Link,
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn stage_command() -> String {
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
fn corpus_dir() -> PathBuf {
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
const CORPUS_FILES: usize = 19;
const CORPUS_CASES: usize = 2793;

#[derive(Clone, Debug)]
struct Listed {
    phase: Phase,
    /// Text the case's first error message must contain.
    fragment: String,
}

/// `tests/deqp-allowlist/<phase>.txt`: `<case name> | <message fragment>`,
/// one per line; lines starting with `#` are comments.
fn allowlists() -> BTreeMap<String, Listed> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/deqp-allowlist");
    let mut listed = BTreeMap::new();
    for phase in PHASES {
        let path = dir.join(format!("{}.txt", phase.name()));
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        assert!(
            phase <= Phase::IMPLEMENTED,
            "{} lists failures for the {} phase, which is not implemented yet",
            path.display(),
            phase.name()
        );
        for (n, line) in text.lines().enumerate() {
            let entry = line.trim();
            if entry.is_empty() || entry.starts_with('#') {
                continue;
            }
            let Some((name, fragment)) = entry.split_once('|') else {
                panic!(
                    "{}:{}: expected '<case name> | <message fragment>'",
                    path.display(),
                    n + 1
                );
            };
            let (name, fragment) = (name.trim(), fragment.trim());
            assert!(
                !fragment.is_empty(),
                "{}:{}: {name} has an empty message fragment",
                path.display(),
                n + 1
            );
            let entry = Listed {
                phase,
                fragment: fragment.to_string(),
            };
            if let Some(previous) = listed.insert(name.to_string(), entry) {
                panic!(
                    "{name} is listed for both {} and {}",
                    previous.phase.name(),
                    phase.name()
                );
            }
        }
    }
    listed
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Verdict {
    Agree,
    Disagree,
    Unsupported,
    NotYetChecked,
}

#[derive(Default)]
struct Counts {
    agree: usize,
    disagree: usize,
    unsupported: usize,
    not_yet_checked: usize,
}

/// Every line of a log is `ERROR: <string>:<line>: ...` or
/// `WARNING: <string>:<line>: ...` (plan: "Diagnostics").
fn log_is_well_formed(log: &str) -> bool {
    log.lines().all(|line| {
        let rest = line
            .strip_prefix("ERROR: ")
            .or_else(|| line.strip_prefix("WARNING: "));
        let Some(rest) = rest else { return false };
        let mut parts = rest.splitn(3, ':');
        let string = parts.next().unwrap_or("");
        let line_no = parts.next().unwrap_or("");
        let message = parts.next().unwrap_or("");
        !string.is_empty()
            && string.bytes().all(|b| b.is_ascii_digit())
            && !line_no.is_empty()
            && line_no.bytes().all(|b| b.is_ascii_digit())
            && message.starts_with(' ')
    })
}

fn judge(case: &Case, listed: Option<&Listed>) -> (Verdict, String) {
    let mut failed: Option<Phase> = None;
    let mut first_error = String::new();
    for (stage, source) in &case.shaders {
        let check = check_shader(*stage, &[source.as_str()]);
        let log = check.diagnostics.log();
        if !log_is_well_formed(&log) {
            return (
                Verdict::Disagree,
                format!("{stage:?} shader log is malformed:\n{log}"),
            );
        }
        if let Some(phase) = check.failed {
            let has_error = check
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error);
            if !has_error {
                return (
                    Verdict::Disagree,
                    format!("{stage:?} shader failed without an error in its log"),
                );
            }
            if failed.is_none_or(|f| phase < f) {
                failed = Some(phase);
                let line = log.lines().find(|l| l.starts_with("ERROR: ")).unwrap_or("");
                first_error = format!("{stage:?} shader: {line}");
            }
        }
    }
    let fail_text = |f: Option<Phase>| match f {
        Some(p) => format!("fails at {} ({first_error})", p.name()),
        None => format!(
            "passes every implemented phase (through {})",
            Phase::IMPLEMENTED.name()
        ),
    };
    match case.expect {
        Expect::Pass | Expect::BuildSuccessful => match failed {
            Some(_)
                if case
                    .requirements
                    .contains(&Requirement::FullGlslEs100Support) =>
            {
                // dEQP reports "not supported" for this build failure.
                (
                    Verdict::Unsupported,
                    format!("optional full GLSL ES 1.00 support, {}", fail_text(failed)),
                )
            }
            Some(_) => (
                Verdict::Disagree,
                format!("expected to build, {}", fail_text(failed)),
            ),
            None if listed.is_some() => (
                Verdict::Disagree,
                "listed in an allowlist but expected to build".into(),
            ),
            None if Phase::IMPLEMENTED == Phase::Link => (Verdict::Agree, String::new()),
            None => (Verdict::NotYetChecked, String::new()),
        },
        Expect::CompileFail | Expect::LinkFail | Expect::CompileOrLinkFail => {
            if case.expect == Expect::LinkFail && failed.is_some_and(|p| p < Phase::Link) {
                return (
                    Verdict::Disagree,
                    format!(
                        "expected to compile and fail to link, {}",
                        fail_text(failed)
                    ),
                );
            }
            match (listed, failed) {
                (Some(l), Some(f)) if l.phase == f && first_error.contains(&l.fragment) => {
                    (Verdict::Agree, String::new())
                }
                (Some(l), Some(f)) if l.phase == f => (
                    Verdict::Disagree,
                    format!(
                        "listed for {} with '{}', but the first error differs: {first_error}",
                        l.phase.name(),
                        l.fragment
                    ),
                ),
                (Some(l), f) => (
                    Verdict::Disagree,
                    format!("listed for {}, {}", l.phase.name(), fail_text(f)),
                ),
                (None, Some(f)) => (
                    Verdict::Disagree,
                    format!(
                        "fails at {} but is not in tests/deqp-allowlist/{}.txt ({first_error})",
                        f.name(),
                        f.name()
                    ),
                ),
                (None, None) => (Verdict::NotYetChecked, String::new()),
            }
        }
        Expect::ValidationFail => (Verdict::NotYetChecked, "validation is not modelled".into()),
    }
}

/// Every `.test` file of the staged corpus, by stem, with its cases.
fn corpus() -> Vec<(String, Vec<Case>)> {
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

/// The files whose every case the implemented phases must already decide
/// (Task 2: the parser decides keywords.test and reserved_operators.test).
const FULLY_DECIDED: &[&str] = &["keywords", "reserved_operators"];

/// Every case dEQP expects to build passes the implemented phases: the
/// 1,774 `pass` cases and the 4 `build_successful` ones. The exceptions
/// are the cases that require `full_glsl_es_100_support`, which use the
/// `while` loops and general `for` loops Appendix A §4 does not mandate:
/// they must fail, in the semantic phase, on an Appendix A limit.
#[test]
fn every_corpus_case_expected_to_build_compiles() {
    let mut checked = (0, 0);
    let mut optional = 0;
    let mut failures = String::new();
    for (_, cases) in corpus() {
        for case in cases {
            match case.expect {
                Expect::Pass => checked.0 += 1,
                Expect::BuildSuccessful => checked.1 += 1,
                _ => continue,
            }
            let full = case
                .requirements
                .contains(&Requirement::FullGlslEs100Support);
            let mut appendix_a = false;
            for (stage, source) in &case.shaders {
                let check = check_shader(*stage, &[source.as_str()]);
                let log = check.diagnostics.log();
                if full
                    && check.failed == Some(Phase::Semantic)
                    && log
                        .lines()
                        .all(|l| !l.starts_with("ERROR") || l.contains("Appendix A"))
                {
                    appendix_a = true;
                    continue;
                }
                if let Some(phase) = check.failed {
                    let _ = writeln!(
                        failures,
                        "  {} ({stage:?}) fails at {}:\n{}",
                        case.name,
                        phase.name(),
                        check.diagnostics.log()
                    );
                }
            }
            if full {
                optional += 1;
                if !appendix_a {
                    let _ = writeln!(
                        failures,
                        "  {} requires full GLSL ES 1.00 support and should fail on an \
                         Appendix A limit",
                        case.name
                    );
                }
            }
        }
    }
    assert_eq!(checked, (1774, 4), "pass and build_successful cases");
    assert_eq!(
        optional, 6,
        "full_glsl_es_100_support cases (both cases count twice)"
    );
    assert!(
        failures.is_empty(),
        "cases expected to build fail through the {} phase:\n{failures}",
        Phase::IMPLEMENTED.name()
    );
}

#[test]
fn deqp_gles2_shader_corpus() {
    let listed = allowlists();
    let files = corpus();

    let mut seen = BTreeSet::new();
    let mut per_file = BTreeMap::new();
    let mut disagreements = String::new();
    let mut total = Counts::default();
    for (stem, cases) in files.iter().cloned() {
        let mut counts = Counts::default();
        for case in &cases {
            assert!(
                seen.insert(case.name.clone()),
                "duplicate case name {}",
                case.name
            );
            let (verdict, why) = judge(case, listed.get(&case.name));
            match verdict {
                Verdict::Agree => counts.agree += 1,
                Verdict::Unsupported => counts.unsupported += 1,
                Verdict::Disagree => {
                    counts.disagree += 1;
                    let _ = writeln!(
                        disagreements,
                        "  {} (expect {}): {why}",
                        case.name,
                        case.expect.name()
                    );
                }
                Verdict::NotYetChecked => counts.not_yet_checked += 1,
            }
        }
        total.agree += counts.agree;
        total.disagree += counts.disagree;
        total.not_yet_checked += counts.not_yet_checked;
        total.unsupported += counts.unsupported;
        per_file.insert(stem, (cases.len(), counts));
    }

    let stale: Vec<_> = listed.keys().filter(|name| !seen.contains(*name)).collect();
    assert!(
        stale.is_empty(),
        "allowlisted names that are not corpus cases: {stale:?}"
    );

    let mut table = format!(
        "dEQP GLES2 shader corpus through the {} phase:\n{:<32} {:>6} {:>6} {:>9} {:>11} {:>15}\n",
        Phase::IMPLEMENTED.name(),
        "file",
        "cases",
        "agree",
        "disagree",
        "unsupported",
        "not-yet-checked"
    );
    for (stem, (n, c)) in &per_file {
        let _ = writeln!(
            table,
            "{stem:<32} {n:>6} {:>6} {:>9} {:>11} {:>15}",
            c.agree, c.disagree, c.unsupported, c.not_yet_checked
        );
    }
    let _ = writeln!(
        table,
        "{:<32} {:>6} {:>6} {:>9} {:>11} {:>15}",
        "total",
        seen.len(),
        total.agree,
        total.disagree,
        total.unsupported,
        total.not_yet_checked
    );
    println!("{table}");

    assert_eq!(
        (files.len(), seen.len()),
        (CORPUS_FILES, CORPUS_CASES),
        "the staged corpus holds {CORPUS_FILES} files and {CORPUS_CASES} cases at the pinned \
         revision. Restage: {}",
        stage_command()
    );
    assert_eq!(
        per_file.get("preprocessor").map(|(n, _)| *n),
        Some(532),
        "preprocessor.test holds 532 cases at the pinned revision"
    );
    assert!(
        disagreements.is_empty(),
        "{table}\n{} disagreement(s):\n{disagreements}",
        total.disagree
    );
    for stem in FULLY_DECIDED {
        let (n, c) = &per_file[*stem];
        assert_eq!(c.agree, *n, "every case of {stem}.test agrees\n{table}");
    }
}
