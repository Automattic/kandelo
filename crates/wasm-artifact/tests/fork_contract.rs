//! The fork-artifact contract, judged on modules generated from the ABI
//! requirement tables.

use wasm_artifact::fork_contract::{
    describe_fork_artifact_contract_failures, has_complete_fork_instrumentation,
};
use wasm_artifact::fork_support::{ForkSupport, fork_support};
use wasm_artifact::{ArtifactPolicy, ForkContractCheck, describe_artifact_policy_failures};
use kandelo_program_abi::abi::{self, ProgramArtifactValueType as P};
use kandelo_program_abi::program_extensions::fork_resume_v1 as fork_resume;

/// In bytes.
const LARGEST_FRAME: u32 = 200;

/// What to change in the otherwise complete module.
#[derive(Clone)]
struct Fixture {
    pointer_width: u8,
    memory64: Option<bool>,
    capability: Option<Vec<u8>>,
    linked_frames: Vec<u8>,
    omit_imports: Vec<&'static str>,
    kernel_fork_params: &'static str,
    types: &'static str,
    native_start: bool,
    abi_marker: bool,
    fork_resume: bool,
    unwind_tag: bool,
}

impl Fixture {
    fn new(pointer_width: u8) -> Self {
        Fixture {
            pointer_width,
            memory64: None,
            capability: Some(vec![
                abi::KANDELO_FORK_CAPABILITIES_VERSION,
                abi::KANDELO_FORK_CAP_REQUIRED_FLAGS,
            ]),
            linked_frames: linked_frame_descriptor(pointer_width),
            omit_imports: Vec::new(),
            kernel_fork_params: "i32",
            types: "",
            native_start: false,
            abi_marker: true,
            fork_resume: true,
            unwind_tag: true,
        }
    }

    fn wat(&self) -> String {
        let pw = self.pointer_width;
        let value = |ty: &P| -> &'static str {
            match ty {
                P::Pointer if pw == 8 => "i64",
                P::Pointer | P::I32 => "i32",
                P::I64 => "i64",
                P::FuncRef => "funcref",
                P::ExternRef => "externref",
                P::ExnRef => "exnref",
            }
        };
        let signature = |params: &[P], results: &[P]| -> String {
            let params: Vec<&str> = params.iter().map(value).collect();
            let results: Vec<&str> = results.iter().map(value).collect();
            format!(
                "(param {}) (result {})",
                params.join(" "),
                results.join(" ")
            )
        };

