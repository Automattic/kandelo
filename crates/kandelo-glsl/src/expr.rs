//! Expressions (GLSL ES 1.00.17 Chapter 5): resolution of names.
//!
//! Typing of operators, constructors, swizzles and calls is not checked
//! yet; such an expression has the error type, which matches anything.

use alloc::format;
use alloc::vec::Vec;

use crate::ast::*;
use crate::check::Checker;
use crate::fold::Value;
use crate::scope::Entry;
use crate::source::SourceLoc;
use crate::symbol::Symbol;
use crate::types::Type;

impl Checker<'_> {
    /// Checks `e`, records its type in it and returns the type.
    pub(crate) fn expr(&mut self, e: &mut Expr) -> Type {
        let ty = match &mut e.kind {
            ExprKind::Identifier(sym, var) => {
                let (ty, id) = self.variable(*sym, e.loc);
                *var = id;
                ty
            }
            ExprKind::IntConstant(_) => Type::INT,
            ExprKind::FloatConstant(_) => Type::FLOAT,
            ExprKind::BoolConstant(_) => Type::BOOL,
            ExprKind::Index(a, b) | ExprKind::Assign(_, a, b) => {
                self.expr(a);
                self.expr(b);
                Type::ERROR
            }
            ExprKind::Field(a, _) | ExprKind::Unary(_, a) => {
                self.expr(a);
                Type::ERROR
            }
            ExprKind::Call(c) => {
                for a in &mut c.args {
                    self.expr(a);
                }
                Type::ERROR
            }
            ExprKind::Binary(chain) => {
                self.expr(&mut chain.first);
                for l in &mut chain.rest {
                    self.expr(&mut l.operand);
                }
                Type::ERROR
            }
            ExprKind::Conditional(a, b, c) => {
                self.expr(a);
                self.expr(b);
                self.expr(c);
                Type::ERROR
            }
            ExprKind::Comma(list) => {
                for x in list {
                    self.expr(x);
                }
                Type::ERROR
            }
        };
        e.ty = self.types.intern(ty);
        ty
    }

    /// The variable a name in an expression denotes (§4.2): its type and
    /// index, after marking it statically used.
    fn variable(&mut self, sym: Symbol, loc: SourceLoc) -> (Type, VarId) {
        match self.scopes.lookup(sym) {
            Some((Entry::Variable(id), _)) => {
                let v = &mut self.vars[id.0 as usize];
                v.used = true;
                (v.ty, id)
            }
            Some((Entry::Struct(_), _)) => {
                let message = format!("{} is a type, not a variable", self.quote(sym));
                self.error(loc, message);
                (Type::ERROR, VarId::NONE)
            }
            Some((Entry::Functions, _)) => {
                let message = format!("{} is a function, not a variable", self.quote(sym));
                self.error(loc, message);
                (Type::ERROR, VarId::NONE)
            }
            None => {
                let message = format!("undeclared identifier {}", self.quote(sym));
                self.error(loc, message);
                (Type::ERROR, VarId::NONE)
            }
        }
    }

    /// The value of a constant expression (§5.10), or `None`. Only
    /// literals and const variables are folded so far.
    pub(crate) fn constant(&mut self, e: &Expr) -> Option<Vec<Value>> {
        match &e.kind {
            ExprKind::IntConstant(v) => Some(Vec::from([Value::Int(*v as i32)])),
            ExprKind::FloatConstant(v) => Some(Vec::from([Value::Float(*v)])),
            ExprKind::BoolConstant(v) => Some(Vec::from([Value::Bool(*v)])),
            ExprKind::Identifier(_, id) if *id != VarId::NONE => {
                self.vars[id.0 as usize].value.clone()
            }
            _ => None,
        }
    }

    /// A condition: a scalar boolean (§6.2, §6.3).
    pub(crate) fn condition_expr(&mut self, e: &mut Expr, _what: &str) {
        self.expr(e);
    }

    /// Whether a user declaration of `name` with these parameter types
    /// redeclares or redefines a built-in function, which §4.2.6 and §8
    /// forbid. Built-ins are not modelled yet.
    pub(crate) fn redeclares_builtin(&mut self, _name: Name, _params: &[Type]) -> bool {
        false
    }

    pub(crate) fn loop_statement(&mut self, _s: &Stmt) {}

    pub(crate) fn jump(&mut self, _s: &Stmt) {}

    pub(crate) fn function_end(&mut self, _body: &Block) {}

    pub(crate) fn finish_rules(&mut self) {}
}
