//! The linker (OpenGL ES 2.0.25 §2.10.3–§2.10.4, GLSL ES 1.00.17
//! §4.2.4, §4.3.4, §4.3.5, §4.6.4, §11.4 and Appendix A §7): one
//! vertex and one fragment shader to a program's link status, info log
//! and reflection.
//!
//! The rules, in the order they are checked:
//!
//! 1. Both shaders compiled, and each is of its stage.
//! 2. Each function a shader's `main` reaches is defined in that shader
//!    (a stage has one compilation unit; §10.21 forbids calls across).
//! 3. Varyings (§4.3.5, §4.6.4): a varying the fragment shader statically
//!    uses is declared by the vertex shader; one declared by both has one
//!    type (precision may differ) and one invariance; `gl_FragCoord` and
//!    `gl_PointCoord` are invariant only if `gl_Position` and
//!    `gl_PointSize` are.
//! 4. Uniforms of one name in both shaders have one type and precision,
//!    structures matched by name, field names, field types and
//!    precisions, recursively (§4.2.4, §4.3.4; checked for every declared
//!    uniform, used or not).
//! 5. Limits: the active uniforms of each stage fit its vectors, and the
//!    varyings both stages use (with `gl_FragCoord`, `gl_FrontFacing` and
//!    `gl_PointCoord` when the fragment shader uses them) fit
//!    `MAX_VARYING_VECTORS`, by the §A.7 packing algorithm ([`crate::pack`];
//!    samplers are not packed, and literal constants, which §A.7 also
//!    counts, are not: the minimum it sets is met either way); the active
//!    samplers fit the per-stage and combined unit limits, each array
//!    element counted, a sampler both stages use counted twice.
//! 6. Attributes (§2.10.4): the active ones take at most
//!    `MAX_VERTEX_ATTRIBS` generic attributes, aliased bindings sharing
//!    theirs; bindings first, then the rest, largest first, at the lowest
//!    free locations with room for a matrix's columns. Aliased bindings
//!    are allowed and recorded.
//! 7. Transform feedback (OpenGL ES 3.0.6 §2.12.3, §2.15.2): each name
//!    `glTransformFeedbackVaryings` gave ([`Feedback`]) is a vertex output
//!    the vertex shader statically uses, `gl_Position` or `gl_PointSize`
//!    likewise; no varying is named twice; and the captured components
//!    fit the buffer mode's limits (`MAX_TRANSFORM_FEEDBACK_*`). An array
//!    output, or an element `name[i]` of one, fails the link: OpenGL ES
//!    3.0 leaves the capture of arrays undefined, and WebGL 2 refuses it
//!    at link, so the model refuses what the backend would rather than
//!    lose the context at the draw. A built-in must be statically used too,
//!    which GLES does not say: WebGL 2's link refuses a built-in the
//!    shader never writes, and the model refuses what the backend would.
//!    A structure output cannot be captured whole, and GLES gives no name
//!    for its members, so naming one fails the link.
//!
//! "Active" is static use (§2.10.4 lets the linker be conservative). A
//! uniform array is reported with its declared size; a structure uniform
//! is broken into its basic-typed leaves (`s.a`, `s.b[0]`, `s[1].c`).
//! Locations are dense in report order: the vertex shader's uniforms in
//! declaration order, then the fragment shader's others, each array
//! element and leaf with its own location. Built-in uniform state
//! (`gl_DepthRange`, §7.5) is reported last, with no location.
//!
//! Nested structures make huge types from little source, so every walk
//! over them is iterative and bounded: cross-stage structure matching is
//! memoized per pair of structures, leaf counts are read from
//! [`crate::types::StructFacts`] (saturating) before any leaf is listed,
//! and the names listed are capped at [`MAX_REFLECTED_NAME_BYTES`].
//!
//! A failed link reports no reflection. A successful one is emitted as
//! GLSL ES 3.00 ([`mod@crate::emit`]) before it is returned, and fails after
//! all when an emitted shader defines a structure nested more than 4
//! levels deep, which WebGL refuses ("Maximum Nesting of Structures in
//! GLSL Shaders"; GLSL ES 1.00 sets no limit), so the model never accepts
//! a program the backend refuses.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::Version;
use crate::ast::{Interpolation, Precision};
use crate::check::{
    Checked, MAX_COMBINED_TEXTURE_IMAGE_UNITS, MAX_COMBINED_UNIFORM_BLOCKS,
    MAX_FRAGMENT_INPUT_VECTORS, MAX_FRAGMENT_UNIFORM_BLOCKS, MAX_FRAGMENT_UNIFORM_VECTORS,
    MAX_FRAGMENT_UNIFORM_VECTORS_300, MAX_TEXTURE_IMAGE_UNITS,
    MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS, MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS,
    MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS, MAX_UNIFORM_BLOCK_SIZE, MAX_VARYING_VECTORS,
    MAX_VERTEX_ATTRIBS, MAX_VERTEX_TEXTURE_IMAGE_UNITS, MAX_VERTEX_UNIFORM_BLOCKS,
    MAX_VERTEX_UNIFORM_VECTORS, MAX_VERTEX_UNIFORM_VECTORS_300,
};
use crate::layout::{Std140, Step};
use crate::log::{Diagnostics, Quoted};
use crate::pack::{Item, Shape, pack};
use crate::reflect::{
    ActiveAttrib, ActiveBlock, ActiveUniform, AttribAlias, BlockPlace, UniformNames, gl_type, is_sampler,
};
use crate::storage::BlockMember;
use crate::scope::Variable;
use crate::source::SourceLoc;
use crate::symbol::Symbols;
use crate::types::{Base, StructId, Type, TypeTable};
use crate::{CompiledShader, Stage};

/// The most bytes of uniform names one program reports (implementation
/// limit): nested structures could otherwise name a few leaves with
/// megabytes each.
pub const MAX_REFLECTED_NAME_BYTES: usize = 1 << 20;

/// What `glLinkProgram` links.
pub struct LinkInput<'a> {
    pub vertex: &'a CompiledShader,
    pub fragment: &'a CompiledShader,
    /// `glBindAttribLocation` bindings in the order they were made; a
    /// later binding of a name replaces an earlier one.
    pub attrib_bindings: &'a [(String, u32)],
    /// What `glTransformFeedbackVaryings` last set on the program; the
    /// default captures nothing.
    pub feedback: Feedback<'a>,
}

/// The varyings a program captures in transform feedback (OpenGL ES 3.0.6
/// §2.15.2), as `glTransformFeedbackVaryings` named them, and the buffer
/// mode: each to its own buffer (`GL_SEPARATE_ATTRIBS`) or all to one
/// (`GL_INTERLEAVED_ATTRIBS`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Feedback<'a> {
    pub varyings: &'a [String],
    pub separate: bool,
}

/// A varying a linked program captures in transform feedback, as
/// `glGetTransformFeedbackVarying` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedbackVarying {
    /// The name as `glTransformFeedbackVaryings` gave it.
    pub name: String,
    /// The GL type enum.
    pub ty: u32,
    /// Always 1: the link refuses an array (rule 7).
    pub size: i32,
}

/// A varying of the program: declared by either stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedVarying {
    pub name: String,
    /// The GL type enum of the element type.
    pub ty: u32,
    /// The array size, or 1.
    pub size: i32,
    pub vertex_precision: Option<Precision>,
    pub fragment_precision: Option<Precision>,
    pub invariant: bool,
    /// The vertex shader declares it / statically uses it.
    pub in_vertex: bool,
    pub vertex_used: bool,
    /// The fragment shader declares it / statically uses it.
    pub in_fragment: bool,
    pub fragment_used: bool,
}

