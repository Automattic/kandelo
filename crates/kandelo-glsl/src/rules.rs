//! Statement rules (GLSL ES 1.00.17 §6.1, §6.4), the limits Appendix A
//! sets for OpenGL ES 2.0 (§A.4 loops, §A.5 indexing), and the rules over
//! the whole unit: no recursion (§6.1) and not both gl_FragColor and
//! gl_FragData (§7.2).
//!
//! Appendix A permits an implementation to support more than it
//! mandates. This one applies the limits as errors, as WebGL does, so a
//! shader that compiles here runs on any ES 2.0 implementation: `for`
//! loops of the one form §A.4 describes and no `while` or `do`, and
//! array, vector and matrix indexing with constant-index expressions,
//! except into uniforms in the vertex language (§A.5). dEQP marks the
//! corpus cases that need more with `require full_glsl_es_100_support`.

use alloc::format;
use alloc::vec::Vec;

use crate::Stage;
use crate::ast::*;
use crate::check::Checker;
use crate::scope::{Entry, Storage};
use crate::source::SourceLoc;
use crate::types::Type;

impl Checker<'_> {
    // ---- Jumps (§6.1, §6.4) ---------------------------------------------

    /// `break`, `continue`, `discard` and `return`, after any return
    /// value was checked.
    pub(crate) fn jump(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Break | StmtKind::Continue if self.loops == 0 => {
                let what = if s.kind == StmtKind::Break {
                    "break"
                } else {
                    "continue"
                };
                self.error(s.loc, format!("'{what}' can be used only in a loop (§6.4)"));
            }
            StmtKind::Discard if self.stage == Stage::Vertex => {
                self.error(
                    s.loc,
                    "'discard' can be used only in the fragment language (§6.4)",
                );
            }
            StmtKind::Return(value) => {
                let Some(f) = self.current_fn else {
                    return;
                };
                let ret = self.funcs[f as usize].ret;
                match value {
                    Some(e) => {
                        let ty = self.type_of(e);
                        if ret == Type::VOID {
                            self.error(
                                e.loc,
                                "a function declared void cannot return a value (§6.1)",
                            );
                        } else if !ty.is_error() && !ret.is_error() && ty != ret {
                            let message = format!(
                                "cannot return a value of type {} from a function returning {} \
                                 (no implicit conversions, §6.1)",
                                self.type_name(ty),
                                self.type_name(ret)
                            );
                            self.error(e.loc, message);
                        }
                    }
                    None if ret != Type::VOID && !ret.is_error() => {
                        let message = format!(
                            "a function declared to return {} must return a value (§6.1)",
                            self.type_name(ret)
                        );
                        self.error(s.loc, message);
                    }
                    None => {}
                }
            }
            _ => {}
        }
    }

    // ---- Loops (§A.4) ---------------------------------------------------

    pub(crate) fn unsupported_loop(&mut self, loc: SourceLoc, what: &str) {
        self.error(
            loc,
            format!(
                "'{what}' loops are not supported: OpenGL ES 2.0 requires only for loops of \
                 the form Appendix A §4 describes"
            ),
        );
    }

    /// The loop index a `for` statement's init declares, after checking
    /// that it has the form §A.4 requires: `type-specifier identifier =
    /// constant-expression`, of type int or float.
    pub(crate) fn loop_index(&mut self, init: &Stmt) -> Option<VarId> {
        let found = (|| {
            let StmtKind::Declaration(d) = &init.kind else {
                return None;
            };
            let DeclarationKind::Variables(v) = &d.kind else {
                return None;
            };
            let DeclarationHead::Type(t) = &v.head else {
                return None;
            };
            if t.qualifier.is_some() || v.declarators.len() != 1 {
                return None;
            }
            let d = &v.declarators[0];
            let init = d.initializer.as_deref()?;
            let Some(Entry::Variable(id)) = self.scopes.in_current(d.name.sym) else {
                return None;
            };
            let ty = self.vars[id.0 as usize].ty;
            if ty != Type::INT && ty != Type::FLOAT {
                return None;
            }
            self.constant(init)?;
            Some(id)
        })();
        if found.is_none() {
            self.error(
                init.loc,
                "a for loop's init statement must declare one int or float loop index \
                 initialized with a constant expression (Appendix A §4)",
            );
        }
        found
    }

    /// The condition and step a `for` statement with loop index `index`
    /// must have (§A.4).
    pub(crate) fn for_loop_form(
        &mut self,
        loc: SourceLoc,
        index: Option<VarId>,
        condition: Option<&Condition>,
        step: Option<&Expr>,
    ) {
        let Some(index) = index else {
            return;
        };
        let is_index = |e: &Expr| matches!(e.kind, ExprKind::Identifier(_, id) if id == index);
        let condition_ok = match condition {
            Some(Condition::Expr(Expr {
                kind: ExprKind::Binary(chain),
                ..
            })) if chain.rest.len() == 1
                && is_index(&chain.first)
                && !matches!(
                    chain.rest[0].op,
                    BinaryOp::LogicalAnd | BinaryOp::LogicalOr | BinaryOp::LogicalXor
                ) =>
            {
                self.constant(&chain.rest[0].operand).is_some()
            }
            _ => false,
        };
        if !condition_ok {
            let at = match condition {
                Some(Condition::Expr(e)) => e.loc,
                _ => loc,
            };
            self.error(
                at,
                "a for loop's condition must be 'loop_index relational_operator \
                 constant_expression' (Appendix A §4)",
            );
            return;
        }
        let step_ok = match step.map(|e| &e.kind) {
            Some(ExprKind::Unary(
                UnaryOp::PostIncrement
                | UnaryOp::PostDecrement
                | UnaryOp::PreIncrement
                | UnaryOp::PreDecrement,
                operand,
            )) => is_index(operand),
            Some(ExprKind::Assign(AssignOp::Add | AssignOp::Subtract, lhs, rhs)) => {
                is_index(lhs) && self.constant(rhs).is_some()
            }
            _ => false,
        };
        if !step_ok {
            self.error(
                step.map_or(loc, |e| e.loc),
                "a for loop's expression must be 'loop_index++', 'loop_index--', \
                 'loop_index += constant_expression' or 'loop_index -= constant_expression' \
                 (Appendix A §4)",
            );
        }
    }

    // ---- Indexing (§A.5) ------------------------------------------------

    /// `base[index]` where `index` is not a constant expression.
    pub(crate) fn dynamic_index(&mut self, base: &Expr, index: &Expr) {
        let base_ty = self.type_of(base);
        if self.stage == Stage::Vertex && !self.types.contains_sampler(base_ty.element()) {
            if let Some(id) = root_variable(base) {
                if self.vars[id.0 as usize].storage == Storage::Uniform {
                    return;
                }
            }
        }
        if self.constant_index(index) {
            return;
        }
        let message = format!(
            "an index into {} must be a constant-index expression (constants and loop \
             indices) here (Appendix A §5)",
            self.type_name(base_ty)
        );
        self.error(index.loc, message);
    }

    /// Whether `e` is a constant-index expression (§A.5): built from
    /// constant expressions and loop indices.
    fn constant_index(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::IntConstant(_) | ExprKind::FloatConstant(_) | ExprKind::BoolConstant(_) => {
                true
            }
            ExprKind::Identifier(_, id) => {
                *id != VarId::NONE
                    && (self.vars[id.0 as usize].value.is_some()
                        || self.loop_indices.iter().any(|(i, _)| i == id))
            }
            ExprKind::Index(a, b) => self.constant_index(a) && self.constant_index(b),
            ExprKind::Field(a, _) => self.constant_index(a),
            ExprKind::Unary(op, a) => {
                matches!(op, UnaryOp::Plus | UnaryOp::Minus | UnaryOp::Not)
                    && self.constant_index(a)
            }
            ExprKind::Binary(chain) => {
                self.constant_index(&chain.first)
                    && chain.rest.iter().all(|l| self.constant_index(&l.operand))
            }
            ExprKind::Conditional(a, b, c) => {
                self.constant_index(a) && self.constant_index(b) && self.constant_index(c)
            }
            ExprKind::Comma(list) => list.iter().all(|x| self.constant_index(x)),
            ExprKind::Call(call) => {
                let pure = match call.target {
                    Target::Constructor => true,
                    Target::Builtin(id) => !crate::builtins::BuiltinId(id)
                        .template()
                        .name
                        .starts_with("texture"),
                    _ => false,
                };
                pure && call.args.iter().all(|a| self.constant_index(a))
            }
            ExprKind::Assign(..) => false,
        }
    }

    // ---- The whole unit -------------------------------------------------

    /// Rules over the whole unit, checked at its end.
    pub(crate) fn finish_rules(&mut self) {
        self.no_recursion();
        // §7.2: a shader writes gl_FragColor or gl_FragData, not both.
        if self.stage == Stage::Fragment {
            let written = |c: &Self, n: &str| {
                c.vars
                    .iter()
                    .any(|v| v.builtin && v.written && &c.symbols[v.name] == n)
            };
            if written(self, "gl_FragColor") && written(self, "gl_FragData") {
                let loc = self
                    .builtin_writes
                    .iter()
                    .map(|(_, loc)| *loc)
                    .max_by_key(|l| (l.string, l.line))
                    .unwrap_or_default();
                self.error(
                    loc,
                    "a shader cannot assign both gl_FragColor and gl_FragData (§7.2)",
                );
            }
        }
    }

    /// §6.1: the static call graph has no cycle. A depth-first search
    /// over an explicit stack, so a long call chain costs no native stack.
    fn no_recursion(&mut self) {
        let n = self.funcs.len();
        // 0: not visited, 1: on the current path, 2: done.
        let mut state = Vec::from_iter(core::iter::repeat_n(0u8, n));
        let mut reported = Vec::from_iter(core::iter::repeat_n(false, n));
        for start in 0..n {
            if state[start] != 0 {
                continue;
            }
            let mut stack: Vec<(usize, usize)> = Vec::from([(start, 0)]);
            state[start] = 1;
            while let Some(&mut (f, ref mut next)) = stack.last_mut() {
                if let Some(&callee) = self.funcs[f].calls.get(*next) {
                    *next += 1;
                    let callee = callee as usize;
                    match state[callee] {
                        0 => {
                            state[callee] = 1;
                            stack.push((callee, 0));
                        }
                        1 if !reported[callee] => {
                            reported[callee] = true;
                            let message = format!(
                                "recursion is not allowed: {} can call itself (§6.1)",
                                self.quote(self.funcs[callee].name)
                            );
                            let loc = self.funcs[callee].loc;
                            self.error(loc, message);
                        }
                        _ => {}
                    }
                } else {
                    state[f] = 2;
                    stack.pop();
                }
            }
        }
    }
}

/// The variable an l-value-shaped expression (`a`, `a[i]`, `a.f[j]`)
/// starts from.
fn root_variable(e: &Expr) -> Option<VarId> {
    let mut e = e;
    loop {
        match &e.kind {
            ExprKind::Identifier(_, id) if *id != VarId::NONE => return Some(*id),
            ExprKind::Index(base, _) | ExprKind::Field(base, _) => e = base,
            _ => return None,
        }
    }
}
