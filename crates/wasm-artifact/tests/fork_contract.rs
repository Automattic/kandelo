//! The fork-artifact contract, judged on modules generated from the ABI
//! requirement tables.

use wasm_artifact::fork_contract::{
    describe_fork_artifact_contract_failures, has_complete_fork_instrumentation,
};
use wasm_artifact::{ArtifactPolicy, ForkContractCheck, describe_artifact_policy_failures};
use wasm_posix_program_abi::abi::{self, ProgramArtifactValueType as P};
use wasm_posix_program_abi::program_extensions::fork_resume_v1 as fork_resume;

/// What to change in the otherwise complete module.
#[derive(Clone)]
struct Fixture {
    pointer_width: u8,
    memory64: Option<bool>,
    capability: Option<Vec<u8>>,
    linked_frames: Vec<u8>,
    omit_imports: Vec<&'static str>,
    kernel_fork_params: &'static str,
    static_root_element: &'static str,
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
                abi::WPK_FORK_CAPABILITIES_VERSION,
                abi::WPK_FORK_CAP_REQUIRED_FLAGS,
            ]),
            linked_frames: linked_frame_descriptor(pointer_width),
            omit_imports: Vec::new(),
            kernel_fork_params: "i32",
            static_root_element: "anyref",
            native_start: false,
            abi_marker: true,
            fork_resume: false,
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
                P::AnyRef => "anyref",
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
        for import in abi::WPK_FORK_REQUIRED_IMPORTS {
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
        for table in abi::WPK_FORK_REQUIRED_TABLE_IMPORTS {
            out.push_str(&format!(
                "  (import {:?} {:?} (table {} {}))\n",
                table.module,
                table.name,
                table.minimum,
                value(&table.element)
            ));
        }
        if self.fork_resume {
            out.push_str(&format!(
                "  (import {:?} {:?} (func (param i32) (result i32)))\n",
                fork_resume::MODULE,
                fork_resume::FRAME_RESERVE
            ));
        }
        if self.unwind_tag {
            out.push_str(&format!(
                "  (import {:?} {:?} (tag))\n",
                abi::WPK_FORK_UNWIND_TAG_IMPORT_MODULE,
                abi::WPK_FORK_UNWIND_TAG_IMPORT_NAME
            ));
        }
        let memory64 = self.memory64.unwrap_or(pw == 8);
        out.push_str(if memory64 {
            "  (memory i64 1)\n"
        } else {
            "  (memory 1)\n"
        });
        out.push_str(&format!(
            "  (table (export {:?}) 0 0 {})\n",
            abi::WPK_FORK_STATIC_ROOT_CATALOG_EXPORT,
            self.static_root_element
        ));
        for export in abi::WPK_FORK_REQUIRED_EXPORTS {
            out.push_str(&format!(
                "  (func (export {:?}) {} unreachable)\n",
                export.name,
                signature(export.params, export.results)
            ));
        }
        if self.abi_marker {
            out.push_str(&format!(
                "  (func (export \"__abi_version\") (result i32) i32.const {})\n",
                wasm_posix_program_abi::ABI_VERSION
            ));
        }
        if self.native_start {
            out.push_str("  (func $start)\n  (start $start)\n");
        }
        let custom = |name: &str, bytes: &[u8]| -> String {
            let escaped: String = bytes.iter().map(|b| format!("\\{b:02x}")).collect();
            format!("  (@custom {name:?} \"{escaped}\")\n")
        };
        if let Some(capability) = &self.capability {
            out.push_str(&custom(abi::WPK_FORK_CAPABILITIES_SECTION, capability));
        }
        out.push_str(&custom(
            abi::WPK_FORK_LINKED_FRAME_FORMAT_SECTION,
            &self.linked_frames,
        ));
        out.push_str(&custom(
            abi::WPK_FORK_MODULE_STATE_FORMAT_SECTION,
            &module_state_descriptor(pw),
        ));
        out.push_str(&custom(
            abi::WPK_FORK_EXCEPTION_CODEC_SECTION,
            &[abi::WPK_FORK_EXCEPTION_CODEC_VERSION, 0, 0, 0, 0, 0, 0, 0],
        ));
        out.push_str(&custom(
            abi::WPK_FORK_IMPORTED_GLOBALS_SECTION,
            &recipe_header(
                abi::WPK_FORK_IMPORTED_GLOBALS_MAGIC,
                abi::WPK_FORK_IMPORTED_GLOBALS_VERSION,
            ),
        ));
        out.push_str(&custom(
            abi::WPK_FORK_IMPORTED_TABLES_SECTION,
            &recipe_header(
                abi::WPK_FORK_IMPORTED_TABLES_MAGIC,
                abi::WPK_FORK_IMPORTED_TABLES_VERSION,
            ),
        ));
        let mut static_root = abi::WPK_FORK_STATIC_ROOT_CATALOG_MAGIC.to_vec();
        static_root.extend(abi::WPK_FORK_STATIC_ROOT_CATALOG_VERSION.to_le_bytes());
        static_root.extend(abi::WPK_FORK_STATIC_ROOT_CATALOG_HEADER_SIZE.to_le_bytes());
        static_root.extend(0u32.to_le_bytes());
        out.push_str(&custom(
            abi::WPK_FORK_STATIC_ROOT_CATALOG_SECTION,
            &static_root,
        ));
        out.push_str(&custom(
            abi::WPK_FORK_UNWIND_TRANSPORT_SECTION,
            &[
                abi::WPK_FORK_UNWIND_TRANSPORT_VERSION,
                abi::WPK_FORK_UNWIND_TRANSPORT_PAYLOAD_ARITY,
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
    let mut bytes = abi::WPK_FORK_LINKED_FRAME_FORMAT_MAGIC.to_vec();
    bytes.extend(abi::WPK_FORK_LINKED_FRAME_FORMAT_VERSION.to_le_bytes());
    bytes.extend(abi::WPK_FORK_LINKED_FRAME_DESCRIPTOR_SIZE.to_le_bytes());
    bytes.push(pointer_width);
    bytes.push(abi::WPK_FORK_LINKED_FRAME_RECORD_ALIGNMENT);
    bytes.extend(abi::WPK_FORK_LINKED_FRAME_REQUIRED_FLAGS.to_le_bytes());
    bytes.extend(
        abi::wpk_fork_linked_chunk_header_size(pointer_width)
            .unwrap()
            .to_le_bytes(),
    );
    bytes.extend(
        abi::wpk_fork_linked_node_header_size(pointer_width)
            .unwrap()
            .to_le_bytes(),
    );
    bytes.extend(16u32.to_le_bytes());
    bytes
}

fn module_state_descriptor(pointer_width: u8) -> Vec<u8> {
    let mut bytes = abi::WPK_FORK_MODULE_STATE_FORMAT_MAGIC.to_vec();
    bytes.extend(abi::WPK_FORK_MODULE_STATE_FORMAT_VERSION.to_le_bytes());
    bytes.extend(abi::WPK_FORK_MODULE_STATE_DESCRIPTOR_SIZE.to_le_bytes());
    bytes.push(pointer_width);
    bytes.push(abi::WPK_FORK_MODULE_STATE_RECORD_ALIGNMENT);
    bytes.extend(abi::WPK_FORK_MODULE_STATE_REQUIRED_FLAGS.to_le_bytes());
    bytes.extend(abi::WPK_FORK_MODULE_STATE_ARENA_VERSION.to_le_bytes());
    bytes.extend(abi::WPK_FORK_MODULE_STATE_RECORD_VERSION.to_le_bytes());
    bytes.extend(abi::WPK_FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET.to_le_bytes());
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
            expected_abi: Some(wasm_posix_program_abi::ABI_VERSION),
            fork_contract: ForkContractCheck::Always,
            ..ArtifactPolicy::default()
        };
        let report = describe_artifact_policy_failures(&fixture.bytes(), &policy);
        assert_eq!(report.failures, Vec::<String>::new());
        assert!(!report.abi_marker_missing);
    }
}

#[test]
fn optional_runtime_imports_may_be_removed_but_not_part_of_the_frame_core() {
    let mut fixture = Fixture::new(4);
    fixture.omit_imports = abi::WPK_FORK_REQUIRED_IMPORTS
        .iter()
        .map(|import| import.name)
        .filter(|name| !wasm_artifact::fork_contract::CORE_FRAME_IMPORT_NAMES.contains(name))
        .collect();
    assert_eq!(contract(&fixture), Vec::<String>::new());

    fixture.omit_imports.push(abi::WPK_FORK_FRAME_IMPORT_COMMIT);
    assert!(contract(&fixture).contains(&format!(
        "incomplete fork linked-frame imports; missing env.{}",
        abi::WPK_FORK_FRAME_IMPORT_COMMIT
    )));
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
        abi::WPK_FORK_CAPABILITIES_SECTION
    )));
    fixture.capability = Some(vec![abi::WPK_FORK_CAPABILITIES_VERSION, 0]);
    assert!(
        contract(&fixture)
            .iter()
            .any(|f| f.contains("omit required activation-state safety flags"))
    );
    fixture.capability = Some(vec![abi::WPK_FORK_CAPABILITIES_VERSION, 0x80]);
    assert!(
        contract(&fixture)
            .iter()
            .any(|f| f.ends_with("has unknown flags 0x80"))
    );
}

