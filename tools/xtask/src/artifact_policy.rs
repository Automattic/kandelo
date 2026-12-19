//! `xtask artifact-policy`: judge WebAssembly artifacts with the
//! `wasm-artifact` crate's policy, including the fork-artifact contract.
//!
//! `xtask artifact-policy FILE...` checks each file against the running ABI
//! epoch and, unless the file is an unlinked relocatable object, the full
//! fork-artifact contract. It prints each failure and exits 1 when any file
//! fails.
//!
//! `xtask artifact-policy --requests <FILE|->` reads a JSON array of requests
//! and prints a JSON array of results in the same order. A request is
//! `{ "path", "mode", "options" }`: `mode` is `inspect` (the policy, as
//! `inspectWasmArtifactPolicy` in `host/src/constants.ts`), `contract` (the
//! fork-artifact contract alone) or `complete` (whether the file is completely
//! fork-instrumented). `options` uses the TypeScript option names. The
//! differential test `host/test/artifact-policy-parity.test.ts` drives this
//! form to compare the Rust policy with the TypeScript one.

use std::fs;
use std::io::Read;

use serde::{Deserialize, Serialize};
use wasm_artifact::ForkContractCheck;
use wasm_artifact::fork_contract;
use wasm_artifact::policy::{ArtifactPolicy, describe_facts_policy_failures_with_extensions};

const USAGE: &str = "usage: xtask artifact-policy FILE... | --requests <FILE|->";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    path: String,
    mode: Mode,
    #[serde(default)]
    options: Options,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Inspect,
    Contract,
    Complete,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Options {
    expected_abi: Option<u32>,
    /// Hex digest.
    expected_abi_contract_digest: Option<String>,
    #[serde(default)]
    required_exports: Vec<String>,
    #[serde(default)]
    forbidden_exports: Vec<String>,
    require_fork_instrumentation: Option<bool>,
    #[serde(default)]
    forbid_fork_instrumentation: bool,
    supported_program_extensions: Option<Vec<String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    #[serde(skip_serializing_if = "Option::is_none")]
    failures: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    abi_marker_missing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    complete: Option<bool>,
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    match args.as_slice() {
        [] => Err(USAGE.into()),
        [flag] if flag == "-h" || flag == "--help" => {
            println!("{USAGE}");
            Ok(())
        }
        [flag, source] if flag == "--requests" => run_requests(source),
        files => run_files(files),
    }
}

fn run_files(files: &[String]) -> Result<(), String> {
    let mut failed = 0;
    for file in files {
        if file.starts_with('-') {
            return Err(format!("unknown option {file}\n{USAGE}"));
        }
        let bytes = fs::read(file).map_err(|e| format!("read {file}: {e}"))?;
        let options = Options {
            expected_abi: Some(wasm_posix_shared::ABI_VERSION),
            ..Options::default()
        };
        let (failures, _) = inspect(&bytes, &options)?;
        if !failures.is_empty() {
            failed += 1;
            for failure in failures {
                println!("{file}: {failure}");
            }
        }
    }
    if failed > 0 {
        return Err(format!(
            "{failed} of {} artifacts failed the policy",
            files.len()
        ));
    }
    Ok(())
}

fn run_requests(source: &str) -> Result<(), String> {
    let text = if source == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| format!("read requests from stdin: {e}"))?;
        text
    } else {
        fs::read_to_string(source).map_err(|e| format!("read {source}: {e}"))?
    };
    let requests: Vec<Request> =
        serde_json::from_str(&text).map_err(|e| format!("parse requests: {e}"))?;
    let mut responses = Vec::with_capacity(requests.len());
    for request in &requests {
        let bytes = fs::read(&request.path).map_err(|e| format!("read {}: {e}", request.path))?;
        responses.push(match request.mode {
            Mode::Inspect => {
                let (failures, abi_marker_missing) = inspect(&bytes, &request.options)?;
                Response {
                    failures: Some(failures),
                    abi_marker_missing: Some(abi_marker_missing),
                    complete: None,
                }
            }
            Mode::Contract => Response {
                failures: Some(fork_contract::describe_fork_artifact_contract_failures(
                    &bytes,
                )),
                abi_marker_missing: None,
                complete: None,
            },
            Mode::Complete => Response {
                failures: None,
                abi_marker_missing: None,
                complete: Some(fork_contract::has_complete_fork_instrumentation(&bytes)),
            },
        });
    }
    let json = serde_json::to_string(&responses).map_err(|e| format!("encode results: {e}"))?;
    println!("{json}");
    Ok(())
}

/// The policy failures and whether the ABI marker is missing.
fn inspect(bytes: &[u8], options: &Options) -> Result<(Vec<String>, bool), String> {
    let digest = options
        .expected_abi_contract_digest
        .as_deref()
        .map(decode_hex)
        .transpose()?;
    let required: Vec<&str> = options
        .required_exports
        .iter()
        .map(String::as_str)
        .collect();
    let forbidden: Vec<&str> = options
        .forbidden_exports
        .iter()
        .map(String::as_str)
        .collect();
    let policy = ArtifactPolicy {
        expected_abi: options.expected_abi,
        expected_abi_contract_digest: digest.as_deref(),
        required_exports: &required,
        forbidden_exports: &forbidden,
        forbid_fork_instrumentation: options.forbid_fork_instrumentation,
        fork_contract: match options.require_fork_instrumentation {
            None => ForkContractCheck::UnlessRelocatableObject,
            Some(true) => ForkContractCheck::Always,
            Some(false) => ForkContractCheck::Skip,
        },
    };
    let supported: Vec<&str> = match &options.supported_program_extensions {
        Some(names) => names.iter().map(String::as_str).collect(),
        None => wasm_artifact::program_extensions::IMPLEMENTED.to_vec(),
    };
    let facts = match wasm_artifact::read_artifact_facts(bytes) {
        Ok(facts) => facts,
        Err(error) => return Ok((vec![error.0], false)),
    };
    let report = describe_facts_policy_failures_with_extensions(bytes, &facts, &policy, &supported);
    Ok((report.failures, report.abi_marker_missing))
}

fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if text.len() % 2 != 0 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("expectedAbiContractDigest {text:?} is not hex"));
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}