/// Static uses of the built-in special variables (§7.1, §7.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpecialUses {
    pub position: bool,
    pub point_size: bool,
    pub frag_color: bool,
    pub frag_data: bool,
    pub frag_coord: bool,
    pub point_coord: bool,
    pub front_facing: bool,
    /// `gl_DepthRange` (§7.5), in either stage.
    pub depth_range: bool,
}

/// An active fragment output of a GLSL ES 3.00 program (OpenGL ES 3.0.6
/// §3.9.2.3): a user `out` the fragment shader statically uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FragOutput {
    pub name: String,
    /// The GL type enum of the element type.
    pub ty: u32,
    /// The array size, if it is an array.
    pub array: Option<u32>,
    /// The location of the output, or of element 0 of an array: each
    /// further element takes the next.
    pub location: i32,
}

/// A link's result: `GL_LINK_STATUS`, the info log, and the reflection.
#[derive(Clone, Debug, Default)]
pub struct LinkedProgram {
    pub diagnostics: Diagnostics,
    pub attributes: Vec<ActiveAttrib>,
    pub aliases: Vec<AttribAlias>,
    /// The active uniforms: the default block's, then the uniform block
    /// members (`blocks`), which have no location.
    pub uniforms: Vec<ActiveUniform>,
    /// GLSL ES 3.00's active uniform blocks, in the order the emitted
    /// program names them (`Emitted::blocks`).
    pub blocks: Vec<ActiveBlock>,
    /// Locations the uniforms take: `0..uniform_locations`.
    pub uniform_locations: u32,
    pub varyings: Vec<LinkedVarying>,
    /// GLSL ES 3.00's active fragment outputs, in declaration order.
    pub outputs: Vec<FragOutput>,
    /// The varyings captured in transform feedback, in capture order.
    pub feedback: Vec<FeedbackVarying>,
    /// Whether they are captured `GL_SEPARATE_ATTRIBS`.
    pub feedback_separate: bool,
    pub uses: SpecialUses,
    names: UniformNames,
    /// The program as GLSL ES 3.00 ([`crate::emit`]), made at link.
    pub(crate) emitted: crate::emit::Emitted,
}

impl LinkedProgram {
    /// `GL_LINK_STATUS`.
    pub fn ok(&self) -> bool {
        !self.diagnostics.has_errors()
    }

    /// The info log.
    pub fn log(&self) -> String {
        self.diagnostics.log()
    }

    /// [`crate::Emitted::swizzle`], without copying the emitted text: the
    /// uniform location of each sampler element a stage's swizzle codes
    /// cover, the vertex shader's then the fragment shader's.
    pub fn swizzle_locations(&self) -> &[Vec<i32>; 2] {
        &self.emitted.swizzle
    }

    /// How many uniform block bindings the program reads: its active
    /// uniform blocks, each element of a block array counted (OpenGL ES
    /// 3.0.6 §2.12.6). 0 after a failed link.
    pub fn active_uniform_blocks(&self) -> usize {
        self.blocks.len()
    }

    /// The emitted program's name of each active uniform block, by block
    /// index: what WebGL's `getUniformBlockIndex` finds it by.
    pub fn emitted_block_names(&self) -> impl Iterator<Item = &str> {
        self.emitted.blocks.iter().map(|(_, emitted)| emitted.as_str())
    }

    /// `glGetUniformIndices` (OpenGL ES 3.0.6 §2.12.6): the index of the
    /// active uniform `name`, as `glGetActiveUniform` names it, an array
    /// also by its name without the final `[0]`.
    pub fn uniform_index(&self, name: &str) -> Option<u32> {
        let named = |u: &ActiveUniform| u.name == name || (u.is_array && u.name.strip_suffix("[0]") == Some(name));
        self.uniforms.iter().position(named).map(|i| i as u32)
    }

    /// `glGetUniformBlockIndex` (OpenGL ES 3.0.6 §2.12.6): the index of the
    /// active block `name`, an element of a block array as `B[i]`.
    pub fn block_index(&self, name: &str) -> Option<u32> {
        self.blocks.iter().position(|b| b.name == name).map(|i| i as u32)
    }

    /// `glGetUniformLocation` (§2.10.4): `name`, `name[0]` or `name[i]`
    /// for an array, and `.` paths into structures; -1 otherwise.
    pub fn uniform_location(&self, name: &str) -> i32 {
        self.names.location(&self.uniforms, name)
    }

    /// `glGetFragDataLocation` (OpenGL ES 3.0.6 §3.9.2.3): the location of
    /// active fragment output `name`, or of element `i` of an array as
    /// `name[i]` (`name` and `name[0]` naming element 0); -1 otherwise,
    /// which every GLSL ES 1.00 program answers.
    pub fn frag_data_location(&self, name: &str) -> i32 {
        let Some((base, index)) = element_name(name) else {
            return -1;
        };
        let Some(o) = self.outputs.iter().find(|o| o.name == base) else {
            return -1;
        };
        match (o.array, index) {
            (_, None) => o.location,
            (Some(n), Some(i)) if i < n => o.location + i as i32,
            _ => -1,
        }
    }

    /// `glGetAttribLocation`: the location of an active attribute, or -1.
    pub fn attrib_location(&self, name: &str) -> i32 {
        self.attributes
            .iter()
            .find(|a| a.name == name)
            .map_or(-1, |a| a.location)
    }
}

/// `name`, or `name[i]` as its base name and element: `None` for an index
/// that is not decimal digits without a sign or a leading zero.
pub(crate) fn element_name(name: &str) -> Option<(&str, Option<u32>)> {
    match name.strip_suffix(']').and_then(|n| n.split_once('[')) {
        Some((base, digits)) => {
            let canonical = !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && (digits == "0" || !digits.starts_with('0'));
            match digits.parse::<u32>() {
                Ok(i) if canonical => Some((base, Some(i))),
                _ => None,
            }
        }
        None => Some((name, None)),
    }
}

/// The active uniforms uniform block member `m` at `offset` contributes,
/// its basic-typed leaves as `Std140::leaves` finds them, named after
/// `prefix` and the member, into `out`, each placed in block `block`.
/// False when the names would pass `MAX_REFLECTED_NAME_BYTES` in all,
/// counted in `bytes`.
#[allow(clippy::too_many_arguments)]
fn member_leaves(
    u: &Unit,
    layout: &Std140,
    prefix: &str,
    m: &BlockMember,
    offset: u64,
    block: u32,
    out: &mut Vec<ActiveUniform>,
    bytes: &mut usize,
) -> bool {
    let types = u.types();
    layout.leaves(m.ty, offset, m.row_major, &mut |path, ty, place| {
        let mut name = format!("{prefix}{}", &u.symbols[m.name]);
        let (mut at, mut precision) = (m.ty, m.precision);
        for step in path {
            match *step {
                Step::Field(i) => {
                    let Base::Struct(id) = at.base else { unreachable!("a field step is into a structure") };
                    let field = &types.get_struct(id).fields[i];
                    name.push('.');
                    name.push_str(&u.symbols[field.name]);
                    (at, precision) = (field.ty, field.precision);
                }
                Step::Element(i) => {
                    let _ = core::fmt::Write::write_fmt(&mut name, format_args!("[{i}]"));
                    at = at.element();
                }
            }
        }
        let is_array = ty.array.is_some();
        if is_array {
            name.push_str("[0]");
        }
        *bytes = bytes.saturating_add(name.len());
        if *bytes > MAX_REFLECTED_NAME_BYTES {
            return false;
        }
        // Offsets and strides lie within a block of at most
        // MAX_UNIFORM_BLOCK_SIZE bytes, which the linker checked.
        out.push(ActiveUniform {
            name,
            ty: gl_type(ty),
            size: ty.array.unwrap_or(1) as i32,
            location_base: -1,
            precision,
            is_array,
            block: Some(BlockPlace {
                block,
                offset: place.offset as u32,
                array_stride: place.array_stride as u32,
                matrix_stride: place.matrix_stride as u32,
                row_major: place.row_major,
            }),
        });
        true
    })
}