#[test]
fn a_program_resumed_on_demand_claims_and_declares_it() {
    // The host stores its frames, so it imports none of the `env` core.
    let mut fixture = Fixture::new(4);
    fixture.fork_resume = true;
    fixture.omit_imports = wasm_artifact::fork_contract::CORE_FRAME_IMPORT_NAMES.to_vec();
    let flags = abi::WPK_FORK_CAP_REQUIRED_FLAGS;
    let on_demand = flags | abi::WPK_FORK_CAP_ON_DEMAND_RESUME;
    fixture.capability = Some(vec![abi::WPK_FORK_CAPABILITIES_VERSION, on_demand]);
    assert_eq!(contract(&fixture), Vec::<String>::new());

    let mut without_tag = fixture.clone();
    without_tag.unwind_tag = false;
    assert!(
        contract(&without_tag)
            .iter()
            .any(|f| f.starts_with("missing required private fork-unwind tag import"))
    );

    let mut undeclared = fixture.clone();
    undeclared.fork_resume = false;
    assert!(
        contract(&undeclared)
            .iter()
            .any(|f| f.ends_with("has unknown flags 0xc"))
    );

    fixture.capability = Some(vec![abi::WPK_FORK_CAPABILITIES_VERSION, flags]);
    assert!(contract(&fixture).contains(&format!(
        "{} requires the on-demand resume capability bit 0x8",
        fork_resume::MODULE
    )));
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
    assert!(
        failures
            .iter()
            .any(|f| f.starts_with("ABI 43 wasm-fork-instrument export"))
    );
}

