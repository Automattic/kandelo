//! Plan portable workloads and dispatch them to the guest host harness.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

const USAGE: &str = "Usage:
  xtask perf-program --image FILE --program WASM --guest-path /guest/tool [options] -- /guest/tool [args...]
  xtask perf-program --package NAME --output FILE --program WASM [options]

Options: --variant NAME=FILE (repeatable), --workload NAME, --image FILE,
  --kernel FILE, --image-writer FILE, --host node|browser, --browser-runtime
  chromium|firefox|webkit, --rounds N, --timeout-ms N, --out-dir DIR,
  --expect-stdout FILE, --skip-missing-fixtures (package mode only).";

#[derive(Serialize)]
pub(crate) struct Variant {
    pub(crate) name: String,
    pub(crate) file: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    workloads: Vec<Declaration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    name: String,
    outputs: Vec<String>,
    guest_paths: BTreeMap<String, String>,
    argv: Vec<String>,
    cwd: Option<String>,
    fixture_dir: Option<PathBuf>,
    #[serde(default)]
    expected_exit: i32,
    expected_stdout_file: Option<PathBuf>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Workload {
    name: String,
    argv: Vec<String>,
    guest_path: String,
    cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fixture_dir: Option<PathBuf>,
    expected_exit: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_stdout: Option<String>,
    timeout_ms: u32,
}

#[derive(Default)]
struct Options<'a> {
    values: BTreeMap<&'a str, &'a str>,
    variants: Vec<Variant>,
    skip_missing_fixtures: bool,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [String]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            if arg == "--skip-missing-fixtures" {
                options.skip_missing_fixtures = true;
                continue;
            }
            let (key, inline) = match arg.split_once('=') {
                Some((key, value)) => (key, Some(value)),
                None => (arg, None),
            };
            if !matches!(
                key,
                "--program"
                    | "--variant"
                    | "--guest-path"
                    | "--image"
                    | "--kernel"
                    | "--image-writer"
                    | "--package"
                    | "--output"
                    | "--workload"
                    | "--out-dir"
                    | "--host"
                    | "--browser-runtime"
                    | "--rounds"
                    | "--timeout-ms"
                    | "--expect-stdout"
            ) {
                return Err(format!("unexpected argument {arg:?}\n{USAGE}"));
            }
            let value = inline
                .or_else(|| args.next().filter(|value| !value.starts_with("--")))
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("{key} requires a value"))?;
            if key == "--variant" {
                let (name, file) = value
                    .split_once('=')
                    .filter(|(name, file)| {
                        valid_name(name, false) && *name != "baseline" && !file.is_empty()
                    })
                    .ok_or_else(|| format!("invalid variant {value:?}"))?;
                if options.variants.iter().any(|variant| variant.name == name) {
                    return Err(format!("duplicate variant {name:?}"));
                }
                options.variants.push(Variant {
                    name: name.into(),
                    file: file.into(),
                });
            } else if options.values.insert(key, value).is_some() {
                return Err(format!("duplicate option {key}"));
            }
        }
        Ok(options)
    }

    fn get(&self, key: &str) -> Option<&'a str> {
        self.values.get(key).copied()
    }

    fn setting(&self, key: &str, env: &str) -> Option<String> {
        self.get(key)
            .map(str::to_owned)
            .or_else(|| std::env::var(env).ok())
    }
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let separator = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let (options, command) = args.split_at(separator);
    if options.iter().any(|arg| arg == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let mut options = Options::parse(options)?;
    let command = command.get(1..).unwrap_or_default();
    let program = options.get("--program").ok_or("--program is required")?;
    let timeout_ms = positive_integer(
        options.get("--timeout-ms").unwrap_or("60000"),
        "--timeout-ms",
    )?;
    let package = options.get("--package");
    let workloads = if let Some(package) = package {
        if !valid_name(package, true) {
            return Err(format!("invalid package name {package:?}"));
        }
        let artifact = options
            .get("--output")
            .ok_or("package mode requires --output")?;
        if !command.is_empty()
            || options.get("--guest-path").is_some()
            || options.get("--expect-stdout").is_some()
        {
            return Err(
                "package mode takes the guest command and checks from its workload declaration"
                    .into(),
            );
        }
        let package_dir = crate::repo_root().join("packages/registry").join(package);
        let mut workloads = package_workloads(&package_dir, artifact, timeout_ms)?;
        if let Some(name) = options.get("--workload") {
            workloads.retain(|workload| workload.name == name);
            if workloads.is_empty() {
                return Err(format!("unknown workload for output: {name}"));
            }
        }
        if workloads.is_empty() {
            println!("No performance workload for {package}/{artifact}");
        }
        workloads
    } else {
        let guest_path = options.get("--guest-path").ok_or(USAGE)?;
        if command.is_empty()
            || options.get("--output").is_some()
            || options.get("--workload").is_some()
            || options.skip_missing_fixtures
        {
            return Err(USAGE.into());
        }
        check_guest_path(guest_path)?;
        check_guest_path(&command[0])?;
        vec![Workload {
            name: "command".into(),
            argv: command.to_vec(),
            guest_path: guest_path.into(),
            cwd: "/".into(),
            fixture_dir: None,
            expected_exit: 0,
            expected_stdout: options.get("--expect-stdout").map(read_text).transpose()?,
            timeout_ms,
        }]
    };
    let mut variants = vec![Variant {
        name: "baseline".into(),
        file: program.into(),
    }];
    variants.append(&mut options.variants);
    execute(
        &options,
        package.is_some(),
        options.get("--out-dir").map(PathBuf::from),
        workloads,
        variants,
    )
}

