//! Expressions (see the module documentation of [`super`]): every
//! operator parenthesized, texture functions renamed, dynamic indices
//! clamped and their stores guarded, sampler-array arguments selected by
//! helpers, texture lookups swizzled and
//! sampler indices passed to functions where the stage applies a
//! swizzle, and no `,` operand or `?:` result of a type WebGL 2 refuses
//! there (forwarders, [`Forward`]).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use super::stage::{Emitter, Forward, SWZ_TYPES, float_literal, int_literal, literal};
use crate::Stage;
use crate::ast::*;
use crate::builtins::BuiltinId;
use crate::scope::Storage;
use crate::types::{Base, Type};

fn binary_text(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Multiply => " * ",
        BinaryOp::Divide => " / ",
        BinaryOp::Add => " + ",
        BinaryOp::Subtract => " - ",
        BinaryOp::Less => " < ",
        BinaryOp::Greater => " > ",
        BinaryOp::LessEqual => " <= ",
        BinaryOp::GreaterEqual => " >= ",
        BinaryOp::Equal => " == ",
        BinaryOp::NotEqual => " != ",
        BinaryOp::LogicalAnd => " && ",
        BinaryOp::LogicalXor => " ^^ ",
        BinaryOp::LogicalOr => " || ",
        BinaryOp::Modulo => " % ",
        BinaryOp::ShiftLeft => " << ",
        BinaryOp::ShiftRight => " >> ",
        BinaryOp::BitAnd => " & ",
        BinaryOp::BitXor => " ^ ",
        BinaryOp::BitOr => " | ",
    }
}

fn assign_text(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Assign => " = ",
        AssignOp::Multiply => " *= ",
        AssignOp::Divide => " /= ",
        AssignOp::Add => " += ",
        AssignOp::Subtract => " -= ",
        AssignOp::Modulo => " %= ",
        AssignOp::ShiftLeft => " <<= ",
        AssignOp::ShiftRight => " >>= ",
        AssignOp::BitAnd => " &= ",
        AssignOp::BitXor => " ^= ",
        AssignOp::BitOr => " |= ",
    }
}

/// A built-in function's GLSL ES 3.00 name (GLSL ES 3.00.6 §8.8).
fn builtin_name(id: BuiltinId) -> &'static str {
    match id.template().name {
        "texture2D" | "textureCube" => "texture",
        "texture2DProj" => "textureProj",
        "texture2DLod" | "textureCubeLod" => "textureLod",
        "texture2DProjLod" => "textureProjLod",
        other => other,
    }
}

/// How many elements, components or columns `ty` indexes over.
fn index_len(ty: Type) -> u32 {
    match (ty.array, ty.base) {
        (Some(n), _) => n,
        _ => ty.indexed().map_or(1, |(_, n)| n),
    }
}

/// What a store does to its l-value.
#[derive(Clone, Copy)]
enum Store {
    Assign(AssignOp),
    Unary(UnaryOp),
}

/// One step of an l-value or sampler path from its root variable.
enum Step {
    /// `[v]`.
    Constant(i32),
    /// `[i]` with a dynamic index over `n` elements: the index's text, or
    /// the temporary holding it.
    Dynamic(String, u32),
    /// `.name`, emitted.
    Field(String),
}

/// The root variable of a path and its steps outward.
struct Path {
    root: VarId,
    steps: Vec<Step>,
    /// The precision of what the path names: its root's, or the last
    /// structure field's on the way.
    precision: Option<Precision>,
}

/// An argument of a call the emitter rewrites.
enum Slot {
    /// A value, already emitted (or the temporary holding it).
    Value {
        text: String,
        ty: Type,
        direction: ParameterDirection,
        /// The parameter's precision, where the callee declares one.
        precision: Option<Precision>,
    },
    /// A sampler (or a value holding one) selected through a dynamic
    /// index: resolved by a helper.
    Sampler { path: Path, ty: Type },
}