        let mut out = String::from("(module\n");
        out.push_str(&format!(
            "  (import \"kernel\" \"kernel_fork\" (func (param {}) (result i32)))\n",
            self.kernel_fork_params
        ));
        for import in abi::KANDELO_FORK_REQUIRED_IMPORTS {
            if self.omit_imports.contains(&import.name) {
                continue;
            }
            out.push_str(&format!(
                "  (import {:?} {:?} (func {}))\n",
                import.module,
                import.name,
                signature(import.params, import.results)
            ));
        }
        if self.fork_resume {
            out.push_str(&format!(
                r#"  (import "{module}" "{}" (func {}))
  (import "{module}" "{}" (func {}))
  (import "{module}" "{}" (func))
"#,
                fork_resume::FRAME_RESERVE,
                signature(&[P::Pointer], &[P::Pointer]),
                fork_resume::FRAME_COMMIT,
                signature(&[P::Pointer], &[]),
                fork_resume::RESUME_IN_PLACE,
                module = fork_resume::MODULE,
            ));
        }
        if self.unwind_tag {
            out.push_str(&format!(
                "  (import {:?} {:?} (tag))\n",
                abi::KANDELO_FORK_UNWIND_TAG_IMPORT_MODULE,
                abi::KANDELO_FORK_UNWIND_TAG_IMPORT_NAME
            ));
        }
        let memory64 = self.memory64.unwrap_or(pw == 8);
        out.push_str(if memory64 {
            "  (memory i64 1)\n"
        } else {
            "  (memory 1)\n"
        });
        out.push_str(self.types);
        out.push_str(&format!("  (table (export {:?}) 1 funcref)\n", fork_resume::IN_PLACE_TABLE));
        out.push_str(&format!(
            "  (func (export {:?}) (param i32) (result funcref) unreachable)\n",
            abi::KANDELO_FORK_FUNCTION_EXPORT
        ));
        out.push_str(&format!("  (func (export {:?}))\n", abi::INIT_MEMORY_EXPORT));
        for export in abi::KANDELO_FORK_REQUIRED_EXPORTS {
            out.push_str(&format!(
                "  (func (export {:?}) {} unreachable)\n",
                export.name,
                signature(export.params, export.results)
            ));
        }
        if self.abi_marker {
            out.push_str(&format!(
                "  (func (export \"__abi_version\") (result i32) i32.const {})\n",
                kandelo_program_abi::ABI_VERSION
            ));
        }
        if self.native_start {
            out.push_str("  (func $start)\n  (start $start)\n");
        }
        let custom = |name: &str, bytes: &[u8]| -> String {
            let escaped: String = bytes.iter().map(|b| format!("\\{b:02x}")).collect();
            format!("  (@custom {name:?} \"{escaped}\")\n")
        };
        let mut resume_header = abi::KANDELO_FORK_RESUME_HEADER_MAGIC.to_vec();
        resume_header.extend(abi::KANDELO_FORK_RESUME_HEADER_VERSION.to_le_bytes());
        resume_header.extend([0; 2]);
        resume_header.extend(LARGEST_FRAME.to_le_bytes());
        out.push_str(&custom(abi::KANDELO_FORK_RESUME_HEADER_SECTION, &resume_header));
        // The generator reads it; admission counts it.
        out.push_str(&custom(abi::KANDELO_FORK_RESUME_MAP_SECTION, &[0]));
        if let Some(capability) = &self.capability {
            out.push_str(&custom(abi::KANDELO_FORK_CAPABILITIES_SECTION, capability));
        }
        out.push_str(&custom(
            abi::KANDELO_FORK_LINKED_FRAME_FORMAT_SECTION,
            &self.linked_frames,
        ));
        out.push_str(&custom(
            abi::KANDELO_FORK_MODULE_STATE_FORMAT_SECTION,
            &module_state_descriptor(pw),
        ));
        out.push_str(&custom(
            abi::KANDELO_FORK_EXCEPTION_CODEC_SECTION,
            &[abi::KANDELO_FORK_EXCEPTION_CODEC_VERSION, 0, 0, 0, 0, 0, 0, 0],
        ));
        out.push_str(&custom(
            abi::KANDELO_FORK_IMPORTED_GLOBALS_SECTION,
            &recipe_header(
                abi::KANDELO_FORK_IMPORTED_GLOBALS_MAGIC,
                abi::KANDELO_FORK_IMPORTED_GLOBALS_VERSION,
            ),
        ));
        out.push_str(&custom(
            abi::KANDELO_FORK_IMPORTED_TABLES_SECTION,
            &recipe_header(
                abi::KANDELO_FORK_IMPORTED_TABLES_MAGIC,
                abi::KANDELO_FORK_IMPORTED_TABLES_VERSION,
            ),
        ));
        out.push_str(&custom(
            abi::KANDELO_FORK_UNWIND_TRANSPORT_SECTION,
            &[
                abi::KANDELO_FORK_UNWIND_TRANSPORT_VERSION,
                abi::KANDELO_FORK_UNWIND_TRANSPORT_PAYLOAD_ARITY,
            ],
        ));
        out.push_str(")\n");
        out
    }

    fn bytes(&self) -> Vec<u8> {
        wat::parse_str(self.wat()).unwrap_or_else(|e| panic!("{e}\n{}", self.wat()))
    }
}