/// Links a program (`glLinkProgram`).
pub fn link(input: LinkInput) -> LinkedProgram {
    let mut l = Linker {
        diags: Diagnostics::new(),
        program: LinkedProgram::default(),
    };
    let (Some(v), Some(f)) = (
        l.stage(input.vertex, Stage::Vertex),
        l.stage(input.fragment, Stage::Fragment),
    ) else {
        return l.finish();
    };
    if v.version() != f.version() {
        let name = |u: &Unit| match u.version() {
            Version::V100 => "1.00",
            Version::V300 => "3.00",
        };
        let message = format!(
            "the vertex shader is GLSL ES {} and the fragment shader GLSL ES {}: a program's \
             shaders must have one language version",
            name(&v),
            name(&f)
        );
        l.error(SourceLoc::default(), message);
        return l.finish();
    }
    l.defined_functions(&v);
    l.defined_functions(&f);
    l.varyings(&v, &f);
    l.uniforms(&v, &f);
    l.blocks(&v, &f);
    l.attributes(&v, input.attrib_bindings);
    l.outputs(&f);
    l.feedback(&v, input.feedback);
    l.program.uses = SpecialUses {
        position: v.used("gl_Position"),
        point_size: v.used("gl_PointSize"),
        frag_color: f.used("gl_FragColor"),
        frag_data: f.used("gl_FragData"),
        frag_coord: f.used("gl_FragCoord"),
        point_coord: f.used("gl_PointCoord"),
        front_facing: f.used("gl_FrontFacing"),
        depth_range: v.used("gl_DepthRange") || f.used("gl_DepthRange"),
    };
    let mut program = l.finish();
    if program.ok() {
        match crate::emit::program(input.vertex, input.fragment, &program) {
            (_, Some((stage, n))) => {
                // WebGL would refuse the emitted shader; the model refuses
                // the program first, with no reflection.
                let what = match stage {
                    Stage::Vertex => "vertex",
                    Stage::Fragment => "fragment",
                };
                let name = match &n.name {
                    Some(s) => format!("structure '{}'", Quoted(s)),
                    None => String::from("anonymous structure"),
                };
                let mut diagnostics = core::mem::take(&mut program.diagnostics);
                diagnostics.error(
                    n.loc,
                    format!(
                        "the {what} shader's {name} is nested {} levels deep; WebGL allows {} \
                         (\"Maximum Nesting of Structures in GLSL Shaders\")",
                        n.depth,
                        crate::emit::MAX_STRUCT_NESTING
                    ),
                );
                program = LinkedProgram {
                    diagnostics,
                    ..LinkedProgram::default()
                };
            }
            (emitted, None) => program.emitted = emitted,
        }
    }
    program
}

/// One compiled shader's tables.
struct Unit<'a> {
    stage: Stage,
    checked: &'a Checked,
    symbols: &'a Symbols,
}

impl<'a> Unit<'a> {
    fn name(&self, v: &Variable) -> &'a str {
        &self.symbols[v.name]
    }

    fn types(&self) -> &'a TypeTable {
        &self.checked.types
    }

    fn version(&self) -> Version {
        self.checked.version
    }

    /// The uniforms of the default block: not uniform block members.
    fn default_uniforms(&self) -> impl Iterator<Item = &'a Variable> {
        self.globals(crate::scope::Storage::Uniform)
            .filter(|u| u.block.is_none())
    }

    fn globals(&self, storage: crate::scope::Storage) -> impl Iterator<Item = &'a Variable> {
        self.checked
            .variables
            .iter()
            .filter(move |v| v.global && v.storage == storage)
    }

    fn special(&self, name: &str) -> Option<&'a Variable> {
        self.checked
            .variables
            .iter()
            .find(|v| v.builtin && v.global && &self.symbols[v.name] == name)
    }

    fn used(&self, name: &str) -> bool {
        self.special(name).is_some_and(|v| v.used)
    }

    fn type_name(&self, ty: Type) -> String {
        self.types().name(ty, self.symbols)
    }

    fn stage_name(&self) -> &'static str {
        match self.stage {
            Stage::Vertex => "vertex",
            Stage::Fragment => "fragment",
        }
    }
}

struct Linker {
    diags: Diagnostics,
    program: LinkedProgram,
}

impl Linker {
    fn error(&mut self, loc: SourceLoc, message: String) {
        self.diags.error(loc, message);
    }

    fn finish(mut self) -> LinkedProgram {
        if self.diags.has_errors() {
            self.program = LinkedProgram::default();
        } else {
            self.program.names = UniformNames::new(&self.program.uniforms);
        }
        self.program.diagnostics = self.diags;
        self.program
    }

