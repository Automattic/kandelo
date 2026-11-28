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
//! Every case's shaders run through `kandelo_glsl::compile`, and, when
//! they all compile, its vertex and fragment shader through
//! `kandelo_glsl::link`. A case is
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
//! - **not yet checked** otherwise: a `validation_fail` case, which is
//!   not modelled (the corpus has none). Every phase exists, so the test
//!   asserts that every case of every file agrees.
//!
//! There is no "unsupported" verdict: kandelo-glsl implements the whole
//! of GLSL ES 1.00 (ruling E8), so a case that requires
//! `full_glsl_es_100_support` must build like any other, and its failure
//! is a disagreement, not dEQP's "not supported".
//!
//! An allowlist line is `<case name> | <message fragment>`; a line that
//! starts with `#` is a comment (a fragment may contain `#`). The fragment
//! must occur in the case's first error message.
//!
//! The test asserts there is no disagreement. Cases are never removed.

mod shader_library;
mod staged_corpus;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

use kandelo_glsl::{CompiledShader, LinkInput, Phase, Severity, Stage, compile, link};
use shader_library::{Case, Expect, Requirement};
use staged_corpus::{CORPUS_CASES, CORPUS_FILES, corpus, stage_command};

const PHASES: [Phase; 4] = [
    Phase::Preprocess,
    Phase::Parse,
    Phase::Semantic,
    Phase::Link,
];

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
    NotYetChecked,
}

#[derive(Default)]
struct Counts {
    agree: usize,
    disagree: usize,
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

/// Links the case's program: its one vertex and one fragment shader.
fn link_case(compiled: &[CompiledShader]) -> Result<kandelo_glsl::LinkedProgram, String> {
    let of = |stage| {
        let mut it = compiled.iter().filter(move |c| c.stage == stage);
        match (it.next(), it.next()) {
            (Some(c), None) => Ok(c),
            _ => Err(format!("the case has no single {stage:?} shader")),
        }
    };
    Ok(link(LinkInput {
        vertex: of(Stage::Vertex)?,
        fragment: of(Stage::Fragment)?,
        attrib_bindings: &[],
    }))
}

fn judge(case: &Case, listed: Option<&Listed>) -> (Verdict, String) {
    let mut failed: Option<Phase> = None;
    let mut first_error = String::new();
    let mut compiled = Vec::new();
    for (stage, source) in &case.shaders {
        let check = compile(*stage, &[source.as_str()]);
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
        compiled.push(check);
    }
    if failed.is_none() {
        let program = match link_case(&compiled) {
            Ok(p) => p,
            Err(why) => return (Verdict::Disagree, why),
        };
        let log = program.log();
        if !log_is_well_formed(&log) {
            return (
                Verdict::Disagree,
                format!("program log is malformed:\n{log}"),
            );
        }
        if !program.ok() {
            failed = Some(Phase::Link);
            let line = log.lines().find(|l| l.starts_with("ERROR: ")).unwrap_or("");
            first_error = format!("program: {line}");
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
            if case.expect == Expect::CompileFail && failed == Some(Phase::Link) {
                return (
                    Verdict::Disagree,
                    format!(
                        "expected a shader to fail to compile, but all compile and the program {}",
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

/// Every case dEQP expects to build compiles and links: the 1,774
/// `pass` cases and the 4 `build_successful` ones, the 6 that require
/// `full_glsl_es_100_support` (`while` loops and general `for` loops,
/// ruling E8) among them.
#[test]
fn every_corpus_case_expected_to_build_links() {
    let mut checked = (0, 0);
    let mut full = 0;
    let mut failures = String::new();
    for (_, cases) in corpus() {
        for case in cases {
            match case.expect {
                Expect::Pass => checked.0 += 1,
                Expect::BuildSuccessful => checked.1 += 1,
                _ => continue,
            }
            if case
                .requirements
                .contains(&Requirement::FullGlslEs100Support)
            {
                full += 1;
            }
            let mut compiled = Vec::new();
            for (stage, source) in &case.shaders {
                let shader = compile(*stage, &[source.as_str()]);
                if let Some(phase) = shader.failed {
                    let _ = writeln!(
                        failures,
                        "  {} ({stage:?}) fails at {}:\n{}",
                        case.name,
                        phase.name(),
                        shader.log()
                    );
                }
                compiled.push(shader);
            }
            if compiled.iter().all(|c| c.ok()) {
                match link_case(&compiled) {
                    Ok(p) if p.ok() => {}
                    Ok(p) => {
                        let _ = writeln!(failures, "  {} fails to link:\n{}", case.name, p.log());
                    }
                    Err(why) => {
                        let _ = writeln!(failures, "  {}: {why}", case.name);
                    }
                }
            }
        }
    }
    assert_eq!(checked, (1774, 4), "pass and build_successful cases");
    assert_eq!(
        full, 6,
        "full_glsl_es_100_support cases (both cases count twice)"
    );
    assert!(
        failures.is_empty(),
        "cases expected to build fail to compile or link:\n{failures}"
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
        per_file.insert(stem, (cases.len(), counts));
    }

    let stale: Vec<_> = listed.keys().filter(|name| !seen.contains(*name)).collect();
    assert!(
        stale.is_empty(),
        "allowlisted names that are not corpus cases: {stale:?}"
    );

    let mut table = format!(
        "dEQP GLES2 shader corpus through the {} phase:\n{:<32} {:>6} {:>6} {:>9} {:>15}\n",
        Phase::IMPLEMENTED.name(),
        "file",
        "cases",
        "agree",
        "disagree",
        "not-yet-checked"
    );
    for (stem, (n, c)) in &per_file {
        let _ = writeln!(
            table,
            "{stem:<32} {n:>6} {:>6} {:>9} {:>15}",
            c.agree, c.disagree, c.not_yet_checked
        );
    }
    let _ = writeln!(
        table,
        "{:<32} {:>6} {:>6} {:>9} {:>15}",
        "total",
        seen.len(),
        total.agree,
        total.disagree,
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
    // Every phase exists, and the corpus has no validation_fail case, so
    // every case of every file is decided, and agrees.
    for (stem, (n, c)) in &per_file {
        assert_eq!(c.agree, *n, "every case of {stem}.test agrees\n{table}");
    }
}