#[test]
fn requires_an_anyref_static_root_catalog() {
    let mut fixture = Fixture::new(4);
    fixture.static_root_element = "eqref";
    assert!(contract(&fixture).contains(&format!(
        "{} must be a fixed table32 anyref catalog of length 0",
        abi::WPK_FORK_STATIC_ROOT_CATALOG_EXPORT
    )));
}

#[test]
fn a_retained_native_start_section_fails_the_contract() {
    let mut fixture = Fixture::new(4);
    fixture.native_start = true;
    assert!(
        contract(&fixture)
            .iter()
            .any(|f| f.starts_with("ABI 43 fork artifact retains 1 native Wasm start section;"))
    );
}

#[test]
fn the_policy_judges_the_contract_only_when_asked() {
    let mut fixture = Fixture::new(4);
    fixture.capability = None;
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
            expected_abi: Some(wasm_posix_program_abi::ABI_VERSION),
            ..ArtifactPolicy::default()
        },
    );
    assert!(report.abi_marker_missing);
    assert_eq!(
        report.failures,
        vec![format!(
            "ABI {} fork artifact is missing __abi_version; the activation-state capability \
             epoch cannot be verified",
            wasm_posix_program_abi::ABI_VERSION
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
        fixture.capability = Some(vec![abi::WPK_FORK_CAPABILITIES_VERSION, abi::WPK_FORK_CAP_REQUIRED_FLAGS | flags]);
        let fork = if forks { r#"(module (import "env" "fork" (func (result i32)))"# } else { "(module" };
        let bytes = wat::parse_str(fixture.wat().replacen("(module", fork, 1)).unwrap();
        let facts = wasm_artifact::read_artifact_facts(&bytes).unwrap();
        refusals(&facts, Some(wasm_posix_program_abi::ABI_VERSION as i32)).map(Option::unwrap_or_default)
    };
    const BOUNDARY: &str = "fork-capable process requires the versioned side-entry boundary capability; rebuild the side module";
    const ENTRY: &str = "env.fork requires the versioned side-entry capability; rebuild with the current wasm-fork-instrument --entry env.fork";
    const NO_FORK: &str = "this program cannot fork, so it cannot load a library that imports env.fork; link the program with -ldl to support such libraries";
    assert_eq!(answers(0, false), ["", "", BOUNDARY, "", "", "", BOUNDARY, ""]);
    assert_eq!(answers(0, true), [ENTRY, "", ENTRY, NO_FORK, ENTRY, "", ENTRY, NO_FORK]);
    assert_eq!(answers(abi::WPK_FORK_CAP_SIDE_ENTRY, false), [""; 8]);
    assert_eq!(answers(abi::WPK_FORK_CAP_SIDE_ENTRY, true), ["", "", "", NO_FORK, "", "", "", NO_FORK]);
}