impl Emitter<'_> {
    pub(super) fn type_of(&self, e: &Expr) -> Type {
        self.c.types.get(e.ty)
    }

    /// Emits `e`.
    pub(super) fn expr(&mut self, e: &Expr, out: &mut String) {
        match &e.kind {
            ExprKind::Identifier(sym, id) => self.reference(*sym, *id, out),
            ExprKind::IntConstant(v) => int_literal(*v as i32, out),
            ExprKind::UintConstant(v) => {
                let _ = write!(out, "{v}u");
            }
            ExprKind::Length(base) => {
                // The size is known, and the operand has no effect to
                // keep: `length()` does not evaluate it (§5.9).
                let n = self.type_of(base).array.unwrap_or(0);
                let _ = write!(out, "{n}");
            }
            ExprKind::FloatConstant(f) => float_literal(*f, out),
            ExprKind::BoolConstant(b) => out.push_str(if *b { "true" } else { "false" }),
            ExprKind::Index(base, index, kind) => {
                self.expr(base, out);
                match kind {
                    IndexKind::Constant(v) => {
                        let _ = write!(out, "[{v}]");
                    }
                    _ => {
                        out.push_str("[clamp(");
                        self.expr(index, out);
                        let n = index_len(self.type_of(base));
                        let _ = write!(out, ", 0, {})]", n.saturating_sub(1));
                    }
                }
            }
            ExprKind::Field(base, name) => {
                // gl_DepthRange's fields are the driver's depth uniform's
                // components (ruling F11).
                if let ExprKind::Identifier(_, id) = &base.kind {
                    if *id != VarId::NONE && self.is_depth_range(*id) {
                        let component = match &self.unit.symbols[name.sym] {
                            "near" => "x",
                            "far" => "y",
                            _ => "z",
                        };
                        let _ = write!(out, "{}.{component}", super::DEPTH_UNIFORM);
                        return;
                    }
                }
                self.expr(base, out);
                out.push('.');
                match self.type_of(base).base {
                    Base::Struct(id) => self.member_name(id, name.sym, out),
                    _ => out.push_str(&self.unit.symbols[name.sym]),
                }
            }
            ExprKind::Call(call) => self.call(e, call, out, false),
            ExprKind::Unary(op, operand) => self.unary(*op, operand, out),
            ExprKind::Binary(chain) => {
                out.push('(');
                self.expr(&chain.first, out);
                for link in &chain.rest {
                    out.push_str(binary_text(link.op));
                    self.expr(&link.operand, out);
                }
                out.push(')');
            }
            ExprKind::Assign(op, lhs, rhs) => {
                if self.has_dynamic_index(lhs) {
                    self.guarded_store(lhs, Store::Assign(*op), Some(rhs), out);
                } else {
                    out.push('(');
                    self.expr(lhs, out);
                    out.push_str(assign_text(*op));
                    self.expr(rhs, out);
                    out.push(')');
                }
            }
            ExprKind::Conditional(c, a, b) => self.selection(e, c, a, b, out),
            ExprKind::Comma(list) => self.sequence(e, list, out),
        }
    }

    // ---- Sequences and selections (WebGL 2's operator rules) ---------------

    /// Whether WebGL 2 refuses a `,` operand or `?:` result of type `ty`
    /// (WebGL 2.0, "Disallowed variants of GLSL ES 3.00 operators"): void,
    /// an array, or a structure containing one.
    fn refused_operand(&self, ty: Type) -> bool {
        ty == Type::VOID || self.c.types.contains_array(ty)
    }

    /// Whether evaluating `e` has no effect: no assignment, `++`, `--` or
    /// user function call (which may write globals) in it.
    fn is_pure(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Identifier(..)
            | ExprKind::IntConstant(_)
            | ExprKind::UintConstant(_)
            | ExprKind::FloatConstant(_)
            | ExprKind::BoolConstant(_)
            | ExprKind::Length(_) => true,
            ExprKind::Index(base, index, _) => self.is_pure(base) && self.is_pure(index),
            ExprKind::Field(base, _) => self.is_pure(base),
            ExprKind::Call(call) => {
                matches!(call.target, Target::Builtin(_) | Target::Constructor)
                    && call.args.iter().all(|a| self.is_pure(a))
            }
            ExprKind::Unary(op, x) => {
                matches!(
                    op,
                    UnaryOp::Plus | UnaryOp::Minus | UnaryOp::Not | UnaryOp::BitNot
                ) && self.is_pure(x)
            }
            ExprKind::Binary(chain) => {
                self.is_pure(&chain.first) && chain.rest.iter().all(|l| self.is_pure(&l.operand))
            }
            ExprKind::Assign(..) => false,
            ExprKind::Conditional(c, a, b) => self.is_pure(c) && self.is_pure(a) && self.is_pure(b),
            ExprKind::Comma(list) => list.iter().all(|x| self.is_pure(x)),
        }
    }

    /// `e` where its value is discarded, as an operand WebGL 2 accepts: a
    /// void call through a forwarder that returns 0, a void sequence or
    /// selection with such operands, and an array (or a structure holding
    /// one) left out when it has no effect, else stored by a forwarder.
    fn discarded(&mut self, e: &Expr) -> Option<String> {
        let ty = self.type_of(e);
        let mut text = String::new();
        if ty == Type::VOID {
            match &e.kind {
                ExprKind::Call(call) => self.call(e, call, &mut text, true),
                ExprKind::Comma(_) | ExprKind::Conditional(..) => self.expr(e, &mut text),
                _ => {
                    debug_assert!(false, "a void expression that is not a call, `,` or `?:`");
                    self.expr(e, &mut text);
                }
            }
            return Some(text);
        }
        if !self.c.types.contains_array(ty) {
            self.expr(e, &mut text);
            return Some(text);
        }
        if self.is_pure(e) {
            return None;
        }
        let t = self.temp("_gt", ty, None);
        let assign = self.forwarder(Forward::Assign(ty, None));
        self.expr(e, &mut text);
        Some(format!("{assign}({t}, {text})"))
    }

    /// A sequence, with each operand one WebGL 2 accepts. The operands
    /// before the last are [`Self::discarded`]. A void sequence ends in
    /// its last operand discarded, so its value is an int, which nothing
    /// reads. A sequence of array type (or of a structure holding one) is
    /// `_gq(<earlier operands, 0>, <last>)`: the arguments are evaluated
    /// in order (GLSL ES 3.00.6 §6.1.1), and the forwarder returns the
    /// last.
    fn sequence(&mut self, e: &Expr, list: &[Expr], out: &mut String) {
        let ty = self.type_of(e);
        let Some((last, rest)) = list.split_last() else {
            return;
        };
        let mut parts = Vec::with_capacity(rest.len());
        for x in rest {
            if let Some(t) = self.discarded(x) {
                parts.push(t);
            }
        }
        let last_text = if ty == Type::VOID {
            self.discarded(last).unwrap_or_else(|| String::from("0"))
        } else {
            self.expr_text(last)
        };
        if self.c.types.contains_array(ty) && !parts.is_empty() {
            let seq = self.forwarder(Forward::Seq(ty, None));
            let _ = write!(out, "{seq}(({}, 0), {last_text})", parts.join(", "));
            return;
        }
        if self.c.types.contains_array(ty) {
            out.push_str(&last_text);
            return;
        }
        out.push('(');
        for p in &parts {
            out.push_str(p);
            out.push_str(", ");
        }
        out.push_str(&last_text);
        out.push(')');
    }

    /// A selection. A void one selects between its branches discarded
    /// (ints). One of a structure holding an array (GLSL ES 1.00 refuses
    /// array branches) stores the chosen branch in a temporary and yields
    /// it: `_gq((c ? _ga(t, a) : _ga(t, b)), t)`, so only the chosen
    /// branch is evaluated, as `?:` requires (§5.9).
    fn selection(&mut self, e: &Expr, c: &Expr, a: &Expr, b: &Expr, out: &mut String) {
        let ty = self.type_of(e);
        let ct = self.expr_text(c);
        if ty == Type::VOID {
            let at = self.discarded(a).unwrap_or_else(|| String::from("0"));
            let bt = self.discarded(b).unwrap_or_else(|| String::from("0"));
            let _ = write!(out, "({ct} ? {at} : {bt})");
        } else if self.refused_operand(ty) {
            let t = self.temp("_gt", ty, None);
            let assign = self.forwarder(Forward::Assign(ty, None));
            let at = self.expr_text(a);
            let bt = self.expr_text(b);
            let seq = self.forwarder(Forward::Seq(ty, None));
            let _ = write!(
                out,
                "{seq}(({ct} ? {assign}({t}, {at}) : {assign}({t}, {bt})), {t})"
            );
        } else {
            let at = self.expr_text(a);
            let bt = self.expr_text(b);
            let _ = write!(out, "({ct} ? {at} : {bt})");
        }
    }

    /// The name of forwarder `f`, written before the function being
    /// emitted the first time it is needed.
    pub(super) fn forwarder(&mut self, f: Forward) -> String {
        let n = match self.forwarders.iter().position(|&g| g == f) {
            Some(n) => n,
            None => {
                let n = self.forwarders.len();
                self.forwarders.push(f);
                self.write_forwarder(f, n);
                n
            }
        };
        let prefix = match f {
            Forward::Void(_) => "_gw",
            Forward::Assign(..) => "_ga",
            Forward::Seq(..) => "_gq",
        };
        format!("{prefix}{n}")
    }

    fn write_forwarder(&mut self, f: Forward, n: usize) {
        let mut t = String::new();
        match f {
            Forward::Void(i) => {
                let func = &self.c.functions[i as usize];
                let _ = write!(t, "lowp int _gw{n}(");
                let mut args = Vec::with_capacity(func.params.len());
                for (j, p) in func.params.iter().enumerate() {
                    if j > 0 {
                        t.push_str(", ");
                    }
                    let name = format!("_gp{j}");
                    self.param(p.direction, p.ty, p.precision, &name, &mut t);
                    args.push(name);
                    // The parameter's hidden sampler index (`prototype`).
                    if self.swizzle && self.c.types.contains_sampler(p.ty) {
                        let _ = write!(t, ", highp int _gk{j}");
                        args.push(format!("_gk{j}"));
                    }
                }
                t.push_str(") {\n  ");
                self.function_name(func.name, &mut t);
                let _ = write!(t, "({});\n  return 0;\n}}\n", args.join(", "));
            }
            Forward::Assign(ty, p) => {
                let _ = write!(t, "lowp int _ga{n}(");
                self.param(ParameterDirection::Out, ty, p, "_gd", &mut t);
                t.push_str(", ");
                self.param(ParameterDirection::In, ty, p, "_gv", &mut t);
                t.push_str(") {\n  _gd = _gv;\n  return 0;\n}\n");
            }
            Forward::Seq(ty, p) => {
                let mut ret = String::new();
                self.param(ParameterDirection::In, ty.element(), p, "", &mut ret);
                t.push_str(ret.trim_end());
                if let Some(len) = ty.array {
                    let _ = write!(t, "[{len}]");
                }
                let _ = write!(t, " _gq{n}(lowp int _gd, ");
                self.param(ParameterDirection::In, ty, p, "_gv", &mut t);
                t.push_str(") {\n  return _gv;\n}\n");
            }
        }
        self.helper_text.push_str(&t);
    }

    fn unary(&mut self, op: UnaryOp, operand: &Expr, out: &mut String) {
        let prefix = match op {
            UnaryOp::Plus => "+",
            UnaryOp::Minus => "-",
            UnaryOp::Not => "!",
            UnaryOp::BitNot => "~",
            UnaryOp::PreIncrement => "++",
            UnaryOp::PreDecrement => "--",
            UnaryOp::PostIncrement | UnaryOp::PostDecrement => "",
        };
        let writes = !matches!(
            op,
            UnaryOp::Plus | UnaryOp::Minus | UnaryOp::Not | UnaryOp::BitNot
        );
        if writes && self.has_dynamic_index(operand) {
            self.guarded_store(operand, Store::Unary(op), None, out);
            return;
        }
        out.push('(');
        out.push_str(prefix);
        self.expr(operand, out);
        out.push_str(match op {
            UnaryOp::PostIncrement => "++",
            UnaryOp::PostDecrement => "--",
            _ => "",
        });
        out.push(')');
    }

    /// A variable where an expression names it: a built-in constant as the
    /// declaration the header makes of it (`_gMaxDrawBuffers`, ...), an
    /// aliased attribute as its view of the shared inputs.
    fn reference(&mut self, sym: crate::symbol::Symbol, id: VarId, out: &mut String) {
        if id == VarId::NONE {
            // The checker resolves every identifier of a shader that
            // compiles; should one be left, it keeps its renamed name.
            debug_assert!(false, "an unresolved identifier in a checked shader");
            self.long.user(out, &self.unit.symbols[sym]);
            return;
        }
        let v = self.var(id);
        if v.builtin && v.storage == Storage::Const {
            let name = &self.unit.symbols[v.name];
            match (v.value.as_deref(), name.strip_prefix("gl_")) {
                (Some([_]), Some(rest)) => {
                    out.push_str("_g");
                    out.push_str(rest);
                }
                (Some([x]), None) => literal(*x, out),
                _ => {
                    debug_assert!(false, "a built-in constant without one value");
                    out.push_str(name);
                }
            }
            return;
        }
        if self.is_depth_range(id) {
            self.depth_range_value(out);
            return;
        }
        // Window y, which the flip uniform mirrors for a window surface
        // (slice 5 ruling G9, `FLIP_UNIFORM`).
        if v.builtin && self.stage == Stage::Fragment {
            let f = super::FLIP_UNIFORM;
            match &self.unit.symbols[v.name] {
                "gl_FragCoord" => {
                    let _ = write!(
                        out,
                        "vec4(gl_FragCoord.x, ({f}.y + {f}.x * gl_FragCoord.y), gl_FragCoord.z, gl_FragCoord.w)"
                    );
                    return;
                }
                "gl_PointCoord" => {
                    let _ = write!(
                        out,
                        "vec2(gl_PointCoord.x, (0.5 + {f}.x * (gl_PointCoord.y - 0.5)))"
                    );
                    return;
                }
                _ => {}
            }
        }
        if v.storage == Storage::Attribute && self.stage == Stage::Vertex {
            let name = &self.unit.symbols[v.name];
            if let Some((at, true)) = self.attributes.get(name) {
                let ty = v.ty;
                self.attribute_view(ty, at, out);
                return;
            }
        }
        self.var_name(id, out);
    }

    /// An aliased attribute of type `ty` at location `at`: its components
    /// of the `vec4` inputs (ruling F3).
    fn attribute_view(&self, ty: Type, at: u32, out: &mut String) {
        const SWIZZLE: [&str; 5] = ["", ".x", ".xy", ".xyz", ""];
        out.push('(');
        match ty.base {
            Base::Matrix(cols, rows) => {
                let _ = write!(out, "{}(", ty.base.basic_name().expect("a matrix"));
                for c in 0..u32::from(cols) {
                    if c > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "_ga{}{}", at + c, SWIZZLE[usize::from(rows)]);
                }
                out.push(')');
            }
            Base::Vector(_, n) => {
                let _ = write!(out, "_ga{at}{}", SWIZZLE[usize::from(n)]);
            }
            _ => {
                let _ = write!(out, "_ga{at}.x");
            }
        }
        out.push(')');
    }

    // ---- Stores through dynamic indices (ruling F2) -----------------------

    /// Whether the l-value `e` indexes dynamically on its way to its root.
    fn has_dynamic_index(&self, mut e: &Expr) -> bool {
        loop {
            match &e.kind {
                ExprKind::Index(base, _, kind) => {
                    if !matches!(kind, IndexKind::Constant(_)) {
                        return true;
                    }
                    e = base;
                }
                ExprKind::Field(base, _) => e = base,
                _ => return false,
            }
        }
    }

    /// The path of an l-value or sampler expression: its root variable and
    /// steps, each dynamic index emitted as its text.
    fn path(&mut self, e: &Expr) -> Option<Path> {
        let mut chain = Vec::new();
        let mut x = e;
        let root = loop {
            match &x.kind {
                ExprKind::Index(base, ..) | ExprKind::Field(base, _) => {
                    chain.push(x);
                    x = base;
                }
                ExprKind::Identifier(_, id) => break *id,
                _ => return None,
            }
        };
        let mut steps = Vec::with_capacity(chain.len());
        let mut precision = if root == VarId::NONE {
            None
        } else {
            self.var(root).precision
        };
        for x in chain.into_iter().rev() {
            match &x.kind {
                ExprKind::Index(base, index, kind) => match kind {
                    IndexKind::Constant(v) => steps.push(Step::Constant(*v)),
                    _ => {
                        let n = index_len(self.type_of(base));
                        let mut t = String::new();
                        self.expr(index, &mut t);
                        steps.push(Step::Dynamic(t, n));
                    }
                },
                ExprKind::Field(base, name) => {
                    let mut t = String::new();
                    match self.type_of(base).base {
                        Base::Struct(id) => {
                            self.member_name(id, name.sym, &mut t);
                            precision = self
                                .c
                                .types
                                .field(id, name.sym)
                                .and_then(|(_, _, f)| f.precision);
                        }
                        _ => t.push_str(&self.unit.symbols[name.sym]),
                    }
                    steps.push(Step::Field(t));
                }
                _ => unreachable!(),
            }
        }
        Some(Path {
            root,
            steps,
            precision,
        })
    }

    /// Moves each dynamic index of `path` into a new int temporary,
    /// assigned in `items`, and returns the in-range test of them all.
    fn index_temps(&mut self, path: &mut Path, items: &mut Vec<String>) -> String {
        let mut test = String::new();
        for step in &mut path.steps {
            if let Step::Dynamic(text, n) = step {
                let t = self.temp("_gt", Type::INT, None);
                items.push(format!("{t} = {text}"));
                if !test.is_empty() {
                    test.push_str(" && ");
                }
                let _ = write!(test, "{t} >= 0 && {t} < {n}");
                *text = t;
            }
        }
        test
    }

    /// `path` with its index temporaries as indices, or clamped.
    fn path_text(&self, path: &Path, clamped: bool, out: &mut String) {
        self.var_name(path.root, out);
        for step in &path.steps {
            match step {
                Step::Constant(v) => {
                    let _ = write!(out, "[{v}]");
                }
                Step::Dynamic(t, n) if clamped => {
                    let _ = write!(out, "[clamp({t}, 0, {})]", n.saturating_sub(1));
                }
                Step::Dynamic(t, _) => {
                    let _ = write!(out, "[{t}]");
                }
                Step::Field(f) => {
                    out.push('.');
                    out.push_str(f);
                }
            }
        }
    }

    /// A store through a dynamic index: `(t = i, ..., v = rhs, in range ?
    /// (lvalue op v) : clamped lvalue)`. The indices and the value are
    /// evaluated once, in order; out of range nothing is written, and the
    /// expression's value is the clamped element's.
    fn guarded_store(&mut self, lv: &Expr, store: Store, rhs: Option<&Expr>, out: &mut String) {
        let Some(mut path) = self.path(lv) else {
            // Every l-value roots at a variable (§5.8), so this cannot
            // happen in a checked shader. Should it, the store is kept,
            // through clamped indices, rather than dropped.
            debug_assert!(false, "a dynamically indexed l-value with no root variable");
            let mut target = String::new();
            self.expr(lv, &mut target);
            out.push('(');
            match store {
                Store::Assign(op) => {
                    out.push_str(&target);
                    out.push_str(assign_text(op));
                    if let Some(r) = rhs {
                        self.expr(r, out);
                    }
                }
                Store::Unary(op @ (UnaryOp::PostIncrement | UnaryOp::PostDecrement)) => {
                    out.push_str(&target);
                    out.push_str(if op == UnaryOp::PostIncrement {
                        "++"
                    } else {
                        "--"
                    });
                }
                Store::Unary(op) => {
                    out.push_str(if op == UnaryOp::PreIncrement {
                        "++"
                    } else {
                        "--"
                    });
                    out.push_str(&target);
                }
            }
            out.push(')');
            return;
        };
        let mut items = Vec::new();
        let test = self.index_temps(&mut path, &mut items);
        // A stored value takes the l-value's precision, as the store
        // converts it; a compound operation's precision also depends on
        // the value's, which is not knowable, so it is highp.
        let precision = match store {
            Store::Assign(AssignOp::Assign) => path.precision,
            _ => None,
        };
        let value = rhs.map(|r| {
            let t = self.temp("_gt", self.type_of(r), precision);
            let mut text = String::new();
            self.expr(r, &mut text);
            items.push(format!("{t} = {text}"));
            t
        });
        out.push('(');
        for item in &items {
            out.push_str(item);
            out.push_str(", ");
        }
        let _ = write!(out, "(({test}) ? (");
        let mut target = String::new();
        self.path_text(&path, false, &mut target);
        match store {
            Store::Assign(op) => {
                out.push_str(&target);
                out.push_str(assign_text(op));
                out.push_str(value.as_deref().unwrap_or(""));
            }
            Store::Unary(UnaryOp::PreIncrement) => {
                let _ = write!(out, "++{target}");
            }
            Store::Unary(UnaryOp::PreDecrement) => {
                let _ = write!(out, "--{target}");
            }
            Store::Unary(UnaryOp::PostIncrement) => {
                let _ = write!(out, "{target}++");
            }
            Store::Unary(_) => {
                let _ = write!(out, "{target}--");
            }
        }
        out.push_str(") : ");
        self.path_text(&path, true, out);
        out.push_str("))");
    }

    // ---- Calls ------------------------------------------------------------

    /// Whether the sampler-typed argument `e` selects through a dynamic
    /// index (which only a loop index can be, Appendix A §5).
    fn sampler_is_dynamic(&self, e: &Expr) -> bool {
        self.c.types.contains_sampler(self.type_of(e)) && self.has_dynamic_index(e)
    }

    /// A call. `valued` asks for a value WebGL 2 accepts as an operand
    /// of `,` or `?:`: a void call then goes through a forwarder. A
    /// texture lookup the stage swizzles is `_gSwz(<lookup>, <index of
    /// the sampler element>)`: every built-in function whose first
    /// parameter is a sampler, but `textureSize` (OpenGL ES 3.0.6
    /// §3.9.2.1 swizzles what a lookup returns; a size is no lookup).
    fn call(&mut self, e: &Expr, call: &Call, out: &mut String, valued: bool) {
        let lookup = match (call.target, call.args.first()) {
            (Target::Builtin(id), Some(sampler)) if self.swizzle && self.type_of(sampler).is_sampler() => {
                let ret = self.type_of(e);
                let mut name = String::new();
                self.type_name(ret, &mut name);
                let bit = SWZ_TYPES.iter().position(|t| t.0 == name);
                debug_assert!(
                    bit.is_some() || builtin_name(BuiltinId(id)) == "textureSize",
                    "a sampler built-in of another result: {name}"
                );
                bit.filter(|_| builtin_name(BuiltinId(id)) != "textureSize").map(|b| (b, sampler))
            }
            _ => None,
        };
        let Some((bit, sampler)) = lookup else {
            return self.call_unswizzled(e, call, out, valued);
        };
        self.swizzles |= 1 << bit;
        let index = self.sampler_index(sampler);
        out.push_str("_gSwz(");
        self.call_unswizzled(e, call, out, valued);
        let _ = write!(out, ", {index})");
    }

    /// Argument `a` of a call, clamped to the level-of-detail bias range
    /// if it is a lookup's `bias`.
    fn argument(&mut self, a: &Expr, bias: bool, out: &mut String) {
        if !bias {
            return self.expr(a, out);
        }
        let most = crate::check::MAX_TEXTURE_LOD_BIAS;
        out.push_str("clamp(");
        self.expr(a, out);
        let _ = write!(out, ", {:?}, {most:?})", -most);
    }

    /// A call, as [`Self::call`] describes, but for the swizzle.
    fn call_unswizzled(&mut self, e: &Expr, call: &Call, out: &mut String, valued: bool) {
        let mut name = String::new();
        let mut params: Vec<(ParameterDirection, Option<Precision>)> = Vec::new();
        let mut ret_precision = None;
        let mut function = None;
        match call.target {
            Target::Constructor => self.array_type_name(self.type_of(e), &mut name),
            Target::Builtin(id) => {
                let id = BuiltinId(id);
                name.push_str(builtin_name(id));
                // `modf`'s out argument is stored like a user function's.
                let t = id.template();
                params = (0..t.params.len())
                    .map(|j| {
                        let dir = if t.is_out(j) {
                            ParameterDirection::Out
                        } else {
                            ParameterDirection::In
                        };
                        (dir, None)
                    })
                    .collect();
            }
            Target::Function(i) => {
                let f = &self.c.functions[i as usize];
                self.long.user(&mut name, &self.unit.symbols[f.name]);
                if &self.unit.symbols[f.name] == "main" {
                    name.clear();
                    name.push_str("main");
                }
                params = f
                    .params
                    .iter()
                    .map(|p| (p.direction, p.precision))
                    .collect();
                ret_precision = f.ret_precision;
                function = Some(i);
            }
            Target::Unresolved => debug_assert!(false, "an unresolved call in a checked shader"),
        }
        // A lookup's bias argument, clamped to the reported limit
        // (`check::MAX_TEXTURE_LOD_BIAS`), as ES 3.0 clamps it (OpenGL ES
        // 3.0.6 §3.8.10): the renderer's own limit may be larger.
        let bias = match call.target {
            Target::Builtin(id) if BuiltinId(id).template().bias => call.args.len().checked_sub(1),
            _ => None,
        };
        let direction = |j: usize| params.get(j).map_or(ParameterDirection::In, |p| p.0);
        let precision = |j: usize| params.get(j).and_then(|p| p.1);
        let ret = self.type_of(e);
        let guard = call
            .args
            .iter()
            .enumerate()
            .any(|(j, a)| direction(j) != ParameterDirection::In && self.has_dynamic_index(a));
        let select = call.args.iter().any(|a| self.sampler_is_dynamic(a));
        // A void call is an operand of `,` when it is guarded (below) or
        // when the caller asks for a value: it then returns an int.
        let int_result = ret == Type::VOID && (guard || valued);
        debug_assert!(
            !int_result || function.is_some(),
            "only user functions are void"
        );
        if !guard && !select {
            if let (true, Some(i)) = (int_result, function) {
                name = self.forwarder(Forward::Void(i));
            }
            // A y derivative changes sign with window y (slice 5 ruling G9).
            let flip_y = matches!(call.target, Target::Builtin(_)) && name == "dFdy";
            if flip_y {
                let _ = write!(out, "({}.x * ", super::FLIP_UNIFORM);
            }
            out.push_str(&name);
            out.push('(');
            for (j, a) in call.args.iter().enumerate() {
                if j > 0 {
                    out.push_str(", ");
                }
                self.argument(a, bias == Some(j), out);
                if function.is_some() && self.swizzle && self.c.types.contains_sampler(self.type_of(a)) {
                    let index = self.sampler_index(a);
                    let _ = write!(out, ", {index}");
                }
            }
            out.push(')');
            if flip_y {
                out.push(')');
            }
            return;
        }

        // The arguments, in order: into temporaries when an out argument
        // is guarded, so each is evaluated once and before the call.
        let mut slots = Vec::with_capacity(call.args.len());
        let mut items = Vec::new();
        let mut stores = Vec::new();
        for (j, a) in call.args.iter().enumerate() {
            let ty = self.type_of(a);
            let dir = direction(j);
            let p = precision(j);
            // A user function's sampler parameter is followed by its hidden
            // index (`Emitter::prototype`), evaluated where the call is:
            // an index has no effect (a constant or a loop index).
            let hidden = (function.is_some() && self.swizzle && self.c.types.contains_sampler(ty)).then(|| Slot::Value {
                text: self.sampler_index(a),
                ty: Type::INT,
                direction: ParameterDirection::In,
                precision: Some(Precision::High),
            });
            if self.sampler_is_dynamic(a) {
                if let Some(path) = self.path(a) {
                    slots.push(Slot::Sampler { path, ty });
                    slots.extend(hidden);
                    continue;
                }
            }
            let arrays = self.c.types.contains_array(ty);
            // In place: without a guard, a value holding a sampler (never
            // an out argument), and an array (or a structure holding one)
            // that no later argument can change, so reading it at the call
            // reads what its turn would.
            let in_place = !guard
                || self.c.types.contains_sampler(ty)
                || (dir == ParameterDirection::In
                    && arrays
                    && call.args[j..].iter().all(|b| self.is_pure(b)));
            if in_place {
                let mut text = String::new();
                self.argument(a, bias == Some(j), &mut text);
                slots.push(Slot::Value {
                    text,
                    ty,
                    direction: dir,
                    precision: p,
                });
                slots.extend(hidden);
                continue;
            }
            let t = self.temp("_gp", ty, p);
            let path = if dir != ParameterDirection::In && self.has_dynamic_index(a) {
                let path = self.path(a);
                debug_assert!(path.is_some(), "a dynamically indexed l-value with no root");
                path
            } else {
                None
            };
            match (dir, path) {
                (ParameterDirection::In, _) => {
                    let mut text = String::new();
                    self.argument(a, bias == Some(j), &mut text);
                    items.push(self.copy(&t, &text, ty, p, false));
                }
                (_, Some(mut path)) => {
                    let test = self.index_temps(&mut path, &mut items);
                    if dir == ParameterDirection::InOut {
                        let mut text = String::new();
                        self.path_text(&path, true, &mut text);
                        items.push(self.copy(&t, &text, ty, p, false));
                    }
                    let mut target = String::new();
                    self.path_text(&path, false, &mut target);
                    stores.push(if arrays {
                        let assign = self.forwarder(Forward::Assign(ty, p));
                        format!("(({test}) ? {assign}({target}, {t}) : 0)")
                    } else {
                        format!("(({test}) ? ({target} = {t}) : {t})")
                    });
                }
                (_, None) => {
                    let target = self.expr_text(a);
                    if dir == ParameterDirection::InOut {
                        items.push(self.copy(&t, &target, ty, p, false));
                    }
                    stores.push(self.copy(&target, &t, ty, p, true));
                }
            }
            slots.push(Slot::Value {
                text: t,
                ty,
                direction: dir,
                precision: p,
            });
        }

        let core = if select {
            self.select_helpers(&name, ret, ret_precision, &slots, int_result)
        } else {
            if let (true, Some(i)) = (int_result, function) {
                name = self.forwarder(Forward::Void(i));
            }
            let mut core = format!("{name}(");
            for (j, s) in slots.iter().enumerate() {
                if j > 0 {
                    core.push_str(", ");
                }
                if let Slot::Value { text, .. } = s {
                    core.push_str(text);
                }
            }
            core.push(')');
            core
        };
        if !guard {
            out.push_str(&core);
            return;
        }
        let result = (ret != Type::VOID).then(|| self.temp("_gp", ret, ret_precision));
        out.push('(');
        for item in &items {
            out.push_str(item);
            out.push_str(", ");
        }
        match &result {
            Some(r) => {
                let _ = write!(out, "{r} = {core}");
            }
            None => out.push_str(&core),
        }
        for s in &stores {
            out.push_str(", ");
            out.push_str(s);
        }
        match &result {
            Some(r) => {
                let _ = write!(out, ", {r}");
            }
            // A void call's value is an int (both branches of a void
            // `?:` must have one type).
            None if valued => out.push_str(", 0"),
            None => {}
        }
        out.push(')');
    }

    /// `dst = src` as an operand of `,`: through a forwarder for an array
    /// or a structure holding one (WebGL 2 refuses those as operands),
    /// `(dst = src)` with `paren`.
    fn copy(
        &mut self,
        dst: &str,
        src: &str,
        ty: Type,
        p: Option<Precision>,
        paren: bool,
    ) -> String {
        if self.c.types.contains_array(ty) {
            let assign = self.forwarder(Forward::Assign(ty, p));
            format!("{assign}({dst}, {src})")
        } else if paren {
            format!("({dst} = {src})")
        } else {
            format!("{dst} = {src}")
        }
    }

    // ---- Sampler-array selection (ruling F1) ------------------------------

    /// A helper parameter declaration, with `precision`, or highp where
    /// that is not knowable (`None`) and the type has precision.
    fn param(
        &self,
        direction: ParameterDirection,
        ty: Type,
        precision: Option<Precision>,
        name: &str,
        out: &mut String,
    ) {
        match direction {
            ParameterDirection::In => {}
            ParameterDirection::Out => out.push_str("out "),
            ParameterDirection::InOut => out.push_str("inout "),
        }
        self.declaration(ty, Some(precision.unwrap_or(Precision::High)), name, out);
    }

    /// Calls `name` with `slots` through a chain of helpers, one per
    /// dynamic sampler argument, each selecting that argument's element by
    /// its indices and passing the rest on. Returns the call of the first.
    /// With `int_result`, a void callee's helpers return 0, so the call is
    /// an operand WebGL 2 accepts in `,` and `?:`.
    fn select_helpers(
        &mut self,
        name: &str,
        ret: Type,
        ret_precision: Option<Precision>,
        slots: &[Slot],
        int_result: bool,
    ) -> String {
        let dynamic: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s, Slot::Sampler { .. }))
            .map(|(j, _)| j)
            .collect();
        let first = self.helpers;
        self.helpers += dynamic.len() as u32;
        let mut ret_text = String::new();
        if ret == Type::VOID {
            ret_text.push_str(if int_result { "lowp int" } else { "void" });
        } else {
            let p = ret_precision.unwrap_or(Precision::High);
            self.declaration(ret, Some(p), "", &mut ret_text);
            ret_text.truncate(ret_text.trim_end().len());
        }
        // The last helper first: each calls the next.
        let mut text = String::new();
        for (t, &d) in dynamic.iter().enumerate().rev() {
            let _ = write!(text, "{ret_text} _gh{}(", first + t as u32);
            let mut params = Vec::new();
            for (j, s) in slots.iter().enumerate() {
                let mut p = String::new();
                match s {
                    Slot::Value {
                        ty,
                        direction,
                        precision,
                        ..
                    } => {
                        self.param(*direction, *ty, *precision, &format!("_gp{j}"), &mut p);
                        params.push(p);
                    }
                    Slot::Sampler { ty, path } => {
                        let resolved = dynamic.iter().position(|&x| x == j).unwrap() < t;
                        if resolved {
                            let name = format!("_gp{j}");
                            self.param(ParameterDirection::In, *ty, path.precision, &name, &mut p);
                            params.push(p);
                        } else {
                            let root = self.var(path.root);
                            let (ty, precision) = (root.ty, root.precision);
                            let name = format!("_gr{j}");
                            self.param(ParameterDirection::In, ty, precision, &name, &mut p);
                            params.push(p);
                            let mut k = 0;
                            for step in &path.steps {
                                if let Step::Dynamic(..) = step {
                                    params.push(format!("highp int _gi{j}_{k}"));
                                    k += 1;
                                }
                            }
                        }
                    }
                }
            }
            text.push_str(&params.join(", "));
            text.push_str(") {\n");
            // Calls the next helper, or the function, with argument `d` as
            // `arg`.
            let next = |arg: &str| -> String {
                let mut c = String::new();
                if t + 1 < dynamic.len() {
                    let _ = write!(c, "_gh{}(", first + t as u32 + 1);
                } else {
                    let _ = write!(c, "{name}(");
                }
                let mut args = Vec::new();
                for (j, s) in slots.iter().enumerate() {
                    match s {
                        Slot::Value { .. } => args.push(format!("_gp{j}")),
                        Slot::Sampler { path, .. } => {
                            let at = dynamic.iter().position(|&x| x == j).unwrap();
                            if j == d {
                                args.push(String::from(arg));
                            } else if at < t {
                                args.push(format!("_gp{j}"));
                            } else {
                                args.push(format!("_gr{j}"));
                                let mut k = 0;
                                for step in &path.steps {
                                    if let Step::Dynamic(..) = step {
                                        args.push(format!("_gi{j}_{k}"));
                                        k += 1;
                                    }
                                }
                            }
                        }
                    }
                }
                c.push_str(&args.join(", "));
                c.push(')');
                c
            };
            let Slot::Sampler { path, .. } = &slots[d] else {
                unreachable!()
            };
            let mut body = String::new();
            let root = format!("_gr{d}");
            if ret == Type::VOID {
                select_statement(&path.steps, 0, 0, d, root, &next, &mut body);
                let _ = writeln!(text, "  {body}");
                if int_result {
                    text.push_str("  return 0;\n");
                }
            } else {
                select_expr(&path.steps, 0, 0, d, root, &next, &mut body);
                let _ = writeln!(text, "  return {body};");
            }
            text.push_str("}\n");
        }
        self.helper_text.push_str(&text);

        // The first helper's call: every argument, the dynamic ones as
        // their roots and index values.
        let mut call = format!("_gh{first}(");
        let mut args = Vec::new();
        for s in slots {
            match s {
                Slot::Value { text, .. } => args.push(text.clone()),
                Slot::Sampler { path, .. } => {
                    let mut root = String::new();
                    self.var_name(path.root, &mut root);
                    args.push(root);
                    for step in &path.steps {
                        if let Step::Dynamic(text, _) = step {
                            args.push(text.clone());
                        }
                    }
                }
            }
        }
        call.push_str(&args.join(", "));
        call.push(')');
        call
    }
}