fn linked_frame_descriptor(pointer_width: u8) -> Vec<u8> {
    let mut bytes = abi::KANDELO_FORK_LINKED_FRAME_FORMAT_MAGIC.to_vec();
    bytes.extend(abi::KANDELO_FORK_LINKED_FRAME_FORMAT_VERSION.to_le_bytes());
    bytes.extend(abi::KANDELO_FORK_LINKED_FRAME_DESCRIPTOR_SIZE.to_le_bytes());
    bytes.push(pointer_width);
    bytes.push(abi::KANDELO_FORK_LINKED_FRAME_RECORD_ALIGNMENT);
    bytes.extend(abi::KANDELO_FORK_LINKED_FRAME_REQUIRED_FLAGS.to_le_bytes());
    bytes.extend(
        abi::kandelo_fork_linked_chunk_header_size(pointer_width)
            .unwrap()
            .to_le_bytes(),
    );
    bytes.extend(
        abi::kandelo_fork_linked_node_header_size(pointer_width)
            .unwrap()
            .to_le_bytes(),
    );
    bytes.extend(16u32.to_le_bytes());
    bytes
}

fn module_state_descriptor(pointer_width: u8) -> Vec<u8> {
    let mut bytes = abi::KANDELO_FORK_MODULE_STATE_FORMAT_MAGIC.to_vec();
    bytes.extend(abi::KANDELO_FORK_MODULE_STATE_FORMAT_VERSION.to_le_bytes());
    bytes.extend(abi::KANDELO_FORK_MODULE_STATE_DESCRIPTOR_SIZE.to_le_bytes());
    bytes.push(pointer_width);
    bytes.push(abi::KANDELO_FORK_MODULE_STATE_RECORD_ALIGNMENT);
    bytes.extend(abi::KANDELO_FORK_MODULE_STATE_REQUIRED_FLAGS.to_le_bytes());
    bytes.extend(abi::KANDELO_FORK_MODULE_STATE_ARENA_VERSION.to_le_bytes());
    bytes.extend(abi::KANDELO_FORK_MODULE_STATE_RECORD_VERSION.to_le_bytes());
    bytes.extend(abi::KANDELO_FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET.to_le_bytes());
    bytes.extend(0u32.to_le_bytes());
    bytes
}

