//! Which libraries a program may load.

use wasm_artifact::fork_contract::describe_facts_fork_contract_failures;
use wasm_artifact::loading::{CONTRACT_SECTION, Contract, Role, boundaries, contract, refusals, refuses_libraries, resumes_on_demand, role};
use wasm_artifact::{ArtifactFacts, read_artifact_facts};
use wasm_posix_program_abi::abi;
use wasm_posix_program_abi::program_extensions::{fork_resume_v1 as fork_resume, loader_v1::FORK_STAND_IN};

fn facts(body: &str) -> ArtifactFacts {
    read_artifact_facts(&wat::parse_str(format!("(module {body})")).unwrap()).unwrap()
}

/// A module with one custom section of these bytes.
fn with(name: &str, bytes: &[u8]) -> ArtifactFacts {
    let bytes: String = bytes.iter().map(|byte| format!("\\{byte:02x}")).collect();
    facts(&format!(r#"(@custom "{name}" "{bytes}")"#))
}

fn claims(flags: u8, more: &str) -> String {
    format!(r#"(@custom "{}" "\{:02x}\{flags:02x}") {more}"#, abi::WPK_FORK_CAPABILITIES_SECTION, abi::WPK_FORK_CAPABILITIES_VERSION)
}

const FORK: &str = r#"(import "kernel" "kernel_fork" (func))"#;
const CLONE: &str = r#"(import "kernel" "kernel_clone" (func))"#;

#[test]
fn a_program_has_one_role() {
    assert_eq!(role(&facts(&claims(abi::WPK_FORK_CAP_DYLINK_MAIN, FORK)), true), Role::Forking);
    // It can fork, but was not built to load libraries that do.
    assert_eq!(role(&facts(FORK), true), Role::None);
    let stand_in = facts(&format!(r#"(func (export "{FORK_STAND_IN}"))"#));
    assert_eq!(role(&stand_in, true), Role::NonForking);
    assert_eq!(role(&stand_in, false), Role::None);
    assert_eq!(role(&facts(""), true), Role::NoForkStandIn);
    assert_eq!(role(&facts(""), false), Role::None);
}

#[test]
fn a_threaded_program_without_table_barriers_loads_nothing() {
    assert!(refuses_libraries(&facts(CLONE), false));
    assert!(!refuses_libraries(&facts(CLONE), true));
    assert!(!refuses_libraries(&facts(""), false));
}

#[test]
fn on_demand_resume_is_claimed_and_declared() {
    let declared = format!(r#"(import "{}" "{}" (func (param i32)))"#, fork_resume::MODULE, fork_resume::FRAME_COMMIT);
    let on_demand = abi::WPK_FORK_CAP_ON_DEMAND_RESUME;
    assert!(resumes_on_demand(&facts(&claims(on_demand, &declared))));
    assert!(!resumes_on_demand(&facts(&claims(0, ""))));
    // One without the other is no claim, and the library is refused.
    for wrong in [claims(on_demand, ""), claims(0, &declared)] {
        assert!(!resumes_on_demand(&facts(&wrong)));
        assert!(refusals(&facts(&wrong), None).iter().all(Option::is_some));
    }
}

#[test]
fn a_contract_names_what_no_library_may_import() {
    let read = |text: &str| contract(&with(CONTRACT_SECTION, text.as_bytes()))
        .map(|contract| contract.map(|Contract { refuses_all, names }| (refuses_all, names.join(","))));
    assert_eq!(contract(&facts("")), Ok(None));
    assert_eq!(read("v1\nmode\ttraced-entries\naddress-taken\t0\nfork-returning\tfork\nfork-returning\tdaemon\n"),
        Ok(Some((false, "fork,daemon".into()))));
    assert_eq!(read("v1\nmode\ttraced-entries\naddress-taken\t1\n"), Ok(Some((true, String::new()))));
    assert_eq!(read("v1\nmode\tassume-all-entries-fork-returning\naddress-taken\t1\nfork-returning\tfork\n"), Ok(None));
    for (wrong, why) in [
        ("v2\n", "unsupported version \"v2\""),
        ("", "unsupported version \"\""),
        ("v1\nmode\tsometimes\naddress-taken\t0\n", "unknown mode \"sometimes\""),
        ("v1\nmode\ttraced-entries\n", "missing mode or address-taken record"),
        ("v1\nmode\ttraced-entries\naddress-taken\t2\n", "address-taken must be 0 or 1"),
        ("v1\nmode\ttraced-entries\naddress-taken\t0\nfork-returning\t\n", "empty fork-returning name"),
        ("v1\ncolor\tred\n", "unknown record \"color\""),
    ] {
        assert_eq!(read(wrong), Err(format!("{CONTRACT_SECTION}: {why}")));
    }
}

#[test]
fn boundaries_are_pairs() {
    let read = |bytes: &[u8]| boundaries(&with(abi::WPK_FORK_BOUNDARIES_SECTION, bytes));
    let header = |count: u8| [&b"KFSB\x01\0\0\0"[..], &[count, 0, 0, 0]].concat();
    assert_eq!(boundaries(&facts("")), Ok(vec![]));
    assert_eq!(read(&[header(2), vec![5, 0, 0, 0, 1, 0, 0, 0, 7, 1, 0, 0, 255, 255, 255, 255]].concat()),
        Ok(vec![(5, 1), (263, u32::MAX)]));
    for wrong in [b"KFSB".to_vec(), header(1), [header(0), vec![0]].concat(), vec![0; 12],
        [&b"KFSB\x02\0\0\0"[..], &[0; 4]].concat(), [&b"KFSB\x01\0\0\0"[..], &[255; 4]].concat()] {
        assert!(read(&wrong).is_err(), "{wrong:?}");
    }
}

/// A program whose sections cannot be read is refused before it runs.
#[test]
fn malformed_sections_break_the_fork_contract() {
    for (section, what) in [(abi::WPK_FORK_BOUNDARIES_SECTION, "malformed header"), (CONTRACT_SECTION, "unsupported version")] {
        let failures = describe_facts_fork_contract_failures(&with(section, b"x"));
        assert!(failures.iter().any(|failure| failure.contains(section) && failure.contains(what)), "{failures:?}");
    }
}

const PLAIN: &str = "fork-capable process requires complete ABI 43 side-boundary instrumentation; rebuild the side module with wasm-fork-instrument";
const FIBERS: &str = "this program uses fibers (guest-local continuations), so it can only load libraries prepared with wasm-fork-instrument; rebuild the library with it";
const NO_FORK: &str = "this program cannot fork, so it cannot load a library that imports env.fork; link the program with -ldl to support such libraries";
const FORKS: &str = "env.fork requires complete side-module instrumentation; rebuild with wasm-fork-instrument --entry env.fork";
const FRAMES: &str = "incomplete linked fork instrumentation imports; rebuild the module";

/// `dlerror` for programs of each role, first without fibers and then with. The
/// roles are, in order: none, `fork` fails, `fork` works, no `fork` at all.
fn answers(body: &str, declared: Option<i32>) -> [Option<String>; 8] {
    refusals(&facts(body), declared)
}

fn every(text: &str) -> [Option<String>; 8] {
    core::array::from_fn(|_| Some(text.into()))
}

fn each(texts: [&str; 8]) -> [Option<String>; 8] {
    texts.map(|text| (!text.is_empty()).then(|| text.into()))
}

fn frames(names: &[&str]) -> String {
    names.iter().map(|name| format!(r#"(import "{}" "{name}" (func))"#, abi::WPK_FORK_FRAME_IMPORT_MODULE)).collect()
}

#[test]
fn a_library_without_instrumentation_needs_a_program_without_fork_and_fibers() {
    assert_eq!(answers("", None), each(["", "", PLAIN, "", FIBERS, FIBERS, PLAIN, FIBERS]));
}

#[test]
fn a_library_that_forks_needs_instrumentation_only_where_fork_works() {
    assert_eq!(answers(r#"(import "env" "fork" (func (result i32)))"#, None),
        each([FORKS, "", PLAIN, NO_FORK, FIBERS, FIBERS, PLAIN, NO_FORK]));
}

#[test]
fn the_imports_that_save_frames_belong_together() {
    let all = [abi::WPK_FORK_FRAME_IMPORT_RESERVE, abi::WPK_FORK_FRAME_IMPORT_COMMIT, abi::WPK_FORK_FRAME_IMPORT_NEXT];
    assert_eq!(answers(&frames(&all[..2]), None), each([FRAMES, FRAMES, PLAIN, FRAMES, FIBERS, FIBERS, PLAIN, FIBERS]));
    assert_eq!(answers(&frames(&all), None)[0], None);
}

#[test]
fn a_part_of_the_fork_runtime_is_refused() {
    let [present, missing @ ..] = abi::WPK_FORK_REQUIRED_EXPORTS else { unreachable!() };
    let missing: Vec<&str> = missing.iter().map(|required| required.name).collect();
    assert_eq!(answers(&format!(r#"(func (export "{}"))"#, present.name), None),
        every(&format!("incomplete wasm-fork-instrument exports; missing {}", missing.join(", "))));
}

#[test]
fn a_wrong_claim_of_capabilities_is_refused() {
    let section = abi::WPK_FORK_CAPABILITIES_SECTION;
    let version = abi::WPK_FORK_CAPABILITIES_VERSION;
    let claim = |bytes: &str| format!(r#"(@custom "{section}" "{bytes}")"#);
    let declared = format!(r#"(import "{}" "{}" (func (param i32)))"#, fork_resume::MODULE, fork_resume::FRAME_COMMIT);
    let on_demand = abi::WPK_FORK_CAP_ON_DEMAND_RESUME;
    for (body, why) in [
        (claims(0, &claims(0, "")), format!("duplicate {section} custom sections")),
        (claim("\\01"), format!("malformed {section} custom section")),
        (claim("\\09\\00"), format!("unsupported fork-instrument capability version 9; expected {version}")),
        (claims(0x80, ""), "unknown fork-instrument capability flags 0x80".into()),
        (claims(on_demand, ""), format!("unknown fork-instrument capability flags 0x{on_demand:x}")),
        (claims(0, &declared), format!("{} requires the on-demand resume capability bit 0x{on_demand:x}", fork_resume::MODULE)),
    ] {
        assert_eq!(answers(&body, None), every(&why));
    }
}

#[test]
fn an_instrumented_library_must_be_whole_and_current() {
    let stubs: String = abi::WPK_FORK_REQUIRED_EXPORTS.iter()
        .map(|required| format!(r#"(func (export "{}"))"#, required.name)).collect();
    let host = wasm_posix_program_abi::ABI_VERSION;
    let safe = claims(abi::WPK_FORK_CAP_ACTIVATION_STATE_SAFE, &stubs);
    for (body, declared, why) in [
        (&stubs, Some(host as i32), "wasm-fork-instrument artifact lacks the ABI 43 activation-state-safe capability; rebuild the side module".into()),
        (&safe, None, "ABI 43 fork-instrumented side module is missing __abi_version; the activation-state capability epoch cannot be verified".into()),
        (&safe, Some(12), format!("fork-instrumented side module declares ABI 12, but the host requires ABI {host}")),
        (&safe, Some(host as i32), format!("invalid ABI 43 fork reconstruction contract: {}",
            describe_facts_fork_contract_failures(&facts(&safe)).join("; "))),
    ] {
        assert_eq!(answers(body, declared), every(&why));
    }
}