pub(crate) fn run_audit(
    package_dir: &Path,
    artifact: &str,
    out: PathBuf,
    variants: Vec<Variant>,
) -> Result<(), String> {
    let workloads = package_workloads(package_dir, artifact, 60000)?;
    let options = Options {
        skip_missing_fixtures: true,
        ..Options::default()
    };
    execute(&options, true, Some(out), workloads, variants)
}

fn package_workloads(
    root: &Path,
    artifact: &str,
    timeout_ms: u32,
) -> Result<Vec<Workload>, String> {
    let path = root.join("benchmarks.toml");
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("read {}: {err}", path.display())),
    };
    let manifest: Manifest =
        toml::from_str(&contents).map_err(|err| format!("{}: {err}", path.display()))?;
    let mut names = BTreeSet::new();
    let mut workloads = Vec::new();
    for declaration in manifest.workloads {
        let name = declaration.name;
        if !valid_name(&name, false)
            || !names.insert(name.clone())
            || declaration.outputs.is_empty()
            || declaration.argv.is_empty()
        {
            return Err(format!("invalid workload {name:?} in {}", path.display()));
        }
        if !declaration.outputs.iter().any(|output| output == artifact) {
            continue;
        }
        let guest_path = declaration
            .guest_paths
            .get(artifact)
            .ok_or_else(|| format!("workload {name} has no guest path for {artifact}"))?;
        let cwd = declaration.cwd.unwrap_or_else(|| "/".into());
        for path in [&declaration.argv[0], guest_path, &cwd] {
            check_guest_path(path)?;
        }
        workloads.push(Workload {
            name,
            argv: declaration.argv,
            guest_path: guest_path.clone(),
            cwd,
            fixture_dir: declaration
                .fixture_dir
                .map(|path| relative_fixture(root, path))
                .transpose()?,
            expected_exit: declaration.expected_exit,
            expected_stdout: declaration
                .expected_stdout_file
                .map(|path| read_text(relative_fixture(root, path)?))
                .transpose()?,
            timeout_ms,
        });
    }
    Ok(workloads)
}

fn valid_name(name: &str, allow_plus: bool) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| {
            byte.is_ascii_alphanumeric() || b"._-".contains(&byte) || (allow_plus && byte == b'+')
        })
}

fn check_guest_path(path: &str) -> Result<(), String> {
    if path == "/"
        || path.strip_prefix('/').is_some_and(|suffix| {
            !suffix.contains('\0')
                && suffix
                    .split('/')
                    .all(|part| !matches!(part, "" | "." | ".."))
        })
    {
        return Ok(());
    }
    Err(format!(
        "expected a normalized absolute guest path: {path:?}"
    ))
}