    /// Rule 1: the shader compiled and is of stage `stage`.
    fn stage<'a>(&mut self, s: &'a CompiledShader, stage: Stage) -> Option<Unit<'a>> {
        let what = match stage {
            Stage::Vertex => "vertex",
            Stage::Fragment => "fragment",
        };
        if s.stage != stage {
            self.error(
                SourceLoc::default(),
                format!("the {what} shader of the program is not a {what} shader (§2.10.3)"),
            );
            return None;
        }
        match (&s.checked, &s.unit) {
            (Some(checked), Some(unit)) if s.ok() => Some(Unit {
                stage,
                checked,
                symbols: &unit.symbols,
            }),
            _ => {
                self.error(
                    SourceLoc::default(),
                    format!("the {what} shader did not compile (§2.10.3)"),
                );
                None
            }
        }
    }

    /// Rule 2: every function `main` reaches has a definition.
    fn defined_functions(&mut self, u: &Unit) {
        let funcs = &u.checked.functions;
        let mut seen = alloc::vec![false; funcs.len()];
        let mut stack: Vec<usize> = funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| &u.symbols[f.name] == "main" && f.defined)
            .map(|(i, _)| i)
            .collect();
        while let Some(i) = stack.pop() {
            if core::mem::replace(&mut seen[i], true) {
                continue;
            }
            let f = &funcs[i];
            if !f.defined {
                let message = format!(
                    "the {} shader calls the function '{}', which it declares but never \
                     defines (§6.1, §10.21)",
                    u.stage_name(),
                    Quoted(&u.symbols[f.name])
                );
                self.error(f.loc, message);
                continue;
            }
            stack.extend(f.calls.iter().map(|&c| c as usize).filter(|&c| !seen[c]));
        }
    }

    /// Rule 3, the varying set, and the varying packing of rule 5.
    fn varyings(&mut self, v: &Unit, f: &Unit) {
        use crate::scope::Storage::Varying;
        let mut list: Vec<LinkedVarying> = Vec::new();
        let mut index: BTreeMap<&str, usize> = BTreeMap::new();
        for vv in v.globals(Varying) {
            index.insert(v.name(vv), list.len());
            list.push(LinkedVarying {
                name: String::from(v.name(vv)),
                ty: gl_type(vv.ty),
                size: vv.ty.array.unwrap_or(1) as i32,
                vertex_precision: vv.precision,
                fragment_precision: None,
                invariant: vv.invariant,
                in_vertex: true,
                vertex_used: vv.used,
                in_fragment: false,
                fragment_used: false,
            });
        }
        let vertex_types: BTreeMap<&str, &Variable> =
            v.globals(Varying).map(|vv| (v.name(vv), vv)).collect();
        let mut items = Vec::new();
        let mut matcher = StructMatch::new(v, f);
        let v300 = v.version() == Version::V300;
        for fv in f.globals(Varying) {
            let name = f.name(fv);
            match vertex_types.get(name) {
                None if fv.used => {
                    let message = format!(
                        "the fragment shader uses the varying '{}', which is not declared by \
                         the vertex shader (§4.3.5, L0007)",
                        Quoted(name)
                    );
                    self.error(fv.loc, message);
                }
                None => {}
                // Precision may differ, in structure fields too (§4.3.5;
                // 3.00 §4.3.4).
                Some(vv) if matcher.types(vv.ty, fv.ty) == Verdict::Type => {
                    let (vt, ft) = (v.type_name(vv.ty), f.type_name(fv.ty));
                    let types = if vt == ft {
                        format!("type {vt} in both shaders, but the structures differ")
                    } else {
                        format!("type {vt} in the vertex shader and {ft} in the fragment shader")
                    };
                    let message =
                        format!("the varying '{}' has {types} (§4.3.5, L0008)", Quoted(name));
                    self.error(fv.loc, message);
                }
                Some(vv)
                    if vv.interpolation.unwrap_or(Interpolation::Smooth)
                        != fv.interpolation.unwrap_or(Interpolation::Smooth) =>
                {
                    let word = |i: Option<Interpolation>| match i {
                        Some(Interpolation::Flat) => "flat",
                        _ => "smooth",
                    };
                    let message = format!(
                        "the varying '{}' is {} in the vertex shader and {} in the fragment \
                         shader: their interpolation qualifiers must match (§4.3.9)",
                        Quoted(name),
                        word(vv.interpolation),
                        word(fv.interpolation)
                    );
                    self.error(fv.loc, message);
                }
                // In GLSL ES 3.00 an input cannot be invariant (§4.6.1),
                // so only 1.00's varyings match in invariance.
                Some(vv) if !v300 && vv.invariant != fv.invariant => {
                    let (yes, no) = if vv.invariant {
                        ("vertex", "fragment")
                    } else {
                        ("fragment", "vertex")
                    };
                    let message = format!(
                        "the varying '{}' is invariant in the {yes} shader but not in the {no} \
                         shader: their invariance must match (§4.6.4)",
                        Quoted(name)
                    );
                    self.error(fv.loc, message);
                }
                Some(vv) => {
                    if vv.used && fv.used {
                        varying_items(f, fv.ty, &mut items);
                    }
                }
            }
            match index.get(name) {
                Some(&i) => {
                    let lv = &mut list[i];
                    lv.fragment_precision = fv.precision;
                    lv.in_fragment = true;
                    lv.fragment_used = fv.used;
                }
                None => list.push(LinkedVarying {
                    name: String::from(name),
                    ty: gl_type(fv.ty),
                    size: fv.ty.array.unwrap_or(1) as i32,
                    vertex_precision: None,
                    fragment_precision: fv.precision,
                    invariant: fv.invariant,
                    in_vertex: false,
                    vertex_used: false,
                    in_fragment: true,
                    fragment_used: fv.used,
                }),
            }
        }
        // §4.6.4: the built-in inputs' invariance follows the outputs'.
        for (input, output) in [
            ("gl_FragCoord", "gl_Position"),
            ("gl_PointCoord", "gl_PointSize"),
        ] {
            let input_invariant = f.special(input).is_some_and(|x| x.invariant);
            let output_invariant = v.special(output).is_some_and(|x| x.invariant);
            if input_invariant && !output_invariant {
                let message = format!(
                    "the fragment shader declares {input} invariant, so the vertex shader must \
                     declare {output} invariant (§4.6.4)"
                );
                self.error(SourceLoc::default(), message);
            }
        }
        // §A.7 of 1.00: the built-in inputs the fragment shader uses take
        // varying space too. GLSL ES 3.00 counts only the user's inputs
        // against MAX_FRAGMENT_INPUT_VECTORS (3.00 §A.7).
        let max = if v300 {
            MAX_FRAGMENT_INPUT_VECTORS
        } else {
            for (name, shape) in [
                ("gl_FragCoord", Shape::Vec4),
                ("gl_FrontFacing", Shape::Float),
                ("gl_PointCoord", Shape::Vec2),
            ] {
                if f.used(name) {
                    items.push(Item { shape, count: 1 });
                }
            }
            MAX_VARYING_VECTORS
        };
        if pack(max as u32, &items).is_err() {
            let what = if v300 {
                "inputs and outputs"
            } else {
                "varyings"
            };
            self.error(
                SourceLoc::default(),
                format!(
                    "the {what} both shaders use do not fit in {max} vectors (Appendix A §7, \
                     L0006)"
                ),
            );
        }
        self.program.varyings = list;
    }

    /// Rules 4 and 5 for uniforms, and their reflection.
    fn uniforms(&mut self, v: &Unit, f: &Unit) {
        use crate::scope::Storage::Uniform;
        // Rule 4: every uniform of one name, used or not. Uniform block
        // members are matched by their blocks (`blocks`).
        let fragment: BTreeMap<&str, &Variable> = f
            .default_uniforms()
            .filter(|u| !u.builtin)
            .map(|u| (f.name(u), u))
            .collect();
        let mut matcher = StructMatch::new(v, f);
        let mut shared: BTreeMap<&str, &Variable> = BTreeMap::new();
        for vu in v.default_uniforms().filter(|u| !u.builtin) {
            let name = v.name(vu);
            let Some(fu) = fragment.get(name) else {
                continue;
            };
            shared.insert(name, fu);
            let verdict = match matcher.types(vu.ty, fu.ty) {
                Verdict::Same if vu.precision != fu.precision => Verdict::Precision,
                other => other,
            };
            let message = match verdict {
                Verdict::Same => continue,
                Verdict::Type => {
                    let (vt, ft) = (v.type_name(vu.ty), f.type_name(fu.ty));
                    let types = if vt == ft {
                        format!(
                            "type {vt} in both shaders, but the structures differ in their \
                             fields"
                        )
                    } else {
                        format!("type {vt} in the vertex shader and {ft} in the fragment shader")
                    };
                    format!(
                        "the uniform '{}' has {types}: uniforms of one name have one type \
                         (§4.2.4, §4.3.4, L0001)",
                        Quoted(name)
                    )
                }
                Verdict::Precision => format!(
                    "the uniform '{}' has a different precision in the vertex and fragment \
                     shaders (for a structure, in a field): uniforms of one name have one \
                     precision (§4.2.4, §4.3.4, L0001)",
                    Quoted(name)
                ),
            };
            self.error(fu.loc, message);
        }
        if self.diags.has_errors() {
            return;
        }
        // Rule 5, first on counts alone: a stage whose active uniforms
        // have more leaves than its grid has cells, beside its sampler
        // units, cannot pack, and is not enumerated.
        let (vertex_vectors, fragment_vectors) = match v.version() {
            Version::V100 => (MAX_VERTEX_UNIFORM_VECTORS, MAX_FRAGMENT_UNIFORM_VECTORS),
            Version::V300 => (
                MAX_VERTEX_UNIFORM_VECTORS_300,
                MAX_FRAGMENT_UNIFORM_VECTORS_300,
            ),
        };
        let limits = [
            (v, vertex_vectors, MAX_VERTEX_TEXTURE_IMAGE_UNITS),
            (f, fragment_vectors, MAX_TEXTURE_IMAGE_UNITS),
        ];
        // A vertex shader's gl_DepthRange takes no cell: it reads the
        // driver's depth uniform, which the vertex limit already leaves
        // out (ruling F11).
        for (stage, (u, vectors, units)) in limits.into_iter().enumerate() {
            let leaves = u
                .default_uniforms()
                .filter(|x| x.used && !(x.builtin && stage == 0))
                .fold(0u64, |n, x| n.saturating_add(u.types().leaves(x.ty)));
            let room = 4 * vectors as u64 + units as u64;
            if leaves > room {
                let message = format!(
                    "the {} shader's active uniforms have {leaves} basic-typed members, more \
                     than fit in {vectors} uniform vectors and {units} sampler units \
                     (Appendix A §7, L0005)",
                    u.stage_name()
                );
                self.error(SourceLoc::default(), message);
            }
        }
        if self.diags.has_errors() {
            return;
        }
        // The active uniforms in report order, each with the unit that
        // declares it and the stages that use it.
        let mut roots: Vec<(&Unit, &Variable, bool, bool)> = Vec::new();
        for vu in v.default_uniforms().filter(|u| !u.builtin) {
            let fused = shared.get(v.name(vu)).is_some_and(|fu| fu.used);
            if vu.used || fused {
                roots.push((v, vu, vu.used, fused));
            }
        }
        for fu in f.default_uniforms().filter(|u| !u.builtin) {
            if fu.used && !shared.contains_key(f.name(fu)) {
                roots.push((f, fu, false, true));
            }
        }
        let builtin = |u: &Unit<'_>| u.globals(Uniform).any(|x| x.builtin && x.used);
        let (vb, fb) = (builtin(v), builtin(f));
        if vb || fb {
            let (u, depth_range) = match v.globals(Uniform).find(|x| x.builtin) {
                Some(x) if vb => (v, x),
                _ => (f, f.globals(Uniform).find(|x| x.builtin).unwrap()),
            };
            roots.push((u, depth_range, vb, fb));
        }
        let mut uniforms = Vec::new();
        let mut location: i32 = 0;
        let mut bytes = 0usize;
        // Per stage: the packing items and the sampler units.
        let mut items: [Vec<Item>; 2] = [Vec::new(), Vec::new()];
        let mut samplers = [0u64; 2];
        for (u, var, in_vertex, in_fragment) in roots {
            let first = uniforms.len();
            if !leaves(u, var, &mut uniforms, &mut bytes) {
                self.error(
                    SourceLoc::default(),
                    format!(
                        "the active uniforms' names take more than {MAX_REFLECTED_NAME_BYTES} \
                         bytes (implementation limit)"
                    ),
                );
                return;
            }
            // gl_DepthRange is the driver's depth uniform, `uniform highp
            // vec4 _gDepth` (ruling F11). In a fragment shader it is one
            // whole row of the grid, not three floats that could share the
            // columns others leave free. Every vertex shader declares
            // _gDepth whatever it reads, and the vertex limit already
            // leaves that row out (`check::MAX_VERTEX_UNIFORM_VECTORS`), so
            // there it costs nothing.
            if var.builtin && in_fragment {
                items[1].push(Item {
                    shape: Shape::Vec4,
                    count: 1,
                });
            }
            for leaf in &mut uniforms[first..] {
                if !var.builtin {
                    leaf.location_base = location;
                    location += leaf.size;
                }
                let sampler = is_sampler(leaf.ty);
                for (stage, used) in [in_vertex, in_fragment].into_iter().enumerate() {
                    if !used || var.builtin {
                        continue;
                    }
                    if sampler {
                        samplers[stage] += leaf.size as u64;
                    } else if let Some(item) = leaf_shape(leaf.ty, leaf.size) {
                        items[stage].push(item);
                    }
                }
            }
        }
        for (stage, (u, vectors, units)) in limits.into_iter().enumerate() {
            if pack(vectors as u32, &items[stage]).is_err() {
                let message = format!(
                    "the {} shader's active uniforms do not fit in {vectors} uniform vectors \
                     (Appendix A §7, L0005)",
                    u.stage_name()
                );
                self.error(SourceLoc::default(), message);
            }
            if samplers[stage] > units as u64 {
                let message = format!(
                    "the {} shader uses {} samplers, more than its {units} texture image units \
                     (§2.10.4)",
                    u.stage_name(),
                    samplers[stage]
                );
                self.error(SourceLoc::default(), message);
            }
        }
        let combined = samplers[0] + samplers[1];
        if combined > MAX_COMBINED_TEXTURE_IMAGE_UNITS as u64 {
            let message = format!(
                "the program uses {combined} samplers across its shaders, more than the \
                 {MAX_COMBINED_TEXTURE_IMAGE_UNITS} combined texture image units (§2.10.4, \
                 §2.10.5)"
            );
            self.error(SourceLoc::default(), message);
        }
        self.program.uniforms = uniforms;
        self.program.uniform_locations = location as u32;
    }

    /// GLSL ES 3.00's uniform blocks: blocks of one name in both shaders
    /// match (§4.3.7), and the active ones fit the block limits
    /// (OpenGL ES 3.0.6, "Uniform Blocks"; Tables 6.32 to 6.34).
    fn blocks(&mut self, v: &Unit, f: &Unit) {
        if self.diags.has_errors() {
            return;
        }
        let mut matcher = StructMatch::new(v, f);
        for fb in &f.checked.blocks {
            let name = &f.symbols[fb.name];
            let Some(vb) = v.checked.blocks.iter().find(|b| &v.symbols[b.name] == name) else {
                continue;
            };
            let differ = if vb.array != fb.array {
                Some("their array sizes")
            } else if vb.packing != fb.packing || vb.row_major != fb.row_major {
                Some("their layout qualifiers")
            } else if vb.members.len() != fb.members.len()
                || vb.members.iter().zip(&fb.members).any(|(a, b)| {
                    v.symbols[a.name] != f.symbols[b.name]
                        || matcher.types(a.ty, b.ty) == Verdict::Type
                })
            {
                Some("their members' names or types")
            } else if vb.members.iter().zip(&fb.members).any(|(a, b)| {
                a.precision != b.precision || matcher.types(a.ty, b.ty) != Verdict::Same
            }) {
                Some("their members' precisions")
            } else if vb
                .members
                .iter()
                .zip(&fb.members)
                .any(|(a, b)| a.row_major != b.row_major)
            {
                Some("their members' layout qualifiers")
            } else {
                None
            };
            if let Some(what) = differ {
                let message = format!(
                    "the uniform block '{}' differs between the vertex and fragment shaders in \
                     {what}: blocks of one name must match (§4.3.7)",
                    Quoted(name)
                );
                self.error(fb.loc, message);
            }
        }
        if self.diags.has_errors() {
            return;
        }
        // The active blocks of each stage, an array counting each
        // element, and their sizes.
        let mut counts = [0u64; 2];
        for (stage, u) in [v, f].into_iter().enumerate() {
            let layout = Std140::new(u.types());
            for (index, b) in u.checked.blocks.iter().enumerate() {
                if !u.checked.block_active(index) {
                    continue;
                }
                counts[stage] += u64::from(b.array.unwrap_or(1));
                let (_, size) = layout.block(b.members.iter().map(|m| (m.ty, m.row_major)));
                if size > MAX_UNIFORM_BLOCK_SIZE as u64 {
                    let message = format!(
                        "the uniform block '{}' takes {size} bytes, more than \
                         MAX_UNIFORM_BLOCK_SIZE ({MAX_UNIFORM_BLOCK_SIZE})",
                        Quoted(&u.symbols[b.name])
                    );
                    self.error(b.loc, message);
                }
            }
        }
        for (stage, max) in [MAX_VERTEX_UNIFORM_BLOCKS, MAX_FRAGMENT_UNIFORM_BLOCKS]
            .into_iter()
            .enumerate()
        {
            if counts[stage] > max as u64 {
                let what = if stage == 0 { "vertex" } else { "fragment" };
                let message = format!(
                    "the {what} shader uses {} uniform blocks, more than its {max}",
                    counts[stage]
                );
                self.error(SourceLoc::default(), message);
            }
        }
        let combined = counts[0] + counts[1];
        if combined > MAX_COMBINED_UNIFORM_BLOCKS as u64 {
            let message = format!(
                "the program uses {combined} uniform blocks across its shaders, more than \
                 MAX_COMBINED_UNIFORM_BLOCKS ({MAX_COMBINED_UNIFORM_BLOCKS})"
            );
            self.error(SourceLoc::default(), message);
        }
        if !self.diags.has_errors() {
            self.reflect_blocks(v, f);
        }
    }

    /// The active blocks' reflection (OpenGL ES 3.0.6 §2.12.6): each block
    /// active in either shader, in the order the emitter names them
    /// (`emit::block_names`: the vertex shader's in declaration order,
    /// then the fragment shader's others), each element of a block array
    /// a block `B[i]` of its own; and their members, appended to the
    /// active uniforms with no location, each array element's block
    /// listing the same ones. Every member of an active block is active:
    /// a `shared` or `std140` block's must be, and a `packed` block, laid
    /// out `std140` too (`crate::layout`), keeps the members it does not
    /// use, which §2.12.6 allows. Members are named as GLSL ES 3.00's API
    /// names them: by the block name and `.` when the block has an
    /// instance name (`B.m`), alone when it has none.
    fn reflect_blocks(&mut self, v: &Unit, f: &Unit) {
        let mut blocks: Vec<ActiveBlock> = Vec::new();
        let mut bytes = 0usize;
        for (stage, u) in [v, f].into_iter().enumerate() {
            let layout = Std140::new(u.types());
            for (index, b) in u.checked.blocks.iter().enumerate() {
                if !u.checked.block_active(index) {
                    continue;
                }
                let name = &u.symbols[b.name];
                let element = |i: Option<u32>| match i {
                    Some(i) => format!("{name}[{i}]"),
                    None => String::from(name),
                };
                let elements = b.array.unwrap_or(1) as usize;
                if let Some(at) = blocks.iter().position(|x| x.name == element(b.array.map(|_| 0))) {
                    // The vertex shader's block of this name, which the
                    // linker matched with this one.
                    for x in &mut blocks[at..at + elements] {
                        x.fragment = true;
                    }
                    continue;
                }
                let (offsets, size) = layout.block(b.members.iter().map(|m| (m.ty, m.row_major)));
                let first = self.program.uniforms.len();
                let prefix = if b.instance.is_some() { format!("{name}.") } else { String::new() };
                let place = blocks.len() as u32;
                for (m, &offset) in b.members.iter().zip(&offsets) {
                    if !member_leaves(u, &layout, &prefix, m, offset, place, &mut self.program.uniforms, &mut bytes) {
                        self.error(
                            SourceLoc::default(),
                            format!(
                                "the uniform block members' names take more than \
                                 {MAX_REFLECTED_NAME_BYTES} bytes (implementation limit)"
                            ),
                        );
                        return;
                    }
                }
                let uniforms: Vec<u32> = (first as u32..self.program.uniforms.len() as u32).collect();
                for i in 0..elements as u32 {
                    blocks.push(ActiveBlock {
                        name: element(b.array.map(|_| i)),
                        // The linker refused a block past
                        // MAX_UNIFORM_BLOCK_SIZE, so the size fits.
                        data_size: size as u32,
                        uniforms: uniforms.clone(),
                        vertex: stage == 0,
                        fragment: stage == 1,
                    });
                }
            }
        }
        self.program.blocks = blocks;
    }

    /// Rule 7: transform feedback's varyings.
    fn feedback(&mut self, v: &Unit, input: Feedback) {
        use crate::scope::Storage::Varying;
        let components = |ty: Type| match ty.base {
            Base::Scalar(_) => 1,
            Base::Vector(_, n) => u32::from(n),
            Base::Matrix(c, r) => u32::from(c) * u32::from(r),
            _ => 0,
        };
        let mut captured: Vec<FeedbackVarying> = Vec::new();
        // Each captured varying's output, for the rule against naming one twice.
        let mut taken: Vec<&str> = Vec::new();
        let mut total = 0u32;
        for name in input.varyings {
            let quoted = Quoted(name);
            let output = element_name(name).and_then(|(base, index)| {
                let o = v.globals(Varying).find(|o| v.name(o) == base).or_else(|| {
                    // The built-in outputs a vertex shader writes.
                    ["gl_Position", "gl_PointSize"]
                        .contains(&base)
                        .then(|| v.special(base))
                        .flatten()
                })?;
                Some((base, index, o))
            });
            let Some((base, index, o)) = output else {
                let message = format!(
                    "the transform feedback varying '{quoted}' is not an output of the vertex \
                     shader (OpenGL ES 3.0.6 §2.12.3)"
                );
                self.error(SourceLoc::default(), message);
                continue;
            };
            if !o.used {
                let message = format!(
                    "the transform feedback varying '{quoted}' is an output the vertex shader \
                     never uses (OpenGL ES 3.0.6 §2.12.3)"
                );
                self.error(SourceLoc::default(), message);
                continue;
            }
            let element = o.ty.element();
            let ty = gl_type(element);
            if ty == 0 {
                let message = format!(
                    "the transform feedback varying '{quoted}' is a structure, which cannot be \
                     captured whole (OpenGL ES 3.0.6 §2.15.2)"
                );
                self.error(SourceLoc::default(), message);
                continue;
            }
            match (index, o.ty.array) {
                (None, None) => {}
                (Some(i), None) => {
                    let message = format!(
                        "the transform feedback varying '{quoted}' names element {i}, but '{}' is \
                         not an array (OpenGL ES 3.0.6 §2.12.3)",
                        Quoted(base)
                    );
                    self.error(SourceLoc::default(), message);
                    continue;
                }
                (index, Some(_)) => {
                    let what = if index.is_some() { "an element of an array" } else { "an array" };
                    let message = format!(
                        "the transform feedback varying '{quoted}' is {what}, whose capture OpenGL \
                         ES 3.0 leaves undefined and WebGL 2 refuses"
                    );
                    self.error(SourceLoc::default(), message);
                    continue;
                }
            }
            if taken.contains(&base) {
                let message = format!(
                    "the transform feedback varyings capture '{quoted}' twice (OpenGL ES 3.0.6 §2.12.3)"
                );
                self.error(SourceLoc::default(), message);
                continue;
            }
            taken.push(base);
            let n = components(element);
            if input.separate && n > MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS as u32 {
                let message = format!(
                    "the transform feedback varying '{quoted}' has {n} components, more than \
                     MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS ({MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS}) \
                     (OpenGL ES 3.0.6 §2.12.3)"
                );
                self.error(SourceLoc::default(), message);
                continue;
            }
            total = total.saturating_add(n);
            captured.push(FeedbackVarying {
                name: name.clone(),
                ty,
                size: 1,
            });
        }
        if input.separate && input.varyings.len() > MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS as usize
        {
            // glTransformFeedbackVaryings refuses this; a backstop.
            let message = format!(
                "the program captures {} transform feedback varyings in separate buffers, more \
                 than MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS ({MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS}) \
                 (OpenGL ES 3.0.6 §2.15.2)",
                input.varyings.len()
            );
            self.error(SourceLoc::default(), message);
        }
        if !input.separate && total > MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS as u32 {
            let message = format!(
                "the transform feedback varyings have {total} components, more than \
                 MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS ({MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS}) \
                 (OpenGL ES 3.0.6 §2.12.3)"
            );
            self.error(SourceLoc::default(), message);
        }
        self.program.feedback = captured;
        self.program.feedback_separate = input.separate;
    }

    /// The fragment shader's active outputs: each statically used `out`, at
    /// its location (a single output without one takes location 0, which
    /// the checker allows only alone; GLSL ES 3.00.6 §4.3.8.2).
    fn outputs(&mut self, f: &Unit) {
        use crate::scope::Storage::Output;
        for o in f.globals(Output).filter(|o| o.used && !o.builtin) {
            self.program.outputs.push(FragOutput {
                name: String::from(f.name(o)),
                ty: gl_type(o.ty.element()),
                array: o.ty.array,
                location: o.location.unwrap_or(0) as i32,
            });
        }
    }

    /// Rule 6 and the attribute reflection.
    fn attributes(&mut self, v: &Unit, bindings: &[(String, u32)]) {
        use crate::scope::Storage::Attribute;
        let active: Vec<&Variable> = v.globals(Attribute).filter(|a| a.used).collect();
        let max = MAX_VERTEX_ATTRIBS as u32;
        let slots = |a: &Variable| match a.ty.base {
            Base::Matrix(cols, _) => u32::from(cols),
            _ => 1,
        };
        // A GLSL ES 3.00 `layout(location)` overrides any binding
        // (OpenGL ES 3.0, "Vertex Attributes").
        let bound = |a: &Variable| {
            let name = v.name(a);
            a.location.or_else(|| {
                bindings
                    .iter()
                    .rev()
                    .find(|(n, _)| n == name)
                    .map(|(_, at)| *at)
            })
        };
        // §2.10.4's limit on active attributes is a limit on the generic
        // attributes they take: aliased bindings share theirs (ES 2.0
        // allows aliasing, and dEQP's attribute_location.bind_aliasing
        // max_cond cases link 32 active attributes bound in pairs to 16
        // locations). A binding out of range is reported below.
        let mut taken = 0u32;
        let mut unbound = 0u64;
        for a in &active {
            let n = slots(a);
            match bound(a) {
                Some(at) if u64::from(at) + u64::from(n) <= u64::from(max) => {
                    taken |= ((1u32 << n) - 1) << at;
                }
                Some(_) => {}
                None => unbound += u64::from(n),
            }
        }
        let needed = u64::from(taken.count_ones()) + unbound;
        if needed > u64::from(max) {
            let message = format!(
                "the vertex shader's {} active attributes need {needed} generic attribute \
                 locations, more than {MAX_VERTEX_ATTRIBS} (§2.10.4, L0004)",
                active.len()
            );
            self.error(SourceLoc::default(), message);
            return;
        }
        let mut location: Vec<Option<u32>> = alloc::vec![None; active.len()];
        let mut users: Vec<Vec<usize>> = alloc::vec![Vec::new(); max as usize];
        // Bindings first; the last binding of a name wins.
        for (i, a) in active.iter().enumerate() {
            let name = v.name(a);
            let Some(at) = bound(a) else {
                continue;
            };
            let n = slots(a);
            if u64::from(at) + u64::from(n) > u64::from(max) {
                let message = format!(
                    "the attribute '{}' is bound to location {at}, but its {n} location(s) \
                     must be below {max} (§2.10.4)",
                    Quoted(name)
                );
                self.error(a.loc, message);
                continue;
            }
            location[i] = Some(at);
            for s in at..at + n {
                users[s as usize].push(i);
            }
        }
        // Then the rest, largest first, at the lowest free run.
        let mut rest: Vec<usize> = (0..active.len())
            .filter(|&i| location[i].is_none())
            .collect();
        rest.sort_by_key(|&i| core::cmp::Reverse(slots(active[i])));
        for i in rest {
            if self.diags.has_errors() {
                return;
            }
            let n = slots(active[i]);
            let free = (0..=max - n).find(|&s| (s..s + n).all(|x| users[x as usize].is_empty()));
            let Some(at) = free else {
                let message = format!(
                    "there is no room for the attribute '{}', which takes {n} consecutive \
                     location(s), among the {max} generic attributes (§2.10.4)",
                    Quoted(v.name(active[i]))
                );
                self.error(active[i].loc, message);
                return;
            };
            location[i] = Some(at);
            for s in at..at + n {
                users[s as usize].push(i);
            }
        }
        // OpenGL ES 3.0 forbids aliasing with GLSL ES 3.00 vertex
        // shaders: two active attributes at one location fail the link.
        if v.version() == Version::V300 {
            if let Some((s, u)) = users.iter().enumerate().find(|(_, u)| u.len() > 1) {
                let message = format!(
                    "the attributes '{}' and '{}' share location {s}: a GLSL ES 3.00 vertex \
                     shader's attributes cannot alias (OpenGL ES 3.0, \"Vertex Attributes\")",
                    Quoted(v.name(active[u[0]])),
                    Quoted(v.name(active[u[1]]))
                );
                self.error(active[u[1]].loc, message);
                return;
            }
        }
        self.program.attributes = active
            .iter()
            .zip(&location)
            .map(|(a, at)| ActiveAttrib {
                name: String::from(v.name(a)),
                ty: gl_type(a.ty),
                size: 1,
                location: at.map_or(-1, |x| x as i32),
            })
            .collect();
        self.program.aliases = users
            .iter()
            .enumerate()
            .filter(|(_, u)| u.len() > 1)
            .map(|(s, u)| {
                let mut u = u.clone();
                u.sort();
                AttribAlias {
                    location: s as u32,
                    names: u.iter().map(|&i| String::from(v.name(active[i]))).collect(),
                }
            })
            .collect();
    }
}

