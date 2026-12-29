//! The function lookup returns every function by its index, also after a
//! translation renumbers the functions.
use fork_resume::lookup::{Lookup, renumber};
use wasm_encoder::{
    CodeSection, ElementSection, Elements, ExportKind, ExportSection, Function, FunctionSection,
    ImportSection, Instruction as I, Module, TypeSection, ValType,
};
use wasm_posix_program_abi::program_extensions::fork_functions_v1 as v1;
use wasmtime::{Engine, Func, Instance, Store, Val};

/// `count` functions that return their number, then a lookup of the first
/// `total` functions, then one more function. With `import`, an imported
/// function shifts them all by one.
fn module(count: u32, lookup: &Lookup, import: bool) -> Vec<u8> {
    let shift = u32::from(import);
    let mut types = TypeSection::new();
    types.ty().function([], [ValType::I32]);
    types.ty().function([ValType::I32], [ValType::FUNCREF]);
    let mut imports = ImportSection::new();
    if import {
        imports.import("host", "f", wasm_encoder::EntityType::Function(0));
    }
    let mut functions = FunctionSection::new();
    let mut code = CodeSection::new();
    let returns = |value: u32| {
        let mut body = Function::new([]);
        body.instruction(&I::I32Const(value as i32))
            .instruction(&I::End);
        body
    };
    for number in 0..count {
        functions.function(0);
        code.function(&returns(number));
    }
    for ordinal in 0..lookup.functions() {
        functions.function(1);
        code.function(&lookup.body(ordinal));
    }
    functions.function(0);
    code.function(&returns(count));
    let mut exports = ExportSection::new();
    exports.export(v1::LOOKUP, ExportKind::Func, lookup.entry());
    let mut elements = ElementSection::new();
    let returned: Vec<u32> = (0..count + shift).collect();
    elements.declared(Elements::Functions(returned.into()));
    let mut module = Module::new();
    module.section(&types);
    if import {
        module.section(&imports);
    }
    module
        .section(&functions)
        .section(&exports)
        .section(&elements)
        .section(&code);
    module.finish()
}

/// What the lookup of `bytes` returns for `index`: the number that function
/// returns when called, or none for null.
fn found(bytes: &[u8], indices: impl IntoIterator<Item = u32>) -> Vec<Option<i32>> {
    let engine = Engine::default();
    let module = wasmtime::Module::new(&engine, bytes).unwrap();
    let mut store = Store::new(&engine, ());
    let host = Func::wrap(&mut store, || -1i32);
    let imports: Vec<_> = module.imports().map(|_| host.into()).collect();
    let instance = Instance::new(&mut store, &module, &imports).unwrap();
    let lookup = instance
        .get_typed_func::<u32, Option<Func>>(&mut store, v1::LOOKUP)
        .unwrap();
    let mut numbers = Vec::new();
    for index in indices {
        let function = lookup.call(&mut store, index).unwrap();
        numbers.push(function.map(|function| {
            let mut result = [Val::I32(0)];
            function.call(&mut store, &[], &mut result).unwrap();
            result[0].unwrap_i32()
        }));
    }
    numbers
}

#[test]
fn every_function_is_found_and_nothing_past_the_last() {
    for count in [1, 2, 63, 64, 65, 128, 4095, 4096, 5000] {
        let lookup = Lookup::new(count, count);
        let bytes = module(count, &lookup, false);
        let expected: Vec<_> = (0..count as i32).map(Some).collect();
        assert_eq!(found(&bytes, 0..count), expected, "{count} functions");
        let past = [count, count + 1, count * 2, 1 << 31, u32::MAX];
        assert_eq!(found(&bytes, past), [None; 5], "{count} functions");
    }
}

/// A lookup compiles its export and one part, so neither may be large.
#[test]
fn large_programs_have_many_small_parts() {
    let lookup = Lookup::new(150_000, 150_000);
    let largest = (0..lookup.functions())
        .map(|ordinal| lookup.body(ordinal).byte_len())
        .max();
    assert!(
        (350..450).contains(&lookup.functions()),
        "{}",
        lookup.functions()
    );
    assert!(largest.unwrap() < 8192, "{largest:?}");
}

#[test]
fn a_renumbered_lookup_returns_functions_by_their_new_index() {
    for count in [1, 65, 5000] {
        // Written for the program without the import, except for its place.
        let lookup = Lookup::new(count, count + 1);
        let bytes = renumber(&module(count, &lookup, true)).unwrap();
        // The import is first, and the function after the lookup is new.
        let expected: Vec<_> = (-1..count as i32).map(Some).collect();
        assert_eq!(found(&bytes, 0..=count), expected, "{count} functions");
        let last = count + 1 + lookup.functions();
        assert_eq!(found(&bytes, [last, last + 1]), [Some(count as i32), None]);
    }
}