fn relative_fixture(root: &Path, path: PathBuf) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty()
        || path.to_string_lossy().contains('\\')
        || !path
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!(
            "expected a package-relative fixture path: {}",
            path.display()
        ));
    }
    Ok(root.join(path))
}

fn read_text(path: impl AsRef<Path>) -> Result<String, String> {
    let path = path.as_ref();
    fs::read_to_string(path).map_err(|err| format!("read {}: {err}", path.display()))
}

fn positive_integer(value: &str, name: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .ok()
        .filter(|&number| number != 0 && value.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or_else(|| format!("{name} must be a positive integer"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    workloads: Vec<Workload>,
    variants: Vec<Variant>,
    out: PathBuf,
    package_mode: bool,
    skip_missing_fixtures: bool,
    host: String,
    browser_runtime: String,
    rounds: u32,
    image: Option<String>,
    kernel: Option<String>,
    image_writer: Option<String>,
}

fn execute(
    options: &Options<'_>,
    package_mode: bool,
    out: Option<PathBuf>,
    workloads: Vec<Workload>,
    variants: Vec<Variant>,
) -> Result<(), String> {
    if workloads.is_empty() {
        return Ok(());
    }
    let host = options
        .setting("--host", "KANDELO_PERF_HOST")
        .unwrap_or_else(|| "node".into());
    if !matches!(host.as_str(), "node" | "browser") {
        return Err(format!("unknown Kandelo host {host:?}"));
    }
    let browser_runtime = options
        .setting("--browser-runtime", "KANDELO_PERF_BROWSER_RUNTIME")
        .unwrap_or_else(|| "chromium".into());
    if !matches!(browser_runtime.as_str(), "chromium" | "firefox" | "webkit") {
        return Err(format!("unknown browser runtime {browser_runtime:?}"));
    }
    let rounds = options
        .setting("--rounds", "KANDELO_PERF_ROUNDS")
        .unwrap_or_else(|| "5".into());
    let rounds = positive_integer(&rounds, "--rounds")?;

    let repo = crate::repo_root();
    let tsx = repo.join("node_modules/tsx/dist/cli.mjs");
    if !tsx.is_file() {
        return Err(
            "performance harness requires the root JavaScript dependencies (npm ci)".into(),
        );
    }
    let out = match out {
        Some(out) => {
            fs::create_dir(&out).map_err(|err| format!("create {}: {err}", out.display()))?;
            out
        }
        None => {
            let scratch = repo.join(".scratch/perf");
            fs::create_dir_all(&scratch)
                .map_err(|err| format!("create {}: {err}", scratch.display()))?;
            tempfile::Builder::new()
                .prefix("run-")
                .tempdir_in(&scratch)
                .map_err(|err| format!("create run directory inside {}: {err}", scratch.display()))?
                .keep()
        }
    };
    let request = Request {
        workloads,
        variants,
        out,
        package_mode,
        host,
        browser_runtime,
        rounds,
        skip_missing_fixtures: options.skip_missing_fixtures,
        image: options.setting("--image", "KANDELO_PERF_IMAGE"),
        kernel: options.setting("--kernel", "KANDELO_PERF_KERNEL"),
        image_writer: options.setting("--image-writer", "KANDELO_PERF_IMAGE_WRITER"),
    };
    let payload = serde_json::to_vec(&request)
        .map_err(|err| format!("serialize performance request: {err}"))?;
    let mut child = Command::new("node")
        .arg(tsx)
        .arg(repo.join("benchmarks/program-host.ts"))
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|err| format!("start performance host harness: {err}"))?;
    let send = child.stdin.take().unwrap().write_all(&payload);
    let status = child
        .wait()
        .map_err(|err| format!("wait for performance host harness: {err}"))?;
    if !status.success() {
        return Err(format!(
            "performance host harness failed ({status}), output in {}",
            request.out.display()
        ));
    }
    send.map_err(|err| format!("send performance request: {err}"))
}