/// The packing shape of a varying of type `ty` (float-based only).
fn shape_of(ty: Type) -> Option<Item> {
    leaf_shape(gl_type(ty), ty.array.unwrap_or(1) as i32)
}

/// The packing shape of a basic-typed leaf: ints and bools pack as floats
/// do; samplers are not packed.
fn leaf_shape(ty: u32, size: i32) -> Option<Item> {
    use crate::reflect::gl;
    let shape = match ty {
        gl::FLOAT | gl::INT | gl::UNSIGNED_INT | gl::BOOL => Shape::Float,
        gl::FLOAT_VEC2 | gl::INT_VEC2 | gl::UNSIGNED_INT_VEC2 | gl::BOOL_VEC2 => Shape::Vec2,
        gl::FLOAT_VEC3 | gl::INT_VEC3 | gl::UNSIGNED_INT_VEC3 | gl::BOOL_VEC3 => Shape::Vec3,
        gl::FLOAT_VEC4 | gl::INT_VEC4 | gl::UNSIGNED_INT_VEC4 | gl::BOOL_VEC4 => Shape::Vec4,
        gl::FLOAT_MAT2 => Shape::Mat2,
        gl::FLOAT_MAT3 => Shape::Mat3,
        gl::FLOAT_MAT4 => Shape::Mat4,
        // A non-square matrix packs as an array of its columns.
        gl::FLOAT_MAT3X2 | gl::FLOAT_MAT4X2 => return columns(Shape::Vec2, ty, size),
        gl::FLOAT_MAT2X3 | gl::FLOAT_MAT4X3 => return columns(Shape::Vec3, ty, size),
        gl::FLOAT_MAT2X4 | gl::FLOAT_MAT3X4 => return columns(Shape::Vec4, ty, size),
        _ => return None,
    };
    Some(Item {
        shape,
        count: size as u32,
    })
}

