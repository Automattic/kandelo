//! GLSL ES 3.00's storage qualifiers on declarations (GLSL ES 3.00.6
//! §4.3.4–§4.3.9): where `in`, `out` and `uniform` may be used, the
//! layout, interpolation and invariance qualifiers each takes, the types
//! each allows, and uniform blocks (§4.3.7).
//!
//! A vertex `in` is stored as an [`Storage::Attribute`] and a vertex `out`
//! or fragment `in` as a [`Storage::Varying`], since they are what 1.00's
//! attributes and varyings are to the linker; a fragment `out` is a
//! [`Storage::Output`].

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::Stage;
use crate::ast::*;
use crate::check::{Checker, MAX_DRAW_BUFFERS_300};
use crate::scope::{Entry, Storage, Variable};
use crate::source::SourceLoc;
use crate::symbol::Symbol;
use crate::types::{Base, Field, Scalar, StructDef, StructId, Type};

/// How a uniform block lays out its members (§4.3.8.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Packing {
    #[default]
    Shared,
    Packed,
    Std140,
}

/// The layout qualifiers a block, its default or a member declares, each
/// one the last of its kind in the list (§4.3.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockLayout {
    pub packing: Option<Packing>,
    pub row_major: Option<bool>,
}

/// A uniform block (§4.3.7).
#[derive(Clone, Debug, PartialEq)]
pub struct UniformBlock {
    pub name: Symbol,
    /// The instance name, if the block has one.
    pub instance: Option<Symbol>,
    /// The block array's size, if it is one.
    pub array: Option<u32>,
    pub packing: Packing,
    /// The block's matrix order (its own layout qualifier, else the
    /// default's): blocks of one name in two shaders must agree on it
    /// even when no member is a matrix (§4.3.7).
    pub row_major: bool,
    pub members: Vec<BlockMember>,
    /// The structure an instance's value has: one field per member.
    pub ty: StructId,
    pub loc: SourceLoc,
}

/// One member of a uniform block.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockMember {
    pub name: Symbol,
    pub ty: Type,
    pub precision: Option<Precision>,
    /// A matrix member (or a structure holding matrices) is stored
    /// row-major.
    pub row_major: bool,
}

/// What a GLSL ES 3.00 variable declaration's qualifier says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VarQualifiers {
    pub storage: Storage,
    pub invariant: bool,
    pub interpolation: Option<Interpolation>,
    pub centroid: bool,
    pub location: Option<u32>,
}

/// Which layout qualifiers a declaration may take.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LayoutUse {
    /// `location`: a vertex input or fragment output.
    Location,
    /// A block or the default block layout: packing and matrix order.
    Block,
    /// A block member: matrix order.
    Member,
}