/// The selection over the dynamic steps of a sampler path from `pos`, as
/// an expression: `(i <= 0 ? X0 : i == 1 ? X1 : ... : Xn-1)`, nested per
/// step, with `next(path)` at each leaf. `k` counts the dynamic steps
/// before `pos`; `d` is the argument.
fn select_expr(
    steps: &[Step],
    pos: usize,
    k: usize,
    d: usize,
    mut acc: String,
    next: &dyn Fn(&str) -> String,
    out: &mut String,
) {
    for (p, step) in steps.iter().enumerate().skip(pos) {
        match step {
            Step::Constant(v) => {
                let _ = write!(acc, "[{v}]");
            }
            Step::Field(f) => {
                acc.push('.');
                acc.push_str(f);
            }
            Step::Dynamic(_, n) => {
                out.push('(');
                for i in 0..*n {
                    if i + 1 < *n {
                        if i == 0 {
                            let _ = write!(out, "_gi{d}_{k} <= 0 ? ");
                        } else {
                            let _ = write!(out, "_gi{d}_{k} == {i} ? ");
                        }
                    }
                    select_expr(steps, p + 1, k + 1, d, format!("{acc}[{i}]"), next, out);
                    if i + 1 < *n {
                        out.push_str(" : ");
                    }
                }
                out.push(')');
                return;
            }
        }
    }
    out.push_str(&next(&acc));
}

/// [`select_expr`] as statements, for a function returning void.
fn select_statement(
    steps: &[Step],
    pos: usize,
    k: usize,
    d: usize,
    mut acc: String,
    next: &dyn Fn(&str) -> String,
    out: &mut String,
) {
    for (p, step) in steps.iter().enumerate().skip(pos) {
        match step {
            Step::Constant(v) => {
                let _ = write!(acc, "[{v}]");
            }
            Step::Field(f) => {
                acc.push('.');
                acc.push_str(f);
            }
            Step::Dynamic(_, n) => {
                for i in 0..*n {
                    if i > 0 {
                        out.push_str(" else ");
                    }
                    if i + 1 < *n {
                        if i == 0 {
                            let _ = write!(out, "if (_gi{d}_{k} <= 0) ");
                        } else {
                            let _ = write!(out, "if (_gi{d}_{k} == {i}) ");
                        }
                    }
                    out.push_str("{ ");
                    select_statement(steps, p + 1, k + 1, d, format!("{acc}[{i}]"), next, out);
                    out.push_str(" }");
                }
                return;
            }
        }
    }
    out.push_str(&next(&acc));
    out.push(';');
}