/// A non-square matrix (array) as an array of its column vectors.
fn columns(shape: Shape, ty: u32, size: i32) -> Option<Item> {
    use crate::reflect::gl;
    let cols = match ty {
        gl::FLOAT_MAT2X3 | gl::FLOAT_MAT2X4 => 2,
        gl::FLOAT_MAT3X2 | gl::FLOAT_MAT3X4 => 3,
        _ => 4,
    };
    Some(Item {
        shape,
        count: size as u32 * cols,
    })
}

/// Appends the packing items of a varying (or GLSL ES 3.00 input or
/// output) of type `ty`: a structure's fields one by one, an array of
/// structures element by element. Varyings hold no nested structures,
/// so this is one level deep.
fn varying_items(u: &Unit, ty: Type, out: &mut Vec<Item>) {
    match ty.base {
        Base::Struct(id) => {
            for _ in 0..ty.array.unwrap_or(1) {
                for field in &u.types().get_struct(id).fields {
                    out.extend(shape_of(field.ty));
                }
            }
        }
        _ => out.extend(shape_of(ty)),
    }
}

/// Appends the basic-typed leaves of uniform `var` to `out`, depth first
/// in field order, with one shared name buffer: each node appends its
/// segment once. False when the names would pass
/// [`MAX_REFLECTED_NAME_BYTES`] (`bytes` counts them).
fn leaves(u: &Unit, var: &Variable, out: &mut Vec<ActiveUniform>, bytes: &mut usize) -> bool {
    enum Segment {
        Root,
        Field(crate::symbol::Symbol),
        Element(u32),
    }
    // (type, precision, segment, name length before the segment).
    let mut stack: Vec<(Type, Option<Precision>, Segment, usize)> =
        Vec::from([(var.ty, var.precision, Segment::Root, 0)]);
    let mut name = String::new();
    while let Some((ty, precision, segment, len)) = stack.pop() {
        name.truncate(len);
        match segment {
            Segment::Root => name.push_str(u.name(var)),
            Segment::Field(f) => {
                name.push('.');
                name.push_str(&u.symbols[f]);
            }
            Segment::Element(i) => {
                let _ = core::fmt::Write::write_fmt(&mut name, format_args!("[{i}]"));
            }
        }
        if name.len() > MAX_REFLECTED_NAME_BYTES {
            return false;
        }
        let here = name.len();
        match (ty.base, ty.array) {
            (Base::Struct(_), Some(n)) => {
                for i in (0..n).rev() {
                    stack.push((ty.element(), precision, Segment::Element(i), here));
                }
            }
            (Base::Struct(id), None) => {
                for field in u.types().get_struct(id).fields.iter().rev() {
                    stack.push((field.ty, field.precision, Segment::Field(field.name), here));
                }
            }
            _ => {
                let is_array = ty.array.is_some();
                let mut leaf = name.clone();
                if is_array {
                    leaf.push_str("[0]");
                }
                *bytes = bytes.saturating_add(leaf.len());
                if *bytes > MAX_REFLECTED_NAME_BYTES {
                    return false;
                }
                out.push(ActiveUniform {
                    name: leaf,
                    ty: gl_type(ty),
                    size: ty.array.unwrap_or(1) as i32,
                    location_base: -1,
                    precision,
                    is_array,
                    block: None,
                });
            }
        }
    }
    true
}

