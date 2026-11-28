//! Expressions (see the module documentation of [`super`]): every
//! operator parenthesized, texture functions renamed, dynamic indices
//! clamped and their stores guarded (ruling F2), and sampler-array
//! arguments selected by helpers (ruling F1).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use super::stage::{Emitter, float_literal, int_literal, literal};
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
    }
}

fn assign_text(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Assign => " = ",
        AssignOp::Multiply => " *= ",
        AssignOp::Divide => " /= ",
        AssignOp::Add => " += ",
        AssignOp::Subtract => " -= ",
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
        (None, Base::Vector(_, n) | Base::Matrix(n)) => u32::from(n),
        _ => 1,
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
}

/// An argument of a call the emitter rewrites.
enum Slot {
    /// A value, already emitted (or the temporary holding it).
    Value {
        text: String,
        ty: Type,
        direction: ParameterDirection,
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
            ExprKind::Identifier(_, id) => self.reference(*id, out),
            ExprKind::IntConstant(v) => int_literal(*v as i32, out),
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
                self.expr(base, out);
                out.push('.');
                match self.type_of(base).base {
                    Base::Struct(id) => self.member_name(id, name.sym, out),
                    _ => out.push_str(&self.unit.symbols[name.sym]),
                }
            }
            ExprKind::Call(call) => self.call(e, call, out),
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
            ExprKind::Conditional(c, a, b) => {
                out.push('(');
                self.expr(c, out);
                out.push_str(" ? ");
                self.expr(a, out);
                out.push_str(" : ");
                self.expr(b, out);
                out.push(')');
            }
            ExprKind::Comma(list) => {
                out.push('(');
                for (i, x) in list.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    self.expr(x, out);
                }
                out.push(')');
            }
        }
    }

    fn unary(&mut self, op: UnaryOp, operand: &Expr, out: &mut String) {
        let prefix = match op {
            UnaryOp::Plus => "+",
            UnaryOp::Minus => "-",
            UnaryOp::Not => "!",
            UnaryOp::PreIncrement => "++",
            UnaryOp::PreDecrement => "--",
            UnaryOp::PostIncrement | UnaryOp::PostDecrement => "",
        };
        let writes = !matches!(op, UnaryOp::Plus | UnaryOp::Minus | UnaryOp::Not);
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

    /// A variable where an expression names it: a built-in constant as its
    /// value, an aliased attribute as its view of the shared inputs.
    fn reference(&mut self, id: VarId, out: &mut String) {
        if id == VarId::NONE {
            return;
        }
        let v = self.var(id);
        if v.builtin && v.storage == Storage::Const {
            if let Some([x]) = v.value.as_deref() {
                literal(*x, out);
                return;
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
            Base::Matrix(n) => {
                let _ = write!(out, "mat{n}(");
                for c in 0..u32::from(n) {
                    if c > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "_ga{}{}", at + c, SWIZZLE[usize::from(n)]);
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
                        Base::Struct(id) => self.member_name(id, name.sym, &mut t),
                        _ => t.push_str(&self.unit.symbols[name.sym]),
                    }
                    steps.push(Step::Field(t));
                }
                _ => unreachable!(),
            }
        }
        Some(Path { root, steps })
    }

    /// Moves each dynamic index of `path` into a new int temporary,
    /// assigned in `items`, and returns the in-range test of them all.
    fn index_temps(&mut self, path: &mut Path, items: &mut Vec<String>) -> String {
        let mut test = String::new();
        for step in &mut path.steps {
            if let Step::Dynamic(text, n) = step {
                let t = self.temp("_gt", Type::INT);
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
            self.expr(lv, out);
            return;
        };
        let mut items = Vec::new();
        let test = self.index_temps(&mut path, &mut items);
        let value = rhs.map(|r| {
            let t = self.temp("_gt", self.type_of(r));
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

    fn call(&mut self, e: &Expr, call: &Call, out: &mut String) {
        let mut name = String::new();
        let directions: Vec<ParameterDirection> = match call.target {
            Target::Constructor => {
                self.type_name(self.type_of(e), &mut name);
                Vec::new()
            }
            Target::Builtin(id) => {
                name.push_str(builtin_name(BuiltinId(id)));
                Vec::new()
            }
            Target::Function(i) => {
                let f = &self.c.functions[i as usize];
                self.long.user(&mut name, &self.unit.symbols[f.name]);
                if &self.unit.symbols[f.name] == "main" {
                    name.clear();
                    name.push_str("main");
                }
                f.params.iter().map(|p| p.direction).collect()
            }
            Target::Unresolved => Vec::new(),
        };
        let direction = |j: usize| directions.get(j).copied().unwrap_or(ParameterDirection::In);
        let guard = call
            .args
            .iter()
            .enumerate()
            .any(|(j, a)| direction(j) != ParameterDirection::In && self.has_dynamic_index(a));
        let select = call.args.iter().any(|a| self.sampler_is_dynamic(a));
        if !guard && !select {
            out.push_str(&name);
            out.push('(');
            for (j, a) in call.args.iter().enumerate() {
                if j > 0 {
                    out.push_str(", ");
                }
                self.expr(a, out);
            }
            out.push(')');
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
            if self.sampler_is_dynamic(a) {
                if let Some(path) = self.path(a) {
                    slots.push(Slot::Sampler { path, ty });
                    continue;
                }
            }
            if !guard || self.c.types.contains_sampler(ty) {
                let mut text = String::new();
                self.expr(a, &mut text);
                slots.push(Slot::Value {
                    text,
                    ty,
                    direction: dir,
                });
                continue;
            }
            let t = self.temp("_gp", ty);
            match dir {
                ParameterDirection::In => {
                    let mut text = String::new();
                    self.expr(a, &mut text);
                    items.push(format!("{t} = {text}"));
                }
                _ if self.has_dynamic_index(a) => {
                    let Some(mut path) = self.path(a) else {
                        continue;
                    };
                    let test = self.index_temps(&mut path, &mut items);
                    if dir == ParameterDirection::InOut {
                        let mut text = String::new();
                        self.path_text(&path, true, &mut text);
                        items.push(format!("{t} = {text}"));
                    }
                    let mut target = String::new();
                    self.path_text(&path, false, &mut target);
                    stores.push(format!("(({test}) ? ({target} = {t}) : {t})"));
                }
                _ => {
                    let mut target = String::new();
                    self.expr(a, &mut target);
                    if dir == ParameterDirection::InOut {
                        items.push(format!("{t} = {target}"));
                    }
                    stores.push(format!("({target} = {t})"));
                }
            }
            slots.push(Slot::Value {
                text: t,
                ty,
                direction: dir,
            });
        }

        let ret = self.type_of(e);
        let core = if select {
            self.select_helpers(&name, ret, &slots)
        } else {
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
        let result = (ret != Type::VOID).then(|| self.temp("_gp", ret));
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
        if let Some(r) = &result {
            let _ = write!(out, ", {r}");
        }
        out.push(')');
    }

    // ---- Sampler-array selection (ruling F1) ------------------------------

    /// A helper parameter declaration, highp where the type has precision.
    fn param(&self, direction: ParameterDirection, ty: Type, name: &str, out: &mut String) {
        match direction {
            ParameterDirection::In => {}
            ParameterDirection::Out => out.push_str("out "),
            ParameterDirection::InOut => out.push_str("inout "),
        }
        self.declaration(ty, Some(Precision::High), name, out);
    }

    /// Calls `name` with `slots` through a chain of helpers, one per
    /// dynamic sampler argument, each selecting that argument's element by
    /// its indices and passing the rest on. Returns the call of the first.
    fn select_helpers(&mut self, name: &str, ret: Type, slots: &[Slot]) -> String {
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
            ret_text.push_str("void");
        } else {
            self.declaration(ret, Some(Precision::High), "", &mut ret_text);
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
                    Slot::Value { ty, direction, .. } => {
                        self.param(*direction, *ty, &format!("_gp{j}"), &mut p);
                        params.push(p);
                    }
                    Slot::Sampler { ty, path } => {
                        let resolved = dynamic.iter().position(|&x| x == j).unwrap() < t;
                        if resolved {
                            self.param(ParameterDirection::In, *ty, &format!("_gp{j}"), &mut p);
                            params.push(p);
                        } else {
                            let root = self.var(path.root).ty;
                            self.param(ParameterDirection::In, root, &format!("_gr{j}"), &mut p);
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