fn recipe_header(magic: [u8; 4], version: u16) -> Vec<u8> {
    let mut bytes = magic.to_vec();
    bytes.extend(version.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(0u32.to_le_bytes());
    bytes.extend(0u32.to_le_bytes());
    bytes
}

fn contract(fixture: &Fixture) -> Vec<String> {
    describe_fork_artifact_contract_failures(&fixture.bytes())
}

#[test]
fn accepts_the_complete_contract_for_both_pointer_widths() {
    for pointer_width in [4, 8] {
        let fixture = Fixture::new(pointer_width);
        assert_eq!(contract(&fixture), Vec::<String>::new(), "{pointer_width}");
        assert!(has_complete_fork_instrumentation(&fixture.bytes()));
        let policy = ArtifactPolicy {
            expected_abi: Some(kandelo_program_abi::ABI_VERSION),
            fork_contract: ForkContractCheck::Always,
            ..ArtifactPolicy::default()
        };
        let report = describe_artifact_policy_failures(&fixture.bytes(), &policy);
        assert_eq!(report.failures, Vec::<String>::new());
        assert!(!report.abi_marker_missing);
    }
}

#[test]
fn optional_runtime_imports_may_be_removed() {
    let mut fixture = Fixture::new(4);
    fixture.omit_imports = abi::KANDELO_FORK_REQUIRED_IMPORTS.iter().map(|import| import.name).collect();
    assert_eq!(contract(&fixture), Vec::<String>::new());
}

/// The failures of the complete module after an edit of its text.
fn edited(from: &str, to: &str) -> String {
    let wat = Fixture::new(4).wat();
    assert!(wat.contains(from), "{from}");
    describe_fork_artifact_contract_failures(&wat::parse_str(wat.replacen(from, to, 1)).unwrap()).join("\n")
}

#[test]
fn requires_each_export_once() {
    for export in abi::KANDELO_FORK_REQUIRED_EXPORTS {
        let clause = format!("(export {:?})", export.name);
        assert_eq!(
            edited(&clause, ""),
            format!("incomplete wasm-fork-instrument exports; missing {}", export.name)
        );
        assert_eq!(
            edited(&clause, &format!("{clause} {clause}")),
            format!("duplicate ABI 43 wasm-fork-instrument export {}", export.name)
        );
    }
}

#[test]
fn asks_for_the_export_that_fills_the_memory_which_alone_shows_no_support() {
    let clause = format!("(export {:?})", abi::INIT_MEMORY_EXPORT);
    assert_eq!(edited(&clause, ""), "incomplete wasm-fork-instrument exports; missing __wasm_init_memory");
    let plain = wat::parse_str(format!("(module (func {clause}))")).unwrap();
    let facts = wasm_artifact::read_artifact_facts(&plain).unwrap();
    assert_eq!(fork_support(&facts).0, ForkSupport::None);
}

#[test]
fn rejects_repeated_imports_and_another_number_of_memories() {
    let fork = r#"(import "kernel" "kernel_fork" (func (param i32) (result i32)))"#;
    assert_eq!(
        edited(fork, &format!("{fork}\n{fork}")),
        "duplicate ABI 43 process-fork import kernel.kernel_fork"
    );
    let commit = r#"(import "env" "__kandelo_fork_module_state_record_commit" (func (param i32) (result )))"#;
    assert_eq!(
        edited(commit, &format!("{commit}\n{commit}")),
        "duplicate ABI 43 fork-runtime import env.__kandelo_fork_module_state_record_commit"
    );
    for (memories, found) in [("", 0), ("(memory 1) (memory 1)", 2)] {
        assert_eq!(
            edited("(memory 1)", memories),
            format!("ABI 43 fork instrumentation requires exactly one module memory, found {found}")
        );
    }
}

#[test]
fn rejects_each_wrong_field_of_the_linked_frame_descriptor() {
    let good = linked_frame_descriptor(4);
    let with = |at: usize, value: u8| {
        let mut descriptor = good.clone();
        descriptor[at] = value;
        descriptor
    };
    for (descriptor, reason) in [
        (good[..23].to_vec(), "has 23 bytes, expected 24"),
        (with(0, 0), "has invalid magic"),
        (with(4, 2), "version 2 is unsupported"),
        (with(6, 23), "declares size 23, expected 24"),
        (with(8, 16), "pointer width 16 is unsupported"),
        (with(9, 4), "alignment 4 is unsupported"),
        (with(10, 3), "flags 0x3 do not equal required flags"),
        (with(12, 64), "header sizes do not match its 4-byte pointer width"),
        (with(16, 64), "header sizes do not match its 4-byte pointer width"),
    ] {
        let mut fixture = Fixture::new(4);
        fixture.linked_frames = descriptor;
        let failures = contract(&fixture);
        assert!(failures[0].starts_with("linked-frame descriptor"), "{failures:?}");
        assert!(failures[0].contains(reason), "{reason}: {failures:?}");
    }
    let section = format!("(@custom {:?}", abi::KANDELO_FORK_LINKED_FRAME_FORMAT_SECTION);
    assert!(edited(&section, r#"(@custom "other""#).starts_with("missing required"));
    assert!(edited(&section, &format!("{section} \"\")\n{section}")).ends_with("descriptors, expected exactly one"));
}

/// The one answer that the build tools ask for.
#[test]
fn fork_support_is_judged_by_what_a_file_is_and_needs() {
    let judge = |bytes: &[u8]| fork_support(&wasm_artifact::read_artifact_facts(bytes).unwrap());
    let answer = |wat: &str| judge(&wat::parse_str(wat).unwrap());
    let fork = r#"(import "kernel" "kernel_fork" (func (param i32) (result i32)))"#;
    let object = r#"(@custom "linking" "\02")"#;
    let library = r#"(@custom "dylink.0" (before first) "")"#;
    let misplaced = "its dylink.0 section must be the first section and the only one of that name";
    let missing = |why: &str| format!("{why} and was not prepared with wasm-fork-instrument");
    for (module, support, failures) in [
        ("(memory 1)", ForkSupport::None, vec![]),
        // The names in data are not the thing.
        (r#"(memory 1) (data (i32.const 0) "dylink.0 kandelo_fork_state")"#, ForkSupport::None, vec![]),
        (&format!("{fork} {object}"), ForkSupport::Object, vec![]),
        (r#"(import "env" "__stack_pointer" (global i32)) (@custom "reloc.CODE" "")"#, ForkSupport::Object, vec![]),
        (fork, ForkSupport::Missing, vec![missing("imports kernel.kernel_fork")]),
        (r#"(import "env" "fork" (func (result i32)))"#, ForkSupport::Missing, vec![missing("imports env.fork")]),
        (library, ForkSupport::Missing, vec![missing("is a side module")]),
        (&format!("{library} {library}"), ForkSupport::Missing, vec![missing("is a side module"), misplaced.into()]),
        (r#"(memory 1) (@custom "dylink.0" "")"#, ForkSupport::Missing, vec![missing("is a side module"), misplaced.into()]),
    ] {
        assert_eq!(answer(&format!("(module {module})")), (support, failures), "{module}");
    }

    let whole = Fixture::new(4);
    assert_eq!(judge(&whole.bytes()), (ForkSupport::Complete, vec![]));
    // It has no fork of its own: another module's may go through it.
    let inert = whole.wat().replacen("(import \"kernel\" \"kernel_fork\" (func (param i32) (result i32)))", "", 1);
    assert_eq!(answer(&inert), (ForkSupport::Complete, vec![]));
    // Any part of it makes a file answer for all of it, and so in an object.
    let part = format!(r#"(module {object} (func (export "kandelo_fork_state") (result i32) i32.const 0))"#);
    assert_eq!(answer(&part).0, ForkSupport::Incomplete);

    let side = |flags: u8| {
        let mut fixture = whole.clone();
        fixture.capability = Some(vec![abi::KANDELO_FORK_CAPABILITIES_VERSION, abi::KANDELO_FORK_CAP_REQUIRED_FLAGS | flags]);
        answer(&fixture.wat().replacen("(module", &format!("(module {library}"), 1))
    };
    assert_eq!(side(abi::KANDELO_FORK_CAP_SIDE_ENTRY), (ForkSupport::Complete, vec![]));
    let (support, failures) = side(0);
    assert_eq!((support, failures.len()), (ForkSupport::Incomplete, 1), "{failures:?}");
    assert!(failures[0].contains("omits the side-entry capability"), "{failures:?}");
}

#[test]
fn rejects_the_wrong_process_fork_signature() {
    let mut fixture = Fixture::new(4);
    fixture.kernel_fork_params = "";
    assert!(contract(&fixture).contains(
        &"ABI 43 process-fork import kernel.kernel_fork has the wrong signature; expected (i32) -> (i32)"
            .to_string()
    ));
    assert!(!has_complete_fork_instrumentation(&fixture.bytes()));
}

#[test]
fn rejects_capability_shapes_that_omit_the_safety_claim() {
    let mut fixture = Fixture::new(4);
    fixture.capability = None;
    assert!(contract(&fixture).contains(&format!(
        "missing required {} capability",
        abi::KANDELO_FORK_CAPABILITIES_SECTION
    )));
    let unsafe_state = abi::KANDELO_FORK_CAP_ON_DEMAND_RESUME;
    fixture.capability = Some(vec![abi::KANDELO_FORK_CAPABILITIES_VERSION, unsafe_state]);
    assert!(
        contract(&fixture)
            .iter()
            .any(|f| f.contains("omit required flags"))
    );
    fixture.capability = Some(vec![abi::KANDELO_FORK_CAPABILITIES_VERSION, 0x80]);
    assert!(
        contract(&fixture)
            .iter()
            .any(|f| f.ends_with("has unknown flags 0x80"))
    );
    fixture.capability = Some(vec![abi::KANDELO_FORK_CAPABILITIES_VERSION + 1, abi::KANDELO_FORK_CAP_REQUIRED_FLAGS]);
    assert!(contract(&fixture)[0].ends_with("is unsupported"));
    fixture.capability = Some(vec![abi::KANDELO_FORK_CAPABILITIES_VERSION]);
    assert!(contract(&fixture)[0].ends_with("has 1 bytes, expected 2"));
    let section = format!("(@custom {:?}", abi::KANDELO_FORK_CAPABILITIES_SECTION);
    assert!(edited(&section, &format!("{section} \"\")\n{section}")).ends_with("sections, expected exactly one"));
}

#[test]
fn a_program_that_saves_frames_claims_and_declares_it() {
    let mut without_tag = Fixture::new(4);
    without_tag.unwind_tag = false;
    assert!(
        contract(&without_tag)
            .iter()
            .any(|f| f.starts_with("missing required private fork-unwind tag import"))
    );

    let mut fixture = Fixture::new(4);
    fixture.fork_resume = false;
    assert!(contract(&fixture).contains(&format!(
        "{} claims on-demand resume without imports from {}",
        abi::KANDELO_FORK_CAPABILITIES_SECTION,
        fork_resume::MODULE
    )));

    let mut fixture = Fixture::new(4);
    let flags = abi::KANDELO_FORK_CAP_ACTIVATION_STATE_SAFE;
    fixture.capability = Some(vec![abi::KANDELO_FORK_CAPABILITIES_VERSION, flags]);
    assert!(contract(&fixture).contains(&format!(
        "{} requires the on-demand resume capability bit 0x8",
        fork_resume::MODULE
    )));
    // As every program was before on-demand resume.
    fixture.fork_resume = false;
    assert!(contract(&fixture).iter().any(|f| f.contains("omit required flags")));
}

#[test]
fn rejects_pointer_width_drift_between_descriptor_and_memory() {
    let mut fixture = Fixture::new(8);
    fixture.memory64 = Some(false);
    assert!(contract(&fixture).contains(
        &"ABI 43 linked-frame descriptor declares an 8-byte pointer but the module memory uses 4-byte addresses"
            .to_string()
    ));

    let mut fixture = Fixture::new(4);
    fixture.linked_frames = linked_frame_descriptor(8);
    let failures = contract(&fixture);
    assert!(
        failures
            .iter()
            .any(|f| f.ends_with("pointer width 4 does not match linked frames 8"))
    );
    for reason in [
        "ABI 43 wasm-fork-instrument export kandelo_fork_unwind_begin has the wrong signature; expected (i64) -> ()",
        "ABI 43 fork-runtime import env.__kandelo_fork_ref_scratch_reserve has the wrong signature; expected (i64) -> (i64)",
    ] {
        assert!(failures.iter().any(|f| f == reason), "{reason}: {failures:?}");
    }
}

/// `wasm-fork-instrument` refuses to prepare such a program; this is for one
/// that was made elsewhere.
#[test]
fn a_program_that_can_fork_has_no_wasm_gc_objects() {
    for (types, what) in [("(type (struct (field i32)))", "the struct type"), ("(type (array i8))", "the array type")] {
        let mut fixture = Fixture::new(4);
        fixture.types = types;
        let failures = contract(&fixture);
        assert!(failures.iter().any(|failure| failure.contains(what)), "{failures:?}");
    }
}
#[test]
fn a_retained_native_start_section_fails_the_contract() {
    let mut fixture = Fixture::new(4);
    fixture.native_start = true;
    assert!(
        contract(&fixture)
            .iter()
            .any(|f| f.starts_with("it has a start section"))
    );
}

#[test]
fn the_policy_judges_the_contract_only_when_asked() {
    let mut fixture = Fixture::new(4);
    fixture.types = "(type (struct))";
    let bytes = fixture.bytes();
    let skipped = describe_artifact_policy_failures(&bytes, &ArtifactPolicy::default());
    assert_eq!(skipped.failures, Vec::<String>::new());

    let judged = describe_artifact_policy_failures(
        &bytes,
        &ArtifactPolicy {
            fork_contract: ForkContractCheck::UnlessRelocatableObject,
            ..ArtifactPolicy::default()
        },
    );
    assert_eq!(judged.failures.len(), 2, "{:?}", judged.failures);
    assert!(judged.failures[1].starts_with("Fork instrumentation is versioned"));
}

#[test]
fn a_fork_artifact_without_its_abi_marker_cannot_claim_the_epoch() {
    let mut fixture = Fixture::new(4);
    fixture.abi_marker = false;
    let report = describe_artifact_policy_failures(
        &fixture.bytes(),
        &ArtifactPolicy {
            expected_abi: Some(kandelo_program_abi::ABI_VERSION),
            ..ArtifactPolicy::default()
        },
    );
    assert!(report.abi_marker_missing);
    assert_eq!(
        report.failures,
        vec![format!(
            "ABI {} fork artifact is missing __abi_version; the activation-state capability \
             epoch cannot be verified",
            kandelo_program_abi::ABI_VERSION
        )]
    );
}

#[test]
fn a_malformed_module_is_reported_not_panicked_on() {
    let failures = describe_fork_artifact_contract_failures(b"\0asm\x01\0\0\0\x01\xff");
    assert_eq!(failures.len(), 1);
    assert!(failures[0].starts_with(wasm_artifact::fork_contract::CANNOT_VALIDATE_PREFIX));
}

/// The two rules for loading a whole and current library
/// (`tests/loading.rs` has the others).
#[test]
fn a_library_that_a_forking_program_enters_must_allow_that() {
    use wasm_artifact::loading::refusals;
    let answers = |flags: u8, forks: bool| {
        let mut fixture = Fixture::new(4);
        fixture.capability = Some(vec![abi::KANDELO_FORK_CAPABILITIES_VERSION, abi::KANDELO_FORK_CAP_REQUIRED_FLAGS | flags]);
        let fork = if forks { r#"(module (import "env" "fork" (func (result i32)))"# } else { "(module" };
        let bytes = wat::parse_str(fixture.wat().replacen("(module", fork, 1)).unwrap();
        let facts = wasm_artifact::read_artifact_facts(&bytes).unwrap();
        refusals(&facts, Some(kandelo_program_abi::ABI_VERSION as i32)).map(Option::unwrap_or_default)
    };
    const BOUNDARY: &str = "fork-capable process requires the versioned side-entry boundary capability; rebuild the side module";
    const ENTRY: &str = "env.fork requires the versioned side-entry capability; rebuild with the current wasm-fork-instrument --entry env.fork";
    assert_eq!(answers(0, false), ["", "", BOUNDARY, "", "", BOUNDARY]);
    assert_eq!(answers(0, true), [ENTRY, "", ENTRY, ENTRY, "", ENTRY]);
    assert_eq!(answers(abi::KANDELO_FORK_CAP_SIDE_ENTRY, false), [""; 6]);
    assert_eq!(answers(abi::KANDELO_FORK_CAP_SIDE_ENTRY, true), [""; 6]);
}