/// How two types of one name in the two shaders compare (§4.2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Verdict {
    Same,
    /// Same types, a structure field's precision differs.
    Precision,
    Type,
}

/// Cross-stage type comparison, memoized per pair of structures so
/// nested declarations are compared once each, without recursion.
struct StructMatch<'a> {
    v: &'a Unit<'a>,
    f: &'a Unit<'a>,
    memo: BTreeMap<(StructId, StructId), Verdict>,
}

impl<'a> StructMatch<'a> {
    fn new(v: &'a Unit<'a>, f: &'a Unit<'a>) -> Self {
        StructMatch {
            v,
            f,
            memo: BTreeMap::new(),
        }
    }

    /// Compares a vertex type with a fragment type, precisions of
    /// structure fields included (the caller compares the top level's).
    fn types(&mut self, a: Type, b: Type) -> Verdict {
        if a.array != b.array {
            return Verdict::Type;
        }
        match (a.base, b.base) {
            (Base::Struct(x), Base::Struct(y)) => self.structs(x, y),
            (Base::Struct(_), _) | (_, Base::Struct(_)) => Verdict::Type,
            (x, y) if x == y => Verdict::Same,
            _ => Verdict::Type,
        }
    }

    /// Structures match by name, field names, field types and field
    /// precisions (§4.2.4). An explicit stack of (pair, next field,
    /// verdict so far) visits each field of each pair once.
    fn structs(&mut self, a: StructId, b: StructId) -> Verdict {
        let mut stack: Vec<(StructId, StructId, usize, Verdict)> =
            Vec::from([(a, b, 0, Verdict::Same)]);
        while let Some(&mut (x, y, ref mut next, ref mut verdict)) = stack.last_mut() {
            if self.memo.contains_key(&(x, y)) {
                stack.pop();
                continue;
            }
            let (dx, dy) = (self.v.types().get_struct(x), self.f.types().get_struct(y));
            if *next == 0 {
                let nx = dx.name.map(|n| &self.v.symbols[n]);
                let ny = dy.name.map(|n| &self.f.symbols[n]);
                if nx != ny || dx.fields.len() != dy.fields.len() {
                    *verdict = Verdict::Type;
                }
            }
            let mut pending = None;
            while *verdict != Verdict::Type && *next < dx.fields.len() {
                let (fx, fy) = (&dx.fields[*next], &dy.fields[*next]);
                if self.v.symbols[fx.name] != self.f.symbols[fy.name] || fx.ty.array != fy.ty.array
                {
                    *verdict = Verdict::Type;
                    break;
                }
                let field = match (fx.ty.base, fy.ty.base) {
                    (Base::Struct(i), Base::Struct(j)) => match self.memo.get(&(i, j)) {
                        Some(&known) => known,
                        None => {
                            pending = Some((i, j));
                            break;
                        }
                    },
                    (Base::Struct(_), _) | (_, Base::Struct(_)) => Verdict::Type,
                    (p, q) if p != q => Verdict::Type,
                    _ if fx.precision != fy.precision => Verdict::Precision,
                    _ => Verdict::Same,
                };
                *verdict = (*verdict).max(field);
                *next += 1;
            }
            if let Some((i, j)) = pending {
                stack.push((i, j, 0, Verdict::Same));
                continue;
            }
            let done = *verdict;
            self.memo.insert((x, y), done);
            stack.pop();
        }
        self.memo[&(a, b)]
    }
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "link_feedback_tests.rs"]
mod feedback_tests;

#[cfg(test)]
#[path = "link_block_tests.rs"]
mod block_tests;
