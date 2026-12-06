use super::*;
use crate::{
    module_gc_codec as abi,
    streaming::imports::{ImmutableGlobalImport, immutable_i32_import},
};

pub(in crate::streaming::gc) struct ProvenanceImports {
    activation: ImmutableGlobalImport,
    transit_get: u32,
    transit_set: u32,
    begin: u32,
    reference: u32,
    end: u32,
}
#[derive(Clone, Copy)]
pub(in crate::streaming::gc) struct ProvenanceHost {
    pub activation: u32,
    pub transit_get: u32,
    pub transit_set: u32,
    pub begin: u32,
    pub reference: u32,
    pub end: u32,
}
impl ProvenanceImports {
    pub fn reserve(
        scan: &Scan<'_>,
        inputs: &mut RuntimeInputs,
        signatures: &mut signatures::Signatures,
        budget: usize,
    ) -> Result<Self> {
        ensure!(
            inputs
                .imports
                .len()
                .checked_add(5)
                .is_some_and(|count| count <= budget / 512),
            "GC provenance imports exceed metadata budget"
        );
        let activation = immutable_i32_import(
            scan,
            &mut inputs.imports,
            abi::HOST_IMPORT_MODULE,
            wasm_posix_program_abi::abi::WPK_FORK_EXCEPTION_IMPORT_ACTIVATION,
        )?;
        // WHY: function imports, not an imported table. An imported table
        // would take index 0 and move the program's function table.
        let fork_tables = wasm_posix_program_abi::program_extensions::fork_tables_v1::MODULE;
        ensure!(
            !inputs.imports.iter().any(|import| import.module == abi::HOST_IMPORT_MODULE
                && import.name == abi::IMPORT_TRANSIT_TABLE),
            "input already imports the ABI-56 GC transit table"
        );
        let anyref = ValType::Ref(RefType::ANYREF);
        let transit_get = signatures.import(
            inputs,
            fork_tables,
            abi::IMPORT_TRANSIT_GET,
            vec![ValType::I32],
            vec![anyref],
            budget,
        )?;
        let transit_set = signatures.import(
            inputs,
            fork_tables,
            abi::IMPORT_TRANSIT_SET,
            vec![ValType::I32, anyref],
            vec![],
            budget,
        )?;
        let i = ValType::I32;
        let mut indices = Vec::new();
        for (name, params, results) in [
            (
                abi::IMPORT_PROVENANCE_BEGIN,
                vec![i, i, i, i, ValType::I64, ValType::I64, i],
                vec![i],
            ),
            (abi::IMPORT_PROVENANCE_REF, vec![i, i, i], vec![]),
            (abi::IMPORT_PROVENANCE_END, vec![i], vec![]),
        ] {
            indices.push(signatures.import(
                inputs,
                abi::HOST_IMPORT_MODULE,
                name,
                params,
                results,
                budget,
            )?);
        }
        Ok(Self {
            activation,
            transit_get,
            transit_set,
            begin: indices[0],
            reference: indices[1],
            end: indices[2],
        })
    }
    pub fn freeze(self, imports: &FrozenImports) -> Result<ProvenanceHost> {
        let index = |ordinal| {
            imports
                .index(ordinal)
                .context("GC provenance import was not frozen")
        };
        Ok(ProvenanceHost {
            activation: self.activation.resolve(imports)?,
            transit_get: index(self.transit_get)?,
            transit_set: index(self.transit_set)?,
            begin: index(self.begin)?,
            reference: index(self.reference)?,
            end: index(self.end)?,
        })
    }
}
