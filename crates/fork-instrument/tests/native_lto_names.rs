//! Link-time optimization renames file-local functions. The compiler facts
//! written at the link (sdk/src/plugin/KandeloCallTypes.cpp) record the
//! linked name beside the source name, which every other fact uses.
use facts::storage::FactsStore;
use fork_instrument::{Options, facts, native, streaming::scan};
use wasm_encoder::{CustomSection, Encode};

fn with_facts(wat: &str, text: &str) -> Vec<u8> {
    let mut bytes = wat::parse_str(wat).unwrap();
    let hash = facts::code_sha256(&bytes).unwrap();
    for (name, data) in [
        (facts::SECTION, text.as_bytes()),
        (facts::CODE_HASH_SECTION, hash.as_slice()),
    ] {
        bytes.push(0);
        CustomSection {
            name: name.into(),
            data: data.into(),
        }
        .encode(&mut bytes);
    }
    bytes
}

/// Two source files each had a file-local `cb`. -flto merged them, so the
/// linked module has `cb` and `cb.5`, and the facts are one chunk. The other
/// file's `cb` is cast to another type, a fact that names only `cb`.
#[test]
fn a_renamed_function_keeps_the_facts_of_its_source_name() {
    let input = with_facts(
        r#"(module (type $sig (func (param i32) (result i32)))
             (table 3 funcref) (elem (i32.const 0) $a $b $other)
             (func $a (@name "cb") (type $sig) local.get 0)
             (func $b (@name "cb.5") (type $sig) local.get 0)
             (func $other (@name "other") (type $sig) local.get 0)
             (func $caller (@name "caller") (type $sig)
               local.get 0 local.get 0 call_indirect (type $sig))
             (func $caller2 (@name "caller2") (type $sig)
               local.get 0 local.get 0 call_indirect (type $sig)))"#,
        "#kandelo-calltypes\t5\n\
         M\ta.c\nF\tcb\t1\tI\t1\tcb\nT\tcb\tA\nD\tcb\t0\t0\n\
         M\tb.c\nF\tcb\t1\tI\t1\tcb.5\tcb.5\nT\tcb\tB\nD\tcb\t0\t0\n\
         F\tother\t1\tE\t1\tother\nT\tother\tC\nD\tother\t0\t0\n\
         F\tcaller\t1\tE\t0\tcaller\nS\tcaller\t0\ti32->i32\ticall\tTo\nD\tcaller\t1\t1\n\
         F\tcaller2\t1\tE\t0\tcaller2\nS\tcaller2\t0\ti32->i32\ticall\tC\nD\tcaller2\t1\t1\n\
         #kandelo-calltypes\t5\nM\ta.c\n\
         #kandelo-calltypes\t5\nM\tb.c\nQ\tcb\tB\nW\tcb\tTo\n",
    );
    let scan = scan(&input).unwrap();
    let store = FactsStore::from_scan(&scan, Default::default()).unwrap();
    let report = store.resolve_calls(&scan, Default::default()).unwrap();
    assert_eq!((report.defined, report.bound), (5, 5));
    // `W cb To` may mean either file's `cb`; `other` was never cast.
    assert_eq!(store.targets_for(3, "i32->i32").unwrap(), Some(vec![0, 1]));
    // Neither `cb` has type C. Under its linked name alone, `cb.5` would be a
    // function without facts, which any call may reach.
    assert_eq!(store.targets_for(4, "i32->i32").unwrap(), Some(vec![2]));
}

/// The cleanup handler registered by `caller` is the second file's `cleanup`,
/// which the link renamed. The first file's `cleanup`, in the same merged
/// chunk, reaches fork.
#[test]
fn a_registered_handler_is_found_by_its_linked_name() {
    let input = with_facts(
        r#"(module (type $v (func))
             (import "kernel" "kernel_fork" (func $kernel_fork (param i32) (result i32)))
             (memory 1) (table 2 funcref) (elem (i32.const 0) $cleanup_a $cleanup_b)
             (func $cleanup_a (@name "cleanup") (type $v) (drop (call $kernel_fork (i32.const 0))))
             (func $cleanup_b (@name "cleanup.7") (type $v))
             (func $caller (call $_pthread_cleanup_pop (i32.const 1)))
             (func $_pthread_cleanup_pop (param i32) (call_indirect (type $v) (local.get 0)))
             (func $_start (export "_start") (call $caller) (call $cleanup_a)))"#,
        "#kandelo-calltypes\t5\nM\tpop.c\n\
         F\t_pthread_cleanup_pop\t1\nS\t_pthread_cleanup_pop\t0\t->\ticall\tV\nD\t_pthread_cleanup_pop\t1\t1\n\
         #kandelo-calltypes\t5\n\
         M\ta.c\nF\tcleanup\t0\tI\t1\tcleanup\nT\tcleanup\tV\nC\tcleanup\t0\tkernel_fork\nD\tcleanup\t0\t1\n\
         M\tb.c\nF\tcleanup\t0\tI\t1\tcleanup.7\tcleanup.7\nT\tcleanup\tV\nD\tcleanup\t0\t0\n\
         F\tcaller\t0\tE\t0\tcaller\nR\tcleanup\tcleanup\tcleanup.7\nC\tcaller\t0\t_pthread_cleanup_pop\nD\tcaller\t0\t1\n",
    );
    let analysis = native::analyze(&input, &Options::default(), Default::default()).unwrap();
    assert_eq!(analysis.decision.source, fork_instrument::PlanSource::Facts);
    let caller = (0..analysis.scan.functions.len() as u32)
        .find(|&f| analysis.scan.functions[f as usize].name.as_deref() == Some("caller"))
        .unwrap();
    assert!(
        !analysis.reaching.activations.contains(&caller),
        "caller kept through the other file's cleanup handler"
    );
}
