//! Compare fork instrumentation orders against a captured link.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

use crate::perf_program::{self, Variant};

const USAGE: &str = "usage: xtask audit-fork-optimization PACKAGE OUTPUT LINKED_WASM BASELINE_INPUT OUTPUT_DIR [BASELINE_FLAGS...]";
// On-demand output runs no optimizer after instrumentation, so only replay
// output has a final level.
const CANDIDATES: &[(&str, &[&str])] = &[
    ("linked", &[]),
    ("pre-O2", &["--pre-optimize", "O2"]),
    ("pre-Oz", &["--pre-optimize", "Oz"]),
    ("replay-linked-final-Os", &["--resume", "replay"]),
    ("replay-linked-final-O2", &["--resume", "replay", "--post-optimize", "O2"]),
    ("replay-pre-O2-final-Os", &["--resume", "replay", "--pre-optimize", "O2"]),
];

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let [package, artifact, linked, baseline, out, flags @ ..] = args else {
        return Err(USAGE.into());
    };
    let linked = Path::new(linked);
    let baseline = Path::new(baseline);
    let out = Path::new(out);
    for path in [linked, baseline] {
        if !path.is_file() {
            return Err(format!("missing captured Wasm input: {}", path.display()));
        }
    }

    crate::supported_program_baseline::check(&crate::repo_root())?;
    let (package_dir, metadata) = crate::build_deps::package_output_metadata(package, artifact)?;
    fs::create_dir(out).map_err(|err| format!("create {}: {err}", out.display()))?;
    audit(out, package, artifact, linked, baseline, flags, metadata)
        .map_err(|err| format!("{}: {err}", out.display()))?;

    perf_program::run_audit(
        &package_dir,
        artifact,
        out.join("perf"),
        std::iter::once("baseline")
            .chain(CANDIDATES.iter().map(|(name, _)| *name))
            .map(|name| Variant {
                name: name.into(),
                file: out.join(format!("{name}.wasm")),
            })
            .collect(),
    )
}

fn audit(
    out: &Path,
    package: &str,
    artifact: &str,
    linked: &Path,
    baseline: &Path,
    flags: &[String],
    metadata: serde_json::Value,
) -> io::Result<()> {
    fs::write(out.join("output-metadata.json"), format!("{metadata}\n"))?;

    let wasm_opt = std::env::var_os("WASM_OPT")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("wasm-opt"));
    let version = Command::new(wasm_opt).arg("--version").output()?;
    if !version.status.success() {
        return Err(io::Error::other(format!(
            "wasm-opt --version failed ({}): {}",
            version.status,
            String::from_utf8_lossy(&version.stderr).trim()
        )));
    }
    let mut inputs = File::create(out.join("inputs.txt"))?;
    inputs.write_all(&version.stdout)?;
    for path in [linked, baseline] {
        let mut digest = Sha256::new();
        io::copy(&mut File::open(path)?, &mut digest)?;
        writeln!(inputs, "{:x}  {}", digest.finalize(), path.display())?;
    }
    writeln!(inputs, "baseline flags: {flags:?}")?;

    let mut summary = File::create(out.join("summary.tsv"))?;
    let header = "profile\tsource\tbound\tinstrumented\tboundaries\tfinal_bytes";
    writeln!(summary, "{header}")?;
    println!("{header}");
    let baseline_flags: Vec<_> = flags.iter().map(String::as_str).collect();
    let profiles = std::iter::once(("baseline", baseline, baseline_flags.as_slice())).chain(
        CANDIDATES
            .iter()
            .map(|&(name, flags)| (name, linked, flags)),
    );
    for (name, input, flags) in profiles {
        eprintln!("Auditing {package}/{artifact} ({name})");
        let path = out.join(format!("{name}.plan"));
        // Report mode emits no module, so only the transform can enforce this guard.
        let status = instrument(input)
            .arg("--sink-report")
            .args(flags.iter().filter(|&&flag| flag != "--require-facts"))
            .stdout(Stdio::from(File::create(&path)?))
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!("{name} plan failed ({status})")));
        }
        let output = out.join(format!("{name}.wasm"));
        let status = instrument(input)
            .arg("-o")
            .arg(&output)
            .args(flags)
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "{name} transform failed ({status})"
            )));
        }
        let plan = PlanSummary::read(&path)?;
        let bytes = fs::metadata(output)?.len();
        let PlanSummary {
            source,
            bound,
            instrumented,
            boundaries,
        } = plan;
        let row = format!("{name}\t{source}\t{bound}\t{instrumented}\t{boundaries}\t{bytes}");
        writeln!(summary, "{row}")?;
        println!("{row}");
    }
    Ok(())
}

fn instrument(input: &Path) -> Command {
    let mut command = Command::new(crate::repo_root().join("scripts/run-wasm-fork-instrument.sh"));
    command
        .arg(input)
        .env_remove("WASM_POSIX_BUILD_ORIGINAL_STORE");
    command
}

struct PlanSummary {
    source: String,
    bound: String,
    instrumented: usize,
    boundaries: usize,
}

impl PlanSummary {
    fn read(path: &Path) -> io::Result<Self> {
        let mut plan = Self {
            source: String::new(),
            bound: "-".into(),
            instrumented: 0,
            boundaries: 0,
        };
        for line in BufReader::new(File::open(path)?).lines() {
            let line = line?;
            let Some((kind, fields)) = line.split_once('\t') else {
                continue;
            };
            match kind {
                "source" => plan.source = fields.to_string(),
                "facts" => {
                    let mut fields = fields.split_whitespace();
                    if let Some(bound) = fields
                        .find(|&field| field == "bound")
                        .and_then(|_| fields.next())
                    {
                        plan.bound = bound.to_string();
                    }
                }
                "A" => plan.instrumented += 1,
                "B" => plan.boundaries += 1,
                _ => {}
            }
        }
        if plan.source.is_empty() {
            return Err(io::Error::other(format!(
                "missing plan source in {}",
                path.display()
            )));
        }
        Ok(plan)
    }
}
