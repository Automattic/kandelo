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

use crate::ast::Precision;
use crate::check::{
    Checked, MAX_COMBINED_TEXTURE_IMAGE_UNITS, MAX_FRAGMENT_UNIFORM_VECTORS,
    MAX_TEXTURE_IMAGE_UNITS, MAX_VARYING_VECTORS, MAX_VERTEX_ATTRIBS,
    MAX_VERTEX_TEXTURE_IMAGE_UNITS, MAX_VERTEX_UNIFORM_VECTORS,
};
use crate::log::{Diagnostics, Quoted};
use crate::pack::{Item, Shape, pack};
use crate::reflect::{ActiveAttrib, ActiveUniform, AttribAlias, UniformNames, gl_type};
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

/// A link's result: `GL_LINK_STATUS`, the info log, and the reflection.
#[derive(Clone, Debug, Default)]
pub struct LinkedProgram {
    pub diagnostics: Diagnostics,
    pub attributes: Vec<ActiveAttrib>,
    pub aliases: Vec<AttribAlias>,
    pub uniforms: Vec<ActiveUniform>,
    /// Locations the uniforms take: `0..uniform_locations`.
    pub uniform_locations: u32,
    pub varyings: Vec<LinkedVarying>,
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

    /// `glGetUniformLocation` (§2.10.4): `name`, `name[0]` or `name[i]`
    /// for an array, and `.` paths into structures; -1 otherwise.
    pub fn uniform_location(&self, name: &str) -> i32 {
        self.names.location(&self.uniforms, name)
    }

    /// `glGetAttribLocation`: the location of an active attribute, or -1.
    pub fn attrib_location(&self, name: &str) -> i32 {
        self.attributes
            .iter()
            .find(|a| a.name == name)
            .map_or(-1, |a| a.location)
    }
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
    l.defined_functions(&v);
    l.defined_functions(&f);
    l.varyings(&v, &f);
    l.uniforms(&v, &f);
    l.attributes(&v, input.attrib_bindings);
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
                Some(vv) if vv.ty != fv.ty => {
                    let message = format!(
                        "the varying '{}' has type {} in the vertex shader and {} in the \
                         fragment shader (§4.3.5, L0008)",
                        Quoted(name),
                        v.type_name(vv.ty),
                        f.type_name(fv.ty)
                    );
                    self.error(fv.loc, message);
                }
                Some(vv) if vv.invariant != fv.invariant => {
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
                        items.push(shape_of(fv.ty));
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
        // §A.7: the built-in inputs the fragment shader uses take varying
        // space too.
        for (name, shape) in [
            ("gl_FragCoord", Shape::Vec4),
            ("gl_FrontFacing", Shape::Float),
            ("gl_PointCoord", Shape::Vec2),
        ] {
            if f.used(name) {
                items.push(Some(Item { shape, count: 1 }));
            }
        }
        let items: Vec<Item> = items.into_iter().flatten().collect();
        if pack(MAX_VARYING_VECTORS as u32, &items).is_err() {
            self.error(
                SourceLoc::default(),
                format!(
                    "the varyings both shaders use do not fit in {MAX_VARYING_VECTORS} varying \
                     vectors (Appendix A §7, L0006)"
                ),
            );
        }
        self.program.varyings = list;
    }

    /// Rules 4 and 5 for uniforms, and their reflection.
    fn uniforms(&mut self, v: &Unit, f: &Unit) {
        use crate::scope::Storage::Uniform;
        // Rule 4: every uniform of one name, used or not.
        let fragment: BTreeMap<&str, &Variable> = f
            .globals(Uniform)
            .filter(|u| !u.builtin)
            .map(|u| (f.name(u), u))
            .collect();
        let mut matcher = StructMatch::new(v, f);
        let mut shared: BTreeMap<&str, &Variable> = BTreeMap::new();
        for vu in v.globals(Uniform).filter(|u| !u.builtin) {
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
        let limits = [
            (
                v,
                MAX_VERTEX_UNIFORM_VECTORS,
                MAX_VERTEX_TEXTURE_IMAGE_UNITS,
            ),
            (f, MAX_FRAGMENT_UNIFORM_VECTORS, MAX_TEXTURE_IMAGE_UNITS),
        ];
        // A vertex shader's gl_DepthRange takes no cell: it reads the
        // driver's depth uniform, which the vertex limit already leaves
        // out (ruling F11).
        for (stage, (u, vectors, units)) in limits.into_iter().enumerate() {
            let leaves = u
                .globals(Uniform)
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
        for vu in v.globals(Uniform).filter(|u| !u.builtin) {
            let fused = shared.get(v.name(vu)).is_some_and(|fu| fu.used);
            if vu.used || fused {
                roots.push((v, vu, vu.used, fused));
            }
        }
        for fu in f.globals(Uniform).filter(|u| !u.builtin) {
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
                let sampler = leaf.ty == crate::reflect::gl::SAMPLER_2D
                    || leaf.ty == crate::reflect::gl::SAMPLER_CUBE
                    || leaf.ty == crate::reflect::gl::SAMPLER_EXTERNAL_OES;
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

    /// Rule 6 and the attribute reflection.
    fn attributes(&mut self, v: &Unit, bindings: &[(String, u32)]) {
        use crate::scope::Storage::Attribute;
        let active: Vec<&Variable> = v.globals(Attribute).filter(|a| a.used).collect();
        let max = MAX_VERTEX_ATTRIBS as u32;
        let slots = |a: &Variable| match a.ty.base {
            Base::Matrix(n) => u32::from(n),
            _ => 1,
        };
        let bound = |a: &Variable| {
            let name = v.name(a);
            bindings
                .iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, at)| *at)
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
        gl::FLOAT | gl::INT | gl::BOOL => Shape::Float,
        gl::FLOAT_VEC2 | gl::INT_VEC2 | gl::BOOL_VEC2 => Shape::Vec2,
        gl::FLOAT_VEC3 | gl::INT_VEC3 | gl::BOOL_VEC3 => Shape::Vec3,
        gl::FLOAT_VEC4 | gl::INT_VEC4 | gl::BOOL_VEC4 => Shape::Vec4,
        gl::FLOAT_MAT2 => Shape::Mat2,
        gl::FLOAT_MAT3 => Shape::Mat3,
        gl::FLOAT_MAT4 => Shape::Mat4,
        _ => return None,
    };
    Some(Item {
        shape,
        count: size as u32,
    })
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
