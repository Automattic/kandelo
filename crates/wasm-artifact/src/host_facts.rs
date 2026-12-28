//! What a JavaScript host has to know of a program, as text it can decode.
//!
//! A host links a program: it makes the import object and routes values by the
//! exact types a program declares. `WebAssembly.Module.imports()` gives it no
//! types, and JavaScriptCore throws there for programs that can fork. It gets
//! the answers from here once per program, and hands them to every Worker that
//! runs it.
//!
//! JSON, because an engine decodes it faster than JavaScript can read records.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use crate::facts::{ArtifactFacts, BinaryValueType, DescriptorKind, FactsError};
use crate::library::Linked;
use crate::policy::ArtifactPolicyReport;
use crate::{loading, program_extensions};

/// Judge `module` as the kernel does before it runs a file, against the
/// kernel's ABI `contract` if that is given, and say what a host has to know.
///
/// A program built for a memory group says so, and is judged as one. Whoever
/// starts it has to give it a place in a group, and no other program one.
#[cfg(feature = "grouped-memory")]
pub fn judge(module: &[u8], contract: Option<&[u8]>) -> String {
    use crate::facts::read_artifact_facts;
    use crate::policy::{ArtifactPolicy, ForkContractCheck};
    use wasm_posix_program_abi::program_extensions::memory_group_v3::SECTION as MEMORY_GROUP_SECTION;

    let facts = match read_artifact_facts(module) {
        Ok(facts) => facts,
        Err(error) => return refused(error),
    };
    let policy = ArtifactPolicy {
        expected_abi: Some(wasm_posix_program_abi::ABI_VERSION),
        expected_abi_contract_digest: contract,
        // As in the kernel (`runtime_core::exec_target`).
        fork_contract: ForkContractCheck::UnlessRelocatableObject,
        ..ArtifactPolicy::default()
    };
    let grouped = crate::read_custom_section(module, MEMORY_GROUP_SECTION).is_some();
    let mut report = if grouped {
        crate::grouped_memory::describe_failures(module, &facts, &policy)
    } else {
        crate::policy::describe_facts_policy_failures(module, &facts, &policy)
    };
    report.failures.extend(crate::host_imports::needs(&facts).map(|needs| alloc::format!("the program {needs}")));
    let contract_missing = contract.is_some()
        && crate::read_custom_section(module, crate::ABI_CONTRACT_SECTION).is_none();
    program(&facts, &report, contract_missing, grouped, &crate::library::linked(module))
}

/// The answer for a file that cannot be read as a module.
pub fn refused(error: FactsError) -> String {
    let report = ArtifactPolicyReport { failures: alloc::vec![error.0], ..ArtifactPolicyReport::default() };
    program(&ArtifactFacts::default(), &report, false, false, &Linked::default())
}

/// The same facts about a shared library, which is judged when a program maps
/// it.
pub(crate) fn library(facts: &ArtifactFacts, abi: Option<i32>, grouped: bool) -> String {
    let report = ArtifactPolicyReport { declared_abi: abi, ..ArtifactPolicyReport::default() };
    program(facts, &report, false, grouped, &Linked::default())
}

/// `{"error":"…"}`.
pub fn error(error: &FactsError) -> String {
    let mut out = String::from("{\"error\":");
    text(&mut out, &error.0);
    out.push('}');
    out
}

