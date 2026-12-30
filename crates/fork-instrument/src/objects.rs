//! Objects of garbage-collected languages (Wasm GC), which cannot cross a fork.
//!
//! A forked child is a new instance. An object lives in the engine and not in
//! memory, so each one that the parent holds would have to be made again in
//! the child. Kandelo does not do that
//! (docs/future-improvements.md, "Let programs with Wasm GC objects fork").
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use crate::streaming::Scan;
use wasmparser::{AbstractHeapType, CompositeInnerType, ExternalKind, HeapType, Parser, Payload, RefType, TypeRef, ValType};

/// Refuse to prepare a module for fork that can hold such an object.
pub fn refuse(scan: &Scan<'_>) -> Result<()> {
    match find(scan)? {
        None => Ok(()),
        Some(what) => bail!(
            "a program with Wasm GC objects cannot fork in Kandelo, and neither can one that loads a library with \
             them: the module has {what}. A program that never forks may use them"
        ),
    }
}

/// How such an object can get into the module, for a person: it is made there,
/// or comes with a call, an import or an exception. A table, global or local
/// that could hold one is no way in; the SDK's runtime for fibers has such a
/// table in every program.
pub fn find(scan: &Scan<'_>) -> Result<Option<String>> {
    let types = scan.types.as_ref();
    for index in 0..types.core_type_count_in_module() {
        let ty = types.get(types.core_type_at_in_module(index)).context("a type has no definition")?;
        let kind = match ty.composite_type.inner {
            CompositeInnerType::Struct(_) => "struct",
            CompositeInnerType::Array(_) => "array",
            _ => continue,
        };
        return Ok(Some(format!("the {kind} type {index}")));
    }
    // Without those two, only the abstract types are left.
    let provider: BTreeSet<u32> = scan
        .exports
        .iter()
        .filter(|(name, kind, _)| *kind == ExternalKind::Func && name.starts_with(crate::streaming::combined::PREFIX))
        .map(|&(_, _, index)| index)
        .collect();
    let object_in = |ty: wasmparser::types::CoreTypeId| -> Result<Option<ValType>> {
        let function = types.get(ty).context("a function has no type")?.unwrap_func();
        Ok(function.params().iter().chain(function.results()).copied().find(|&ty| is_object(ty)))
    };
    for index in (0..types.function_count()).filter(|index| !provider.contains(index)) {
        if let Some(object) = object_in(types.core_function_at(index))? {
            return Ok(Some(format!("{object} in the signature of function {index}")));
        }
        let body = scan.functions[index as usize].body.as_ref();
        if body.is_some_and(|body| body.makes_object) {
            return Ok(Some(format!("an object that function {index} makes")));
        }
    }
    for index in 0..types.tag_count() {
        if let Some(object) = object_in(types.tag_at(index))? {
            return Ok(Some(format!("{object} in the exception tag {index}")));
        }
    }
    for payload in Parser::new(0).parse_all(scan.input()) {
        match payload? {
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import?;
                    let object = match import.ty {
                        TypeRef::Global(ty) => ty.content_type,
                        TypeRef::Table(ty) => ValType::Ref(ty.element_type),
                        _ => continue,
                    };
                    if is_object(object) {
                        return Ok(Some(format!("{object} in the import {}.{}", import.module, import.name)));
                    }
                }
            }
            // Nothing after the imports is of interest.
            Payload::FunctionSection(_) | Payload::CodeSectionStart { .. } => break,
            _ => {}
        }
    }
    Ok(None)
}

/// Whether some function, global, table or local could hold such an object, so
/// that the code that saves references has to name a function for it.
pub fn has_places(scan: &Scan<'_>) -> Result<bool> {
    let types = scan.types.as_ref();
    if (0..types.core_type_count_in_module()).any(|index| {
        types.get(types.core_type_at_in_module(index)).is_some_and(|ty| match &ty.composite_type.inner {
            CompositeInnerType::Func(function) => function.params().iter().chain(function.results()).any(|&ty| is_object(ty)),
            _ => true,
        })
    }) || (0..types.global_count()).any(|index| is_object(types.global_at(index).content_type))
        || (0..types.table_count()).any(|index| is_object(ValType::Ref(types.table_at(index).element_type)))
    {
        return Ok(true);
    }
    for payload in Parser::new(0).parse_all(scan.input()) {
        if let Payload::CodeSectionEntry(body) = payload? {
            for local in body.get_locals_reader()? {
                if is_object(local?.1) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Whether a value of type `ty` can be such an object, in a module without
/// struct and array types.
fn is_object(ty: ValType) -> bool {
    let ValType::Ref(ty) = ty else { return false };
    is_object_reference(ty)
}

fn is_object_reference(ty: RefType) -> bool {
    match ty.heap_type() {
        HeapType::Abstract { ty, .. } => matches!(
            ty,
            AbstractHeapType::Any
                | AbstractHeapType::Eq
                | AbstractHeapType::I31
                | AbstractHeapType::Struct
                | AbstractHeapType::Array
                | AbstractHeapType::None
        ),
        // All that are left are functions.
        HeapType::Concrete(_) | HeapType::Exact(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn found(text: &str) -> Option<String> {
        let module = wat::parse_str(text).unwrap();
        find(&crate::streaming::scan(&module).unwrap()).unwrap()
    }

    #[test]
    fn every_way_in_for_an_object_is_found() {
        for (text, what) in [
            ("(module (type (func)) (type (struct (field i32))))", "the struct type 1"),
            ("(module (type (array i8)))", "the array type 0"),
            ("(module (func) (func (param i32 anyref)))", "anyref in the signature of function 1"),
            (r#"(module (import "m" "f" (func (result i31ref))))"#, "i31ref in the signature of function 0"),
            (r#"(module (import "m" "g" (global eqref)))"#, "eqref in the import m.g"),
            (r#"(module (import "m" "t" (table 1 anyref)))"#, "anyref in the import m.t"),
            ("(module (tag (param anyref)))", "anyref in the exception tag 0"),
            ("(module (func (drop (ref.i31 (i32.const 1)))))", "an object that function 0 makes"),
        ] {
            assert_eq!(found(text).as_deref(), Some(what), "{text}");
        }
    }

    #[test]
    fn functions_exceptions_and_values_of_the_host_are_no_objects() {
        assert_eq!(found(
            r#"(module (type $f (func)) (type (func (param (ref null $f) externref exnref)))
                (global (mut externref) (ref.null extern)) (table 1 funcref) (tag (param i32))
                (func (local exnref) (local (ref null $f))))"#), None);
        // The SDK's runtime for fibers.
        let fibers = r#"(module (table 1 anyref)
            (func (export "__kandelo_local_continuation_encode_anyref") (param anyref) (result i32) unreachable))"#;
        assert_eq!(found(fibers), None);
        let has_places = |text: &str| super::has_places(&crate::streaming::scan(&wat::parse_str(text).unwrap()).unwrap()).unwrap();
        assert!(has_places(fibers));
        assert!(!has_places("(module (table 1 funcref) (func (param externref) (local exnref)))"));
    }
}
