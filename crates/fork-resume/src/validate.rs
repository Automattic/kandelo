//! Validate a module of any number of exports.

use alloc::vec::Vec;
use wasm_encoder::Encode;
use wasmparser::{
    BinaryReader, ElementSectionReader, ExternalKind, Payload, ValidPayload, Validator,
    WasmFeatures,
};

/// A [`Validator`] that leaves a module's exports to its user.
///
/// WHY: the validator adds up the sizes of the types of a module's imports and
/// exports, and refuses a sum over a million. The limit bounds the cost of
/// comparing the types of nested components; no engine has it for a module,
/// and LLVM's libMLIR exceeds it. The validator also copies every exported
/// name.
///
/// An export has one more effect: a body may use `ref.func` only for a
/// function that the module declares outside its code, and an export declares
/// one. So this declares the exported functions in an element segment, which
/// the validator takes to follow the module's own.
pub struct ModuleValidator {
    validator: Validator,
    exported: Vec<u32>,
}

impl ModuleValidator {
    pub fn new(features: WasmFeatures) -> Self {
        Self {
            validator: Validator::new_with_features(features),
            exported: Vec::new(),
        }
    }

    pub fn payload<'a>(&mut self, payload: &Payload<'a>) -> wasmparser::Result<ValidPayload<'a>> {
        match payload {
            Payload::ExportSection(section) => {
                for export in section.clone() {
                    let export = export?;
                    if matches!(export.kind, ExternalKind::Func | ExternalKind::FuncExact) {
                        self.exported.push(export.index);
                    }
                }
                return Ok(ValidPayload::Ok);
            }
            Payload::CodeSectionStart { range, .. } if !self.exported.is_empty() => {
                // One segment, declared, of function indices.
                let mut section = alloc::vec![1, 3, 0];
                self.exported.encode(&mut section);
                self.exported = Vec::new();
                self.validator
                    .element_section(&ElementSectionReader::new(BinaryReader::new(
                        &section,
                        range.start,
                    ))?)?;
            }
            _ => {}
        }
        self.validator.payload(payload)
    }

    /// The types of the module's entities so far.
    pub fn types(&self) -> Option<wasmparser::types::TypesRef<'_>> {
        self.validator.types(0)
    }

    /// The validator itself, which knows of no exports.
    pub fn validator(&mut self) -> &mut Validator {
        &mut self.validator
    }
}
