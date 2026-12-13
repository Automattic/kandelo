//! Statement rules (GLSL ES 1.00.17 §6.1, §6.4), the one Appendix A
//! limit kept (§A.5 for sampler arrays), and the rules over the whole
//! unit: no recursion (§6.1) and not both gl_FragColor and gl_FragData
//! (§7.2).
//!
//! Appendix A sets the minimum an OpenGL ES 2.0 implementation must
//! support and permits more. This one supports the whole of GLSL ES 1.00,
//! as native drivers do (ruling E8): `while`, `do-while` and general
//! `for` loops, and indexing arrays, vectors and matrices of any storage
//! with any integer expression. The one exception is an array of samplers
//! (or of structures holding them), which takes only §A.5's
//! constant-index expressions: GLSL ES 3.00, the emitter's target, cannot
//! index samplers dynamically. A loop index (§A.4) counts as constant
//! there, since such a loop can be unrolled, unless the body modifies it.
//! The emitter ([`crate::emit`]) defines out-of-range dynamic indices
//! (slice 4b ruling F2) and selects loop-indexed sampler-array elements
//! among constant indices (ruling F1).

use alloc::format;
use alloc::vec::Vec;

use alloc::collections::BTreeSet;

use crate::ast::*;
use crate::check::Checker;
use crate::scope::Entry;
use crate::types::Type;
use crate::{Stage, Version};