/// `{"ptrWidth":4,"abi":56,"failures":[…],"abiMarkerMissing":false,
/// "contractMissing":false,"grouped":false,"canFork":true,"loader":3,
/// "resumesOnDemand":false,"boundaries":[[place,case],…],"libraryRole":0,
/// "refusesLibraries":false,"libraryContract":{"all":text or null,
/// "names":[name,…],"because":text} or null,
/// "resumesContinuationsAlone":false,"suspendsContinuations":false,
/// "linked":[name,…],"runPath":[directories],"imports":[[module,name,kind],…],
/// "signatures":[[params,results],…],"functions":[index into signatures,…]}`.
///
/// What it asks of libraries is in [`crate::loading`], and so are the
/// boundaries.
///
/// `functions` has one entry for each imported function, in order. A type is
/// its code, or `[code, heap type, shared]` if it needs more than one byte.
/// `kind` is the code of the binary format, and `loader` the version of the
/// library loader that the program brings, or null. `linked` names the
/// libraries that an executable was linked against, and `runPath` has its run
/// path, if it has one.
fn program(
    facts: &ArtifactFacts, report: &ArtifactPolicyReport, contract_missing: bool, grouped: bool, linked: &Linked<'_>,
) -> String {
    let mut out = String::new();
    let _ = write!(out, "{{\"ptrWidth\":{},\"abi\":", facts.pointer_width());
    match report.declared_abi {
        Some(abi) => { let _ = write!(out, "{abi}"); }
        None => out.push_str("null"),
    }
    out.push_str(",\"failures\":");
    list(&mut out, &report.failures, |out, failure| text(out, failure));
    let _ = write!(
        out, ",\"abiMarkerMissing\":{},\"contractMissing\":{contract_missing},\"grouped\":{grouped},\"canFork\":{},\"loader\":",
        report.abi_marker_missing, has_fork_runtime(facts),
    );
    match program_extensions::loader_version(facts) {
        Some(version) => { let _ = write!(out, "{version}"); }
        None => out.push_str("null"),
    }
    let _ = write!(out, ",\"resumesOnDemand\":{},\"boundaries\":", loading::resumes_on_demand(facts));
    // The policy refuses a program whose sections cannot be read.
    list(&mut out, &loading::boundaries(facts).unwrap_or_default(), |out, (place, case)| {
        let _ = write!(out, "[{place},{case}]");
    });
    let instrumented = has_fork_runtime(facts);
    let _ = write!(
        out, ",\"libraryRole\":{},\"refusesLibraries\":{},\"libraryContract\":",
        loading::role(facts, instrumented) as u8, loading::refuses_libraries(facts, instrumented),
    );
    let contract = loading::contract(facts);
    let (all, names) = match &contract {
        Ok(None) => (None, None),
        Ok(Some(contract)) => (contract.refuses_all.then_some(loading::ANY), Some(&contract.names[..])),
        Err(failure) => (Some(&failure[..]), Some(&[][..])),
    };
    match names {
        None => out.push_str("null"),
        Some(names) => {
            out.push_str("{\"all\":");
            match all {
                Some(reason) => text(&mut out, reason),
                None => out.push_str("null"),
            }
            out.push_str(",\"names\":");
            list(&mut out, names, |out, name| text(out, name));
            out.push_str(",\"because\":");
            text(&mut out, loading::NAMED);
            out.push('}');
        }
    }
    let _ = write!(
        out, ",\"resumesContinuationsAlone\":{},\"suspendsContinuations\":{},\"linked\":",
        program_extensions::resumes_continuations_alone(facts), program_extensions::suspends_continuations(facts),
    );
    list(&mut out, &linked.libraries, |out, name| text(out, name));
    out.push_str(",\"runPath\":");
    list(&mut out, linked.run_path.as_slice(), |out, directories| text(out, directories));
    out.push_str(",\"imports\":");
    list(&mut out, &facts.import_descriptors, |out, import| {
        out.push('[');
        text(out, &import.module);
        out.push(',');
        text(out, &import.name);
        let _ = write!(out, ",{}]", import.kind.code());
    });
    let mut signatures: Vec<(&[BinaryValueType], &[BinaryValueType])> = Vec::new();
    let functions: Vec<usize> = facts.function_import_entries.iter().map(|import| {
        let signature = (&import.params[..], &import.results[..]);
        signatures.iter().position(|known| *known == signature).unwrap_or_else(|| {
            signatures.push(signature);
            signatures.len() - 1
        })
    }).collect();
    out.push_str(",\"signatures\":");
    list(&mut out, &signatures, |out, (params, results)| {
        out.push('[');
        list(out, params, value_type);
        out.push(',');
        list(out, results, value_type);
        out.push(']');
    });
    out.push_str(",\"functions\":");
    list(&mut out, &functions, |out, index| { let _ = write!(out, "{index}"); });
    out.push('}');
    out
}

/// Whether the program carries the whole of what lets it fork. The policy has
/// refused one that carries a part.
pub(crate) fn has_fork_runtime(facts: &ArtifactFacts) -> bool {
    wasm_posix_program_abi::abi::WPK_FORK_REQUIRED_EXPORTS.iter().all(|required| {
        facts.export_descriptors.iter()
            .any(|export| export.kind == DescriptorKind::Function && export.name == required.name)
    })
}

fn value_type(out: &mut String, ty: &BinaryValueType) {
    let _ = match ty.heap_type {
        None => write!(out, "{}", ty.code),
        Some(heap_type) => write!(out, "[{},{heap_type},{}]", ty.code, ty.shared),
    };
}

pub(crate) fn list<T>(out: &mut String, items: &[T], mut item: impl FnMut(&mut String, &T)) {
    out.push('[');
    for (index, value) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        item(out, value);
    }
    out.push(']');
}

pub(crate) fn text(out: &mut String, value: &str) {
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            control if control < ' ' => { let _ = write!(out, "\\u{:04x}", control as u32); }
            other => out.push(other),
        }
    }
    out.push('"');
}
