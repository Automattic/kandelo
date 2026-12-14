use std::{
    fs,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use fork_instrument::{Options, instrument};

const MULTI_RESULT_REFERENCE_ABORT: &str = r#"
    (module
      (import "kernel" "kernel_fork" (func $fork (result i32)))
      (memory (export "memory") 4)

      ;; The scalar below the fork result is a real operand-stack carryover.
      ;; Returning externref as a second result also exercises a result-typed
      ;; private-tag boundary without requiring a synthetic result local.
      (func $callee (result i32 externref)
        i32.const 100
        call $fork
        i32.add
        ref.null extern)

      (func (export "run") (result i32 externref)
        call $callee))
"#;

#[test]
fn synchronous_frame_reserve_failure_restarts_live_activation_without_selector_local() {
    check_live_restart(MULTI_RESULT_REFERENCE_ABORT, 0, 0);
}

#[test]
fn switch_loop_without_a_replay_landing_stays_single() {
    let switch = wide_switch();
    let fixture = MULTI_RESULT_REFERENCE_ABORT.replace(
        "i32.const 100",
        &format!("(block $done (loop {switch} br $done))\n        i32.const 100"),
    );
    check_live_restart(&fixture, 1, 0);
}

#[test]
fn synchronous_frame_reserve_failure_restarts_split_loop() {
    let switch = wide_switch();
    let fixture = MULTI_RESULT_REFERENCE_ABORT.replace(
        "i32.const 100\n        call $fork\n        i32.add",
        &format!("(loop (result i32) {switch} i32.const 100 call $fork i32.add)"),
    );
    check_live_restart(&fixture, 2, 0);
}

#[test]
fn synchronous_frame_reserve_failure_restarts_split_loop_with_a_committed_callee() {
    let switch = wide_switch();
    let fixture = MULTI_RESULT_REFERENCE_ABORT.replace(
        "call $callee",
        &format!("(loop {switch} call $callee return) unreachable"),
    );
    check_live_restart(&fixture, 2, 1);
}

fn wide_switch() -> String {
    let targets = "$case ".repeat(65);
    let padding = "i32.const 0 drop ".repeat(1024);
    format!("(block $case i32.const 0 br_table {targets}) {padding}")
}

fn check_live_restart(fixture: &str, expected_source_tables: usize, frames_before_failure: usize) {
    let input = wat::parse_str(fixture).expect("parse abort fixture");
    let output = instrument(&input, &Options::default()).expect("instrument abort fixture");

    let mut source_tables = 0;
    for payload in wasmparser::Parser::new(0).parse_all(&output) {
        if let wasmparser::Payload::CodeSectionEntry(body) = payload.unwrap() {
            for operator in body.get_operators_reader().unwrap() {
                if matches!(operator.unwrap(), wasmparser::Operator::BrTable { targets } if targets.len() == 64)
                {
                    source_tables += 1;
                }
            }
        }
    }
    assert_eq!(
        source_tables, expected_source_tables,
        "source switch copies"
    );

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "kandelo-fork-abort-restart-{}-{nonce}",
        std::process::id(),
    ));
    fs::create_dir(&directory).expect("create abort fixture directory");
    fs::write(directory.join("fixture.wasm"), output).expect("write abort fixture");
    fs::write(
        directory.join("test.mjs"),
        r#"
import { readFileSync } from "node:fs";

const module = new WebAssembly.Module(
  readFileSync(new URL("./fixture.wasm", import.meta.url)),
);
const imports = {};
let instance;
let reserveCalls = 0;
let frameNextCalls = 0;
let frameCommitCalls = 0;
let forkCalls = 0;
const framesBeforeFailure = Number(process.argv[2]);
const root = 0x10000;
const calleeFrame = 0x20000;

function hostCall(descriptor, args) {
  if (descriptor.name === "__wpk_fork_frame_reserve") {
    reserveCalls += 1;
    if (instance.exports.wpk_fork_state() !== 1) {
      throw new Error("frame reserve did not run during unwind");
    }
    if (reserveCalls <= framesBeforeFailure) return calleeFrame;
    // This models the host's synchronous allocation-failure contract: replay
    // cursors and ABORT_UNWINDING state are ready before zero is returned.
    instance.exports.wpk_fork_abort_begin(root);
    if (instance.exports.wpk_fork_state() !== 3) {
      throw new Error("abort replay was not established synchronously");
    }
    return 0;
  }
  if (descriptor.name === "__wpk_fork_frame_next") {
    frameNextCalls += 1;
    if (frameNextCalls > frameCommitCalls) {
      throw new Error("live abort restart requested an uncommitted frame");
    }
    return calleeFrame;
  }
  if (descriptor.name === "__wpk_fork_frame_commit") {
    frameCommitCalls += 1;
    if (frameCommitCalls > framesBeforeFailure) {
      throw new Error("failed reservation must not commit a continuation frame");
    }
    return 0;
  }
  if (descriptor.name === "__kandelo_fork_resume_peek_v1") {
    return 0;
  }
  if (
    descriptor.module === "kernel"
    && descriptor.name === "kernel_fork"
  ) {
    forkCalls += 1;
    const state = instance.exports.wpk_fork_state();
    if (state === 0) {
      instance.exports.wpk_fork_unwind_begin(root);
      return 0;
    }
    if (state === 3) {
      instance.exports.wpk_fork_abort_end();
      return 7;
    }
    throw new Error(`kernel_fork observed unexpected state ${state}`);
  }
  // No reference/module-state codec import is live in this fixture.
  return 0;
}

for (const descriptor of WebAssembly.Module.imports(module)) {
  const namespace = imports[descriptor.module] ??= {};
  switch (descriptor.kind) {
    case "function":
      namespace[descriptor.name] = (...args) => hostCall(descriptor, args);
      break;
    case "table":
      namespace[descriptor.name] = new WebAssembly.Table({
        element: descriptor.name === "__wpk_fork_ref_gc_transit"
          ? "anyref"
          : "anyfunc",
        initial: 64,
      });
      break;
    case "global":
      namespace[descriptor.name] =
        descriptor.name === "__wpk_fork_module_state_table_generation_addr"
          ? new WebAssembly.Global({ value: "i64", mutable: false }, 0n)
          : new WebAssembly.Global({ value: "i32", mutable: false }, 0);
      break;
    case "tag":
      namespace[descriptor.name] = new WebAssembly.Tag({ parameters: [] });
      break;
    default:
      throw new Error(
        `unexpected import ${descriptor.module}.${descriptor.name} (${descriptor.kind})`,
      );
  }
}

instance = new WebAssembly.Instance(module, imports);
const result = instance.exports.run();
if (!Array.isArray(result) || result[0] !== 107 || result[1] !== null) {
  throw new Error(`abort restart returned ${JSON.stringify(result)}`);
}
if (instance.exports.wpk_fork_state() !== 0) {
  throw new Error("abort restart did not return the module to NORMAL");
}
if (reserveCalls !== framesBeforeFailure + 1 || forkCalls !== 2) {
  throw new Error(
    `expected ${framesBeforeFailure} successful reserves, one failure, and two fork entries; got ${reserveCalls}/${forkCalls}`,
  );
}
if (frameNextCalls !== framesBeforeFailure || frameCommitCalls !== framesBeforeFailure) {
  throw new Error(
    `expected ${framesBeforeFailure} committed and consumed frames: next=${frameNextCalls}, commit=${frameCommitCalls}`,
  );
}

// The helper selected the descriptor's header-sized abort scratch and wrote
// callee call-index zero there before restarting the live activation.
const callIndex = new DataView(instance.exports.memory.buffer)
  .getUint32(root + 8 + 4, true);
if (callIndex !== 0) {
  throw new Error(`abort scratch contains call index ${callIndex}, expected 0`);
}
"#,
    )
    .expect("write Node abort test");

    let result = Command::new("node")
        .arg("--experimental-wasm-exnref")
        .arg(directory.join("test.mjs"))
        .arg(frames_before_failure.to_string())
        .output()
        .expect("run Node abort test");
    let _ = fs::remove_dir_all(&directory);
    assert!(
        result.status.success(),
        "Node synchronous-abort restart failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr),
    );
}
