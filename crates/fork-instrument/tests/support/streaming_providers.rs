//! The native exception provider and table state, composed with frozen runtime
//! controls.
use fork_instrument::{module_exception_codec, streaming::*};
#[path = "streaming_roots.rs"]
mod roots;
#[path = "streaming_tables.rs"]
mod tables;

#[path = "streaming_providers_emit.rs"]
mod emission;
use emission::Provider;

pub fn emit_tables(input: &[u8]) -> Vec<u8> {
    emit(input, false)
}
/// For a module without a memory of its own, which gets one of the width `wide`.
pub fn emit_staged_tables(input: &[u8], wide: bool) -> Vec<u8> {
    emit(input, wide)
}
fn emit(input: &[u8], staging_wide: bool) -> Vec<u8> {
    let scan = scan(input).unwrap();
    let source_types = SourceTypes::new(&scan);
    let mut inputs = RuntimeInputs::default();
    let first_exception = helper_count(false, false);
    if staging_wide {
        assert_eq!(scan.types.as_ref().memory_count(), 0);
        inputs.imports.push(PlannedImport {
            module: "env".into(),
            name: "memory".into(),
            ty: wasm_encoder::EntityType::Memory(wasm_encoder::MemoryType {
                minimum: 0,
                maximum: Some(65536),
                memory64: true,
                shared: true,
                page_size_log2: None,
            }),
        });
        inputs.staging_memory = Some(0);
    }
    let root_imports = RootStateImports::append(&scan, &mut inputs, 1 << 20).unwrap();
    let table_imports = TableStateImports::append(&scan, &mut inputs, 1 << 20).unwrap();
    let exception_imports = NativeExceptionImports::append(&scan, &mut inputs, 1 << 20).unwrap();
    inputs.helper_codecs.exnref = Some(CodecPair {
        encode: first_exception,
        decode: first_exception + 1,
    });
    inputs.helper_codecs.cleanup = Some(first_exception + 6);
    let mut runtime = NativeRuntime::plan(&scan, inputs, 1 << 20).unwrap();
    let imports = runtime.imports_plan().clone();
    let mut module = ModuleDeclarationBuilder::from_frozen(
        &scan,
        Some(&imports),
        runtime.local_declarations().clone(),
        1 << 20,
    )
    .unwrap();
    let references = runtime.indices().codecs;
    let first_type = scan.types.as_ref().core_type_count_in_module()
        + runtime.function_declarations().type_count();
    let exception = NativeExceptionCodec::plan(
        &scan,
        &source_types,
        &mut runtime,
        &exception_imports,
        &imports,
        references,
        &mut module,
        first_type,
        imports.helper_function_base() + first_exception,
        Default::default(),
    )
    .unwrap();
    let after = |parts: &[&FrozenDeclarations]| {
        let count = |of: fn(&FrozenDeclarations) -> u32| parts.iter().map(|part| of(part)).sum::<u32>();
        (first_type + count(|part| part.type_count()),
            imports.helper_function_base() + first_exception + count(|part| part.function_count()))
    };
    let (ty, function) = after(&[exception.declarations()]);
    let roots = roots::Components::plan(&scan, &mut runtime, &root_imports, &mut module, ty, function);
    let (ty, function) = after(&[exception.declarations(), &roots.declarations]);
    let tables = tables::Components::plan(
        &scan, &mut runtime, &root_imports, &table_imports, &roots.roots, &roots.bootstrap, &mut module, ty, function);
    declare_function_catalog(&scan, &mut runtime, &mut module, roots.bootstrap.parent, 1 << 20).unwrap();
    let declarations = FrozenDeclarations::concatenate(
        &[runtime.function_declarations(), exception.declarations(), &roots.declarations, &tables.declarations], 1 << 20).unwrap();
    let descriptors = [
        (module_exception_codec::FORMAT_SECTION, exception.descriptor().unwrap()),
        (wasm_posix_program_abi::abi::KANDELO_FORK_IMPORTED_GLOBALS_SECTION, roots.roots.imported_globals_descriptor().to_vec()),
        (wasm_posix_program_abi::abi::KANDELO_FORK_IMPORTED_TABLES_SECTION, tables.tables.imported_tables_descriptor().to_vec()),
    ];
    let mut transform = Provider {
        runtime,
        exception,
        first_exception,
        roots,
        tables,
        declarations,
        module: module.freeze(),
    };
    let mut output = Vec::new();
    emit_remapped(&scan, &mut transform, &mut output, Default::default()).unwrap();
    let mut metadata = wasm_encoder::Module::new();
    for (name, data) in descriptors {
        metadata.section(&wasm_encoder::CustomSection {
            name: name.into(),
            data: data.into(),
        });
    }
    output.extend_from_slice(&metadata.finish()[8..]);
    wasmparser::Validator::new_with_features(features())
        .validate_all(&output)
        .unwrap();
    output
}