impl Checker<'_> {
    /// The storage and other qualifiers of a GLSL ES 3.00 variable
    /// declaration, checked against each other, the stage and the scope;
    /// `None` after an error.
    pub(crate) fn qualifiers_300(
        &mut self,
        q: Option<&Qualifier>,
        global: bool,
    ) -> Option<VarQualifiers> {
        let Some(q) = q else {
            return Some(VarQualifiers {
                storage: Storage::Temporary,
                invariant: false,
                interpolation: None,
                centroid: false,
                location: None,
            });
        };
        let vertex = self.stage == Stage::Vertex;
        let (storage, what) = match q.kind {
            Some(StorageQualifier::Const) => (Storage::Const, "a const variable"),
            Some(StorageQualifier::Uniform) => (Storage::Uniform, "a uniform"),
            Some(StorageQualifier::In) if vertex => (Storage::Attribute, "a vertex input"),
            Some(StorageQualifier::In) => (Storage::Varying, "a fragment input"),
            Some(StorageQualifier::Out) if vertex => (Storage::Varying, "a vertex output"),
            Some(StorageQualifier::Out) => (Storage::Output, "a fragment output"),
            // The parser gives a declaration a storage qualifier whenever
            // it has any other, and 1.00's are reserved words in 3.00.
            _ => {
                self.error(q.loc, "a declaration needs a storage qualifier (§4.7)");
                return None;
            }
        };
        if !global && storage != Storage::Const {
            let message =
                format!("a local variable can only be const; {what} must be global (§4.3)");
            self.error(q.loc, message);
            return None;
        }
        let output = matches!(
            (storage, vertex),
            (Storage::Varying, true) | (Storage::Output, false)
        );
        if q.invariant && !output {
            let message = format!("'invariant' applies only to outputs, not to {what} (§4.6.1)");
            self.error(q.loc, message);
            return None;
        }
        let interpolated = storage == Storage::Varying;
        if (q.interpolation.is_some() || q.centroid) && !interpolated {
            let word = match q.interpolation {
                Some(Interpolation::Smooth) => "smooth",
                Some(Interpolation::Flat) => "flat",
                None => "centroid",
            };
            let message = format!(
                "'{word}' applies only to vertex outputs and fragment inputs, not to {what} \
                 (§4.3.9)"
            );
            self.error(q.loc, message);
            return None;
        }
        let mut location = None;
        if !q.layout.is_empty() {
            let located = matches!(storage, Storage::Attribute | Storage::Output);
            if !located {
                let message = if storage == Storage::Uniform {
                    String::from(
                        "layout qualifiers apply to uniform blocks, not to uniform variables \
                         (§4.3.8.3)",
                    )
                } else {
                    format!(
                        "layout qualifiers apply to vertex inputs, fragment outputs and uniform \
                         blocks, not to {what} (§4.3.8)"
                    )
                };
                self.error(q.loc, message);
                return None;
            }
            location = Some(self.layout_ids(&q.layout, LayoutUse::Location)?.0);
        }
        Some(VarQualifiers {
            storage,
            invariant: q.invariant,
            interpolation: q.interpolation,
            centroid: q.centroid,
            location: location.flatten(),
        })
    }

    /// Checks layout qualifier ids against where they are used (§4.3.8):
    /// the `location`, and the block layout, they declare.
    fn layout_ids(
        &mut self,
        ids: &[LayoutId],
        used: LayoutUse,
    ) -> Option<(Option<u32>, BlockLayout)> {
        let mut location = None;
        let mut layout = BlockLayout::default();
        for id in ids {
            let name = &self.symbols[id.name.sym];
            let (applies, takes_value) = match name {
                "location" => (used == LayoutUse::Location, true),
                "shared" | "packed" | "std140" => (used == LayoutUse::Block, false),
                "row_major" | "column_major" => (used != LayoutUse::Location, false),
                _ => {
                    let message = format!(
                        "{} is not a layout qualifier (§4.3.8)",
                        self.quote(id.name.sym)
                    );
                    self.error(id.name.loc, message);
                    return None;
                }
            };
            let target = match used {
                LayoutUse::Location => "a vertex input or fragment output",
                LayoutUse::Block => "a uniform block",
                LayoutUse::Member => "a uniform block member",
            };
            if !applies {
                let message = format!(
                    "layout qualifier {} does not apply to {target} (§4.3.8)",
                    self.quote(id.name.sym)
                );
                self.error(id.name.loc, message);
                return None;
            }
            match (takes_value, id.value) {
                (true, None) => {
                    let message = format!(
                        "layout qualifier {} needs a value: {}(location = n) (§4.3.8)",
                        self.quote(id.name.sym),
                        "layout"
                    );
                    self.error(id.name.loc, message);
                    return None;
                }
                (false, Some(_)) => {
                    let message = format!(
                        "layout qualifier {} takes no value (§4.3.8)",
                        self.quote(id.name.sym)
                    );
                    self.error(id.name.loc, message);
                    return None;
                }
                _ => {}
            }
            match &self.symbols[id.name.sym] {
                "location" => location = id.value,
                "shared" => layout.packing = Some(Packing::Shared),
                "packed" => layout.packing = Some(Packing::Packed),
                "std140" => layout.packing = Some(Packing::Std140),
                "row_major" => layout.row_major = Some(true),
                _ => layout.row_major = Some(false),
            }
        }
        Some((location, layout))
    }

    /// Why a GLSL ES 3.00 variable of `storage` cannot have type `ty`, if
    /// it cannot (§4.3.4, §4.3.6).
    pub(crate) fn storage_type_error_300(&self, q: &VarQualifiers, ty: Type) -> Option<String> {
        let name = self.type_name(ty);
        // A float, int or uint scalar or vector, or (`matrices`) a matrix.
        let basic = |t: Type, matrices: bool| {
            !t.is_array()
                && match t.base {
                    Base::Scalar(s) | Base::Vector(s, _) => s != Scalar::Bool,
                    Base::Matrix(..) => matrices,
                    _ => false,
                }
        };
        let integer = |t: Type| matches!(t.scalar_type(), Some(Scalar::Int | Scalar::Uint));
        match q.storage {
            Storage::Attribute => {
                if ty.is_array() {
                    return Some(String::from("a vertex input cannot be an array (§4.3.4)"));
                }
                if !basic(ty, true) {
                    return Some(format!(
                        "a vertex input can only be a float, int or uint scalar or vector, or a \
                         matrix, not {name} (§4.3.4)"
                    ));
                }
                None
            }
            Storage::Varying => {
                let what = if self.stage == Stage::Vertex {
                    "a vertex output"
                } else {
                    "a fragment input"
                };
                let element = ty.element();
                let (ok, has_integer) = match element.base {
                    Base::Struct(id) if !ty.is_array() => {
                        let fields = &self.types.get_struct(id).fields;
                        (
                            fields.iter().all(|f| basic(f.ty, true)),
                            fields.iter().any(|f| integer(f.ty)),
                        )
                    }
                    _ => (basic(element, true), integer(element)),
                };
                if !ok {
                    return Some(format!(
                        "{what} can only be a float, int or uint scalar or vector, a matrix, an \
                         array of them, or a structure of them, not {name} (§4.3.4, §4.3.6)"
                    ));
                }
                if has_integer && q.interpolation != Some(Interpolation::Flat) {
                    return Some(format!(
                        "{what} that is or holds an int or uint must be qualified 'flat' \
                         (§4.3.4, §4.3.6)"
                    ));
                }
                None
            }
            Storage::Output => {
                if !basic(ty.element(), false) {
                    return Some(format!(
                        "a fragment output can only be a float, int or uint scalar or vector, \
                         or an array of them, not {name} (§4.3.6)"
                    ));
                }
                None
            }
            Storage::Uniform => None,
            _ if self.types.contains_sampler(ty) => Some(format!(
                "{name} contains a sampler, so it can only be a uniform or a function parameter \
                 (§4.1.7)"
            )),
            _ => None,
        }
    }

    /// Checks a fragment output's location against the others (§4.3.8.2):
    /// each output takes its location and the next for each further array
    /// element, below `gl_MaxDrawBuffers`.
    pub(crate) fn fragment_output_location(&mut self, name: Name, ty: Type, location: Option<u32>) {
        let count = ty.array.unwrap_or(1);
        let Some(first) = location else {
            return;
        };
        let end = u64::from(first) + u64::from(count);
        if end > MAX_DRAW_BUFFERS_300 as u64 {
            let message = format!(
                "fragment output {} at location {first} needs locations up to {}, but \
                 gl_MaxDrawBuffers is {MAX_DRAW_BUFFERS_300} (§4.3.8.2)",
                self.quote(name.sym),
                end - 1
            );
            self.error(name.loc, message);
            return;
        }
        for l in first..first + count {
            if !self.output_locations.insert(l) {
                let message = format!(
                    "fragment output {} uses location {l}, which another output already uses \
                     (§4.3.8.2)",
                    self.quote(name.sym)
                );
                self.error(name.loc, message);
                return;
            }
        }
    }

    /// `layout(...) uniform;` (§4.3.8.3): sets the default layout of later
    /// blocks.
    pub(crate) fn default_layout(&mut self, q: &Qualifier, global: bool) {
        if !global {
            self.error(
                q.loc,
                "a default layout can be declared only at global scope (§4.3.8)",
            );
            return;
        }
        let uniform_only = q.kind == Some(StorageQualifier::Uniform)
            && !q.invariant
            && q.interpolation.is_none()
            && !q.centroid;
        if !uniform_only || q.layout.is_empty() {
            self.error(
                q.loc,
                "a qualifier alone declares nothing but the default layout of uniform blocks: \
                 layout(...) uniform; (§4.3.8.3)",
            );
            return;
        }
        let Some((_, layout)) = self.layout_ids(&q.layout, LayoutUse::Block) else {
            return;
        };
        if let Some(p) = layout.packing {
            self.block_default.packing = Some(p);
        }
        if let Some(r) = layout.row_major {
            self.block_default.row_major = Some(r);
        }
    }

    /// A uniform block declaration (§4.3.7).
    pub(crate) fn interface_block(&mut self, b: &mut InterfaceBlock, global: bool, loc: SourceLoc) {
        if !global {
            self.error(
                loc,
                "a uniform block can be declared only at global scope (§4.3.7)",
            );
            return;
        }
        let Some((_, mut layout)) = self.layout_ids(&b.qualifier.layout, LayoutUse::Block) else {
            return;
        };
        layout.packing = layout.packing.or(self.block_default.packing);
        layout.row_major = layout.row_major.or(self.block_default.row_major);
        let errors = self.diags.error_count();
        let mut members: Vec<BlockMember> = Vec::new();
        let mut names = BTreeSet::new();
        for m in &mut b.members {
            let mut row_major = layout.row_major.unwrap_or(false);
            if let Some(q) = &m.qualifier {
                let Some((_, l)) = self.layout_ids(&q.layout, LayoutUse::Member) else {
                    continue;
                };
                row_major = l.row_major.unwrap_or(row_major);
            }
            let base = self.specified_type(&mut m.ty, Some("a uniform block"));
            let spec_array = self.spec_array(&mut m.ty);
            if base.base == Base::Void {
                self.error(m.ty.loc, "a uniform block member cannot be void (§4.3.7)");
                continue;
            }
            if self.types.contains_sampler(base) {
                let message = format!(
                    "a uniform block member cannot be a sampler or hold one, as {} does \
                     (§4.3.7)",
                    self.type_name(base)
                );
                self.error(m.ty.loc, message);
                continue;
            }
            let precision = self.precision_of(base, m.ty.precision, m.ty.loc);
            for d in &mut m.declarators {
                let Some(ty) =
                    self.with_arrays(base, spec_array, d.array_size.as_mut(), d.name.loc)
                else {
                    continue;
                };
                if !names.insert(d.name.sym) {
                    let message = format!(
                        "member {} is declared twice in one block (§4.3.7)",
                        self.quote(d.name.sym)
                    );
                    self.error(d.name.loc, message);
                    continue;
                }
                members.push(BlockMember {
                    name: d.name.sym,
                    ty,
                    precision,
                    row_major,
                });
            }
        }
        let array = match &mut b.array_size {
            Some(size) => Some(self.sized_array(size)),
            None => None,
        };
        if array.is_some() && b.instance.is_none() {
            // The parser reads an array size only after an instance name.
            self.error(b.name.loc, "a block array needs an instance name (§4.3.7)");
        }
        if self.diags.error_count() != errors {
            return;
        }
        if let Some(instance) = b.instance {
            if instance.sym == b.name.sym {
                let message = format!(
                    "the instance name of block {} cannot be the block name (§4.3.7)",
                    self.quote(b.name.sym)
                );
                self.error(instance.loc, message);
                return;
            }
        }
        let index = self.blocks.len() as u32;
        if !self.declare_name(b.name, Entry::Block(index)) {
            return;
        }
        let fields = members
            .iter()
            .map(|m| Field {
                name: m.name,
                ty: m.ty,
                precision: m.precision,
            })
            .collect();
        let sid = self.types.add_struct(StructDef {
            name: Some(b.name.sym),
            fields,
            loc: b.name.loc,
        });
        match b.instance {
            Some(instance) => {
                let mut ty = Type::of(Base::Struct(sid));
                if let Some(n) = array {
                    ty = ty.array_of(n);
                }
                let id = self.declare_uniform(instance, ty, None, index);
                b.var = id;
            }
            None => {
                for m in &members {
                    let name = Name {
                        sym: m.name,
                        loc: b.name.loc,
                    };
                    self.declare_uniform(name, m.ty, m.precision, index);
                }
            }
        }
        self.blocks.push(UniformBlock {
            name: b.name.sym,
            instance: b.instance.map(|n| n.sym),
            array,
            packing: layout.packing.unwrap_or_default(),
            row_major: layout.row_major.unwrap_or(false),
            members,
            ty: sid,
            loc,
        });
    }

    /// Declares a uniform of block `block`: its instance, or a member of
    /// a block without one.
    fn declare_uniform(
        &mut self,
        name: Name,
        ty: Type,
        precision: Option<Precision>,
        block: u32,
    ) -> VarId {
        let mut v = Variable::new(name.sym, ty, Storage::Uniform, name.loc);
        v.precision = precision;
        v.global = true;
        v.read_only = true;
        v.block = Some(block);
        let id = VarId(self.vars.len() as u32);
        if self.declare_name(name, Entry::Variable(id)) {
            self.vars.push(v);
            id
        } else {
            VarId::NONE
        }
    }
}