impl Checker<'_> {
    // ---- Jumps (§6.1, §6.4) ---------------------------------------------

    /// `break`, `continue`, `discard` and `return`, after any return
    /// value was checked.
    pub(crate) fn jump(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Continue if self.loops == 0 => {
                self.error(s.loc, "'continue' can be used only in a loop (§6.4)");
            }
            StmtKind::Break if self.loops == 0 && self.switches == 0 => {
                let message = match self.version {
                    Version::V100 => "'break' can be used only in a loop (§6.4)",
                    Version::V300 => "'break' can be used only in a loop or a switch (§6.4)",
                };
                self.error(s.loc, message);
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

    // ---- switch (GLSL ES 3.00 §6.2) ----------------------------------------

    /// `switch (selector) { body }`: the selector is a scalar int or uint,
    /// and the body a scope whose first statement is a label and whose
    /// last is not. Each `case` label is a constant expression of the
    /// selector's type, its value distinct from the others'; at most one
    /// `default` label.
    pub(crate) fn switch(&mut self, selector: &mut Expr, body: &mut Block) {
        let ty = self.expr(selector);
        let valid = ty == Type::INT || ty == Type::UINT;
        if !ty.is_error() && !valid {
            let message = format!(
                "the expression of a switch must be a scalar int or uint, not {} (§6.2)",
                self.type_name(ty)
            );
            self.error(selector.loc, message);
        }
        let is_label = |s: &Stmt| matches!(s.kind, StmtKind::Case(_) | StmtKind::Default);
        match body.stmts.first() {
            Some(first) if !is_label(first) => {
                self.error(
                    first.loc,
                    "a switch body must begin with a case or default label (§6.2)",
                );
            }
            _ => {}
        }
        if let Some(last) = body.stmts.last() {
            if is_label(last) {
                self.error(
                    last.loc,
                    "a case or default label must be followed by a statement (§6.2)",
                );
            }
        }
        self.scopes.push();
        self.switches += 1;
        let mut values = BTreeSet::new();
        let mut default = false;
        for s in &mut body.stmts {
            if self.diags.full() {
                break;
            }
            match &mut s.kind {
                StmtKind::Case(value) => {
                    let label = self.expr(value);
                    if label.is_error() || ty.is_error() || !valid {
                        continue;
                    }
                    if label != ty {
                        let message = format!(
                            "a case label of a switch on {} must be {} too, not {} (§6.2)",
                            self.type_name(ty),
                            self.type_name(ty),
                            self.type_name(label)
                        );
                        self.error(value.loc, message);
                        continue;
                    }
                    let Some(v) = self.constant(value).and_then(|v| v.first()?.as_integer()) else {
                        self.error(
                            value.loc,
                            "a case label must be a constant expression (§6.2)",
                        );
                        continue;
                    };
                    if !values.insert(v) {
                        self.error(
                            value.loc,
                            format!("case label {v} appears twice in one switch (§6.2)"),
                        );
                    }
                }
                StmtKind::Default => {
                    if core::mem::replace(&mut default, true) {
                        self.error(s.loc, "a switch can have only one default label (§6.2)");
                    }
                }
                _ => self.statement(s),
            }
        }
        self.switches -= 1;
        self.scopes.pop();
    }

    // ---- Loop indices (§A.4) --------------------------------------------

    /// The loop index a `for` statement's init declares, if the loop has
    /// the form §A.4 describes: an init `type-specifier identifier =
    /// constant-expression` of type int or float, a condition `loop_index
    /// relational_operator constant_expression` and a step that adds or
    /// subtracts a constant. Any other loop is valid GLSL ES 1.00 (ruling
    /// E8) and has no loop index.
    pub(crate) fn loop_index(
        &mut self,
        init: &Stmt,
        condition: Option<&Condition>,
        step: Option<&Expr>,
    ) -> Option<VarId> {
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
        let Some(Entry::Variable(index)) = self.scopes.in_current(d.name.sym) else {
            return None;
        };
        let ty = self.vars[index.0 as usize].ty;
        if ty != Type::INT && ty != Type::FLOAT {
            return None;
        }
        self.constant(init)?;
        let is_index = |e: &Expr| matches!(e.kind, ExprKind::Identifier(_, id) if id == index);
        let condition_ok = match condition {
            Some(Condition::Expr(Expr {
                kind: ExprKind::Binary(chain),
                ..
            })) if chain.rest.len() == 1
                && is_index(&chain.first)
                && matches!(
                    chain.rest[0].op,
                    BinaryOp::Less
                        | BinaryOp::Greater
                        | BinaryOp::LessEqual
                        | BinaryOp::GreaterEqual
                        | BinaryOp::Equal
                        | BinaryOp::NotEqual
                ) =>
            {
                self.constant(&chain.rest[0].operand).is_some()
            }
            _ => false,
        };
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
        (condition_ok && step_ok).then_some(index)
    }

    /// Ends the body of a `for` loop that has a loop index. If the body
    /// modified the index, it was no constant-index expression there, and
    /// the sampler-array indexes that relied on it are errors.
    pub(crate) fn end_loop_index(&mut self) {
        let Some(l) = self.loop_indices.pop() else {
            return;
        };
        if !l.modified {
            return;
        }
        for loc in l.sampler_indexes {
            let message = format!(
                "a sampler array can be indexed only with a constant-index expression, and \
                 the loop index {} is modified in the loop body (Appendix A §5; dynamic \
                 indexing of sampler arrays is not supported)",
                self.quote(self.vars[l.var.0 as usize].name)
            );
            self.error(loc, message);
        }
    }

    // ---- Sampler-array indexing (§A.5) -----------------------------------

    /// `base[index]` where `index` is not a constant expression. GLSL ES
    /// 1.00 allows any integer index into arrays, vectors and matrices
    /// (ruling E8), except into arrays of samplers (or of structures that
    /// hold them): those take only constant-index expressions, the
    /// minimum §A.5 sets, because GLSL ES 3.00 indexes sampler arrays only
    /// with constant expressions. A loop index of an unrolled loop is one.
    pub(crate) fn dynamic_index(&mut self, base: &Expr, index: &Expr) {
        let base_ty = self.type_of(base);
        if !base_ty.is_array() || !self.types.contains_sampler(base_ty.element()) {
            return;
        }
        if self.version == Version::V300 {
            // GLSL ES 3.00 §4.1.7: sampler arrays take only constant
            // integral expressions.
            let message = format!(
                "a sampler array ({}) can be indexed only with a constant integral expression \
                 (§4.1.7)",
                self.type_name(base_ty)
            );
            self.error(index.loc, message);
            return;
        }
        let mut loops = Vec::new();
        if self.constant_index(index, &mut loops) {
            for l in loops {
                self.loop_indices[l].sampler_indexes.push(index.loc);
            }
            return;
        }
        let message = format!(
            "a sampler array ({}) can be indexed only with a constant-index expression: \
             constants, and the indices of for loops of the form Appendix A §4 describes \
             (Appendix A §5; dynamic indexing of sampler arrays is not supported)",
            self.type_name(base_ty)
        );
        self.error(index.loc, message);
    }

    /// Whether `e` is a constant-index expression (§A.5): built from
    /// constant expressions and loop indices. Adds the [`Self::loop_indices`]
    /// positions of the loop indices it uses to `loops`.
    fn constant_index(&mut self, e: &Expr, loops: &mut Vec<usize>) -> bool {
        match &e.kind {
            ExprKind::IntConstant(_)
            | ExprKind::UintConstant(_)
            | ExprKind::FloatConstant(_)
            | ExprKind::BoolConstant(_)
            | ExprKind::Length(_) => true,
            ExprKind::Identifier(_, id) => {
                if *id == VarId::NONE {
                    return false;
                }
                if self.vars[id.0 as usize].value.is_some() {
                    return true;
                }
                match self.loop_indices.iter().position(|l| l.var == *id) {
                    Some(l) => {
                        loops.push(l);
                        true
                    }
                    None => false,
                }
            }
            ExprKind::Index(a, b, _) => {
                self.constant_index(a, loops) && self.constant_index(b, loops)
            }
            ExprKind::Field(a, _) => self.constant_index(a, loops),
            ExprKind::Unary(op, a) => {
                matches!(op, UnaryOp::Plus | UnaryOp::Minus | UnaryOp::Not)
                    && self.constant_index(a, loops)
            }
            ExprKind::Binary(chain) => {
                self.constant_index(&chain.first, loops)
                    && chain
                        .rest
                        .iter()
                        .all(|l| self.constant_index(&l.operand, loops))
            }
            ExprKind::Conditional(a, b, c) => {
                self.constant_index(a, loops)
                    && self.constant_index(b, loops)
                    && self.constant_index(c, loops)
            }
            ExprKind::Comma(list) => list.iter().all(|x| self.constant_index(x, loops)),
            ExprKind::Call(call) => {
                let pure = match call.target {
                    Target::Constructor => true,
                    Target::Builtin(id) => !crate::builtins::BuiltinId(id).template().is_texture(),
                    _ => false,
                };
                pure && call.args.iter().all(|a| self.constant_index(a, loops))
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
