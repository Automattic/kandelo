//! Expressions (GLSL ES 1.00.17 Chapter 5) and calls (§6.1, Chapter 8).
//!
//! Every expression gets a type, recorded in the tree. There are no
//! implicit conversions: operands, assignments, initializers, arguments
//! and returns must match exactly (§5.8, §5.9, §6.1). The checker walks
//! a [`Chain`] left to right, so an operator chain of any length costs no
//! stack (ruling E7).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::*;
use crate::builtins::{self, Lookup};
use crate::scope::{Entry, Storage};
use crate::source::SourceLoc;
use crate::symbol::Symbol;
use crate::types::{Base, Scalar, StructId, Type};
use crate::{Stage, Version};

/// The component sets of a swizzle (§5.5).
const SWIZZLE_SETS: [&[u8; 4]; 3] = [b"xyzw", b"rgba", b"stpq"];

/// A swizzle's components: their indices and whether one repeats.
fn swizzle(name: &str) -> Result<(Vec<u8>, bool), &'static str> {
    let bytes = name.as_bytes();
    let set = SWIZZLE_SETS
        .iter()
        .find(|s| bytes.first().is_some_and(|b| s.contains(b)))
        .ok_or("is not a swizzle")?;
    let mut out = Vec::new();
    for b in bytes {
        match set.iter().position(|c| c == b) {
            Some(i) => out.push(i as u8),
            None if SWIZZLE_SETS.iter().any(|s| s.contains(b)) => {
                return Err("mixes components of different sets: they must come from the same set");
            }
            None => return Err("is not a swizzle"),
        }
    }
    if out.len() > 4 {
        return Err("selects more than 4 components: a swizzle selects at most 4");
    }
    let repeats = (0..out.len()).any(|i| out[..i].contains(&out[i]));
    Ok((out, repeats))
}

fn op_text(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Multiply => "*",
        BinaryOp::Divide => "/",
        BinaryOp::Modulo => "%",
        BinaryOp::ShiftLeft => "<<",
        BinaryOp::ShiftRight => ">>",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitXor => "^",
        BinaryOp::BitOr => "|",
        BinaryOp::Add => "+",
        BinaryOp::Subtract => "-",
        BinaryOp::Less => "<",
        BinaryOp::Greater => ">",
        BinaryOp::LessEqual => "<=",
        BinaryOp::GreaterEqual => ">=",
        BinaryOp::Equal => "==",
        BinaryOp::NotEqual => "!=",
        BinaryOp::LogicalAnd => "&&",
        BinaryOp::LogicalXor => "^^",
        BinaryOp::LogicalOr => "||",
    }
}

fn assign_binary(op: AssignOp) -> Option<BinaryOp> {
    match op {
        AssignOp::Assign => None,
        AssignOp::Multiply => Some(BinaryOp::Multiply),
        AssignOp::Divide => Some(BinaryOp::Divide),
        AssignOp::Add => Some(BinaryOp::Add),
        AssignOp::Subtract => Some(BinaryOp::Subtract),
        AssignOp::Modulo => Some(BinaryOp::Modulo),
        AssignOp::ShiftLeft => Some(BinaryOp::ShiftLeft),
        AssignOp::ShiftRight => Some(BinaryOp::ShiftRight),
        AssignOp::BitAnd => Some(BinaryOp::BitAnd),
        AssignOp::BitXor => Some(BinaryOp::BitXor),
        AssignOp::BitOr => Some(BinaryOp::BitOr),
    }
}

impl Checker<'_> {
    /// Checks `e`, records its type in it and returns the type.
    pub(crate) fn expr(&mut self, e: &mut Expr) -> Type {
        let loc = e.loc;
        let ty = match &mut e.kind {
            ExprKind::Identifier(sym, var) => {
                let (ty, id) = self.variable(*sym, loc);
                *var = id;
                ty
            }
            ExprKind::IntConstant(_) => Type::INT,
            ExprKind::UintConstant(_) => Type::UINT,
            ExprKind::FloatConstant(_) => Type::FLOAT,
            ExprKind::BoolConstant(_) => Type::BOOL,
            ExprKind::Index(base, index, kind) => self.index(base, index, kind),
            ExprKind::Field(base, name) => {
                let name = *name;
                self.field(base, name)
            }
            ExprKind::Call(call) => self.call(call, loc),
            ExprKind::Unary(op, operand) => {
                let op = *op;
                self.unary(op, operand, loc)
            }
            ExprKind::Binary(chain) => self.chain(chain),
            ExprKind::Assign(op, lhs, rhs) => {
                let op = *op;
                self.assign(op, lhs, rhs, loc)
            }
            ExprKind::Conditional(c, a, b) => self.conditional(c, a, b),
            ExprKind::Length(base) => {
                // §5.9: `length()` is a method of arrays only, and its
                // value is a constant int (the size is always known).
                let ty = self.expr(base);
                if ty.is_error() {
                    Type::ERROR
                } else if ty.is_array() {
                    Type::INT
                } else {
                    let message = format!(
                        "length() is a method of arrays only, not of {} (§5.9)",
                        self.type_name(ty)
                    );
                    self.error(loc, message);
                    Type::ERROR
                }
            }
            ExprKind::Comma(list) => {
                let mut ty = Type::ERROR;
                let mut refused = false;
                for x in list {
                    ty = self.expr(x);
                    if !refused && self.types.contains_sampler(ty) {
                        // §4.1.7: a sampler is an operand only of
                        // indexing, field selection and parentheses.
                        self.error(
                            x.loc,
                            "a sampler, or a value holding one, cannot be an operand of ',' \
                             (§4.1.7)",
                        );
                        refused = true;
                    }
                }
                if refused { Type::ERROR } else { ty }
            }
        };
        e.ty = self.types.intern(ty);
        ty
    }

    /// The type an expression recorded.
    pub(crate) fn type_of(&self, e: &Expr) -> Type {
        self.types.get(e.ty)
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
            Some((Entry::Block(_), _)) => {
                let message = format!(
                    "{} is a uniform block name: its members are named through its instance \
                     name, or directly when it has none (§4.3.7)",
                    self.quote(sym)
                );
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

    // ---- Subscripts and fields (§5.2, §5.5–§5.7) -------------------------

    fn index(&mut self, base: &mut Expr, index: &mut Expr, kind: &mut IndexKind) -> Type {
        let base_ty = self.expr(base);
        let index_ty = self.expr(index);
        if base_ty.is_error() || index_ty.is_error() {
            return Type::ERROR;
        }
        let integer =
            index_ty == Type::INT || (self.version == Version::V300 && index_ty == Type::UINT);
        if !integer {
            let message = format!(
                "an index must be an integer expression, not {} (§5.2)",
                self.type_name(index_ty)
            );
            self.error(index.loc, message);
            return Type::ERROR;
        }
        let (element, len) = match (base_ty.array, base_ty.base) {
            (Some(n), _) => (base_ty.element(), n),
            (None, Base::Vector(..) | Base::Matrix(..)) => {
                base_ty.indexed().expect("a vector or matrix")
            }
            _ => {
                let message = format!(
                    "{} cannot be indexed: only arrays, vectors and matrices can (§5.2)",
                    self.type_name(base_ty)
                );
                self.error(base.loc, message);
                return Type::ERROR;
            }
        };
        // A constant index must be in range (§4.1.9, §5.5, §5.6).
        let value = self.constant(index);
        if value.is_none() {
            *kind = IndexKind::Dynamic;
            self.dynamic_index(base, index);
        }
        if let Some([v]) = value.as_deref() {
            if let Some(i) = v.as_integer() {
                // A uint index too large for an int is out of range of
                // any array, so it keeps -1.
                *kind = IndexKind::Constant(i32::try_from(i).unwrap_or(-1));
                if i < 0 || i >= i64::from(len) {
                    let message = format!(
                        "index {i} is out of range for {} (§4.1.9, §5.5, §5.6)",
                        self.type_name(base_ty)
                    );
                    self.error(index.loc, message);
                    return Type::ERROR;
                }
            }
        }
        element
    }

    fn field(&mut self, base: &mut Expr, name: Name) -> Type {
        let base_ty = self.expr(base);
        if base_ty.is_error() {
            return Type::ERROR;
        }
        let text = &self.symbols[name.sym];
        match (base_ty.array, base_ty.base) {
            (None, Base::Struct(id)) => match self.types.field(id, name.sym) {
                Some((_, _, f)) => f.ty,
                None => {
                    let message = format!(
                        "{} has no field {} (§5.7)",
                        self.type_name(base_ty),
                        self.quote(name.sym)
                    );
                    self.error(name.loc, message);
                    Type::ERROR
                }
            },
            (None, Base::Vector(s, n)) => match swizzle(text) {
                Ok((components, _)) => {
                    if let Some(c) = components.iter().find(|&&c| c >= n) {
                        let message = format!(
                            "swizzle {} selects component {} beyond the {} components of {} \
                             (§5.5)",
                            self.quote(name.sym),
                            c + 1,
                            n,
                            self.type_name(base_ty)
                        );
                        self.error(name.loc, message);
                        return Type::ERROR;
                    }
                    Type::vector(s, components.len() as u8)
                }
                Err(why) => {
                    let message = format!("swizzle {} {why} (§5.5)", self.quote(name.sym));
                    self.error(name.loc, message);
                    Type::ERROR
                }
            },
            (None, Base::Scalar(_)) => {
                let message = format!(
                    "a scalar has no components: {} cannot be selected from {} (§5.5)",
                    self.quote(name.sym),
                    self.type_name(base_ty)
                );
                self.error(name.loc, message);
                Type::ERROR
            }
            _ => {
                let message = format!(
                    "{} has no field or swizzle {} (§5.5–§5.7)",
                    self.type_name(base_ty),
                    self.quote(name.sym)
                );
                self.error(name.loc, message);
                Type::ERROR
            }
        }
    }

    // ---- Operators (§5.9) -----------------------------------------------

    fn unary(&mut self, op: UnaryOp, operand: &mut Expr, loc: SourceLoc) -> Type {
        let ty = self.expr(operand);
        if ty.is_error() {
            return Type::ERROR;
        }
        match op {
            UnaryOp::BitNot => {
                if ty.is_integer() && !ty.is_matrix() {
                    return ty;
                }
                let message = format!(
                    "'~' operates only on int and uint scalars and vectors, not {} (§5.9)",
                    self.type_name(ty)
                );
                self.error(loc, message);
                Type::ERROR
            }
            UnaryOp::Not => {
                if ty == Type::BOOL {
                    return Type::BOOL;
                }
                let message = format!(
                    "'!' operates only on a scalar boolean, not {} (§5.9)",
                    self.type_name(ty)
                );
                self.error(loc, message);
                Type::ERROR
            }
            _ => {
                if !ty.is_numeric() {
                    let message = format!(
                        "an arithmetic unary operator requires a numeric operand, not {} (§5.9)",
                        self.type_name(ty)
                    );
                    self.error(loc, message);
                    return Type::ERROR;
                }
                if matches!(op, UnaryOp::Plus | UnaryOp::Minus) {
                    return ty;
                }
                match self.lvalue(operand) {
                    Ok(()) => ty,
                    Err(message) => {
                        let message = format!("increment or decrement: {message}");
                        self.error(operand.loc, message);
                        Type::ERROR
                    }
                }
            }
        }
    }

    /// A binary operator chain, applied left to right (ruling E7).
    fn chain(&mut self, chain: &mut Chain) -> Type {
        let mut acc = self.expr(&mut chain.first);
        for link in &mut chain.rest {
            let rhs = self.expr(&mut link.operand);
            acc = self.binary(link.op, acc, rhs, link.loc);
        }
        acc
    }

    /// The result type of `lhs op rhs`, or an error.
    pub(crate) fn binary(&mut self, op: BinaryOp, lhs: Type, rhs: Type, loc: SourceLoc) -> Type {
        if lhs.is_error() || rhs.is_error() {
            return Type::ERROR;
        }
        let mismatch = |c: &mut Self, rule: &str| {
            let message = format!(
                "operator '{}' is not defined for {} and {} ({rule})",
                op_text(op),
                c.type_name(lhs),
                c.type_name(rhs)
            );
            c.error(loc, message);
            Type::ERROR
        };
        match op {
            BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide => {
                if !lhs.is_numeric() || !rhs.is_numeric() {
                    return mismatch(self, "it operates on int and float types, §5.9");
                }
                let (ls, rs) = (lhs.scalar_type(), rhs.scalar_type());
                if op == BinaryOp::Multiply && ls == rs {
                    // §5.10: a vector times a matrix is a row vector
                    // times it, a matrix times a vector multiplies the
                    // column vector, and matrices multiply linearly.
                    let product = match (lhs.base, rhs.base) {
                        (Base::Vector(_, n), Base::Matrix(c, r)) => {
                            Some((n == r).then(|| Type::vector(Scalar::Float, c)))
                        }
                        (Base::Matrix(c, r), Base::Vector(_, n)) => {
                            Some((n == c).then(|| Type::vector(Scalar::Float, r)))
                        }
                        (Base::Matrix(c, r), Base::Matrix(k, inner)) => {
                            Some((c == inner).then(|| Type::matrix_of(k, r)))
                        }
                        _ => None,
                    };
                    if let Some(product) = product {
                        return match product {
                            Some(t) => t,
                            None => mismatch(self, "no implicit conversions, §5.9"),
                        };
                    }
                }
                if lhs == rhs {
                    return lhs;
                }
                if ls == rs {
                    if lhs.is_scalar() {
                        return rhs;
                    }
                    if rhs.is_scalar() {
                        return lhs;
                    }
                }
                mismatch(self, "no implicit conversions, §5.9")
            }
            BinaryOp::Modulo | BinaryOp::BitAnd | BinaryOp::BitXor | BinaryOp::BitOr => {
                if !lhs.is_integer() || !rhs.is_integer() {
                    return mismatch(
                        self,
                        "it operates on int and uint scalars and vectors, §5.9",
                    );
                }
                if lhs == rhs {
                    return lhs;
                }
                if lhs.scalar_type() == rhs.scalar_type() {
                    if lhs.is_scalar() {
                        return rhs;
                    }
                    if rhs.is_scalar() {
                        return lhs;
                    }
                }
                mismatch(self, "no implicit conversions, §5.9")
            }
            BinaryOp::ShiftLeft | BinaryOp::ShiftRight => {
                // §5.9: the operands may differ in signedness; a vector
                // shifts by a scalar or by a vector of its size, and the
                // result has the left operand's type.
                if !lhs.is_integer() || !rhs.is_integer() {
                    return mismatch(
                        self,
                        "it operates on int and uint scalars and vectors, §5.9",
                    );
                }
                let fits = match (lhs.base, rhs.base) {
                    (_, Base::Scalar(_)) => true,
                    (Base::Vector(_, n), Base::Vector(_, m)) => n == m,
                    _ => false,
                };
                if fits {
                    return lhs;
                }
                mismatch(
                    self,
                    "a scalar shifts only by a scalar, and a vector by a scalar or a vector of \
                     its size, §5.9",
                )
            }
            BinaryOp::Less | BinaryOp::Greater | BinaryOp::LessEqual | BinaryOp::GreaterEqual => {
                let scalar = |t: Type| t == Type::INT || t == Type::UINT || t == Type::FLOAT;
                if scalar(lhs) && scalar(rhs) {
                    if lhs == rhs {
                        return Type::BOOL;
                    }
                    return mismatch(self, "no implicit conversions, §5.9");
                }
                mismatch(
                    self,
                    "relational operators operate only on scalar int and float operands, §5.9",
                )
            }
            BinaryOp::Equal | BinaryOp::NotEqual => {
                if lhs == Type::VOID || rhs == Type::VOID {
                    return mismatch(self, "it is not defined for void, §5.9");
                }
                // GLSL ES 3.00 compares arrays and structures holding
                // them (§5.7); 1.00 does not.
                if self.version == Version::V100
                    && (self.types.contains_array(lhs) || self.types.contains_array(rhs))
                {
                    return mismatch(self, "it is not defined for arrays, §5.9");
                }
                if self.types.contains_sampler(lhs) || self.types.contains_sampler(rhs) {
                    return mismatch(self, "it is not defined for sampler types, §5.9");
                }
                if lhs != rhs {
                    return mismatch(self, "no implicit conversions, §5.9");
                }
                Type::BOOL
            }
            BinaryOp::LogicalAnd | BinaryOp::LogicalOr | BinaryOp::LogicalXor => {
                if lhs == Type::BOOL && rhs == Type::BOOL {
                    return Type::BOOL;
                }
                mismatch(self, "logical operators take scalar boolean operands, §5.9")
            }
        }
    }

    fn conditional(&mut self, c: &mut Expr, a: &mut Expr, b: &mut Expr) -> Type {
        let cty = self.expr(c);
        let aty = self.expr(a);
        let bty = self.expr(b);
        if !cty.is_error() && cty != Type::BOOL {
            let message = format!(
                "the condition of '?:' must be a scalar boolean, not {} (§5.9)",
                self.type_name(cty)
            );
            self.error(c.loc, message);
            return Type::ERROR;
        }
        if aty.is_error() || bty.is_error() {
            return Type::ERROR;
        }
        if aty != bty {
            let message = format!(
                "the branches of '?:' have types {} and {} (no implicit conversions, §5.9)",
                self.type_name(aty),
                self.type_name(bty)
            );
            self.error(b.loc, message);
            return Type::ERROR;
        }
        if aty.is_array() && self.version == Version::V100 {
            self.error(a.loc, "the branches of '?:' cannot be arrays (§5.9)");
            return Type::ERROR;
        }
        if self.types.contains_sampler(aty) {
            // §4.1.7: a sampler is an operand only of indexing, field
            // selection and parentheses, and a value holding one exists
            // only as a uniform or a parameter.
            self.error(
                a.loc,
                "the branches of '?:' cannot be samplers or hold one (§4.1.7)",
            );
            return Type::ERROR;
        }
        aty
    }

    // ---- Assignment and l-values (§5.8) ---------------------------------

    fn assign(&mut self, op: AssignOp, lhs: &mut Expr, rhs: &mut Expr, loc: SourceLoc) -> Type {
        let lty = self.expr(lhs);
        let rty = self.expr(rhs);
        if lty.is_error() {
            return Type::ERROR;
        }
        let root = match self.lvalue_check(lhs) {
            Ok(root) => root,
            Err(message) => {
                self.error(lhs.loc, format!("cannot assign: {message}"));
                return Type::ERROR;
            }
        };
        // GLSL ES 3.00 assigns arrays and structures holding them
        // (§5.8); 1.00 does not.
        if self.version == Version::V100 && self.types.contains_array(lty) {
            let message = if lty.is_array() {
                "an array cannot be assigned (§5.8)"
            } else {
                "a structure containing an array cannot be assigned (§5.8)"
            };
            self.error(lhs.loc, message);
            return Type::ERROR;
        }
        if rty.is_error() {
            return Type::ERROR;
        }
        let result = match assign_binary(op) {
            None => rty,
            Some(bin) => self.binary(bin, lty, rty, loc),
        };
        if result.is_error() {
            return Type::ERROR;
        }
        if result != lty {
            let message = format!(
                "cannot assign a value of type {} to {} (no implicit conversions, §5.8)",
                self.type_name(result),
                self.type_name(lty)
            );
            self.error(rhs.loc, message);
            return Type::ERROR;
        }
        // A static assignment only once the assignment is valid (§7.2).
        if let Some(id) = root {
            self.mark_written(id, lhs.loc);
        }
        lty
    }

    /// Whether `e` can be written (§5.8), and if so marks the variable it
    /// writes statically assigned (and a loop index modified). `Err` says
    /// why not, and then nothing is marked.
    pub(crate) fn lvalue(&mut self, e: &Expr) -> Result<(), String> {
        if let Some(id) = self.lvalue_check(e)? {
            self.mark_written(id, e.loc);
        }
        Ok(())
    }

    /// Whether `e` can be written (§5.8): the variable it writes (`None`
    /// for a name that did not resolve), or why not.
    fn lvalue_check(&self, e: &Expr) -> Result<Option<VarId>, String> {
        let root = self.lvalue_root(e)?;
        // §4.1.7: a sampler is not an l-value, nor is a value holding
        // one; the other fields of a structure parameter holding one are.
        let ty = self.type_of(e);
        if self.types.contains_sampler(ty) {
            let name = self.type_name(ty);
            return Err(if ty.is_sampler() {
                format!("a value of type {name} is a sampler, which is not an l-value (§4.1.7)")
            } else {
                format!("{name} contains a sampler, so it is not an l-value (§4.1.7)")
            });
        }
        Ok(root)
    }

    /// Marks variable `id` statically assigned at `loc`, and a loop index
    /// modified.
    fn mark_written(&mut self, id: VarId, loc: SourceLoc) {
        if let Some(l) = self.loop_indices.iter_mut().find(|l| l.var == id) {
            l.modified = true;
        }
        let v = &mut self.vars[id.0 as usize];
        if v.builtin && !v.written {
            self.builtin_writes.push((id, loc));
        }
        v.written = true;
    }

    /// The variable an l-value expression writes (`None` for one whose
    /// name did not resolve), if `e` is an l-value of a writable variable.
    fn lvalue_root(&self, e: &Expr) -> Result<Option<VarId>, String> {
        let mut e = e;
        loop {
            match &e.kind {
                ExprKind::Identifier(sym, id) => {
                    if *id == VarId::NONE {
                        return Ok(None);
                    }
                    let v = &self.vars[id.0 as usize];
                    if v.read_only {
                        let what = match v.storage {
                            Storage::Const => "a const variable",
                            Storage::Attribute => "an attribute",
                            Storage::Uniform => "a uniform",
                            Storage::Varying => "a varying in the fragment shader",
                            _ => "a read-only built-in variable",
                        };
                        return Err(format!(
                            "{} is read-only: it is {what} (§4.3, §7)",
                            self.quote(*sym)
                        ));
                    }
                    return Ok(Some(*id));
                }
                ExprKind::Index(base, _, _) => e = base,
                ExprKind::Field(base, name) => {
                    if self.type_of(base).is_vector() {
                        if let Ok((_, true)) = swizzle(&self.symbols[name.sym]) {
                            return Err(format!(
                                "swizzle {} repeats a component, so it is not an l-value (§5.5)",
                                self.quote(name.sym)
                            ));
                        }
                    }
                    e = base;
                }
                _ => return Err(String::from("the expression is not an l-value (§5.8)")),
            }
        }
    }

    // ---- Calls and constructors (§5.4, §6.1, Chapter 8) ------------------

    fn call(&mut self, call: &mut Call, loc: SourceLoc) -> Type {
        let mut args = Vec::with_capacity(call.args.len());
        for a in &mut call.args {
            args.push(self.expr(a));
        }
        if call.array_size.is_some() {
            return self.array_constructor(call, &args, loc);
        }
        match call.callee {
            Callee::Constructor(b) => {
                call.target = Target::Constructor;
                self.constructor(Type::basic(b), &call.args, &args, loc)
            }
            Callee::Name(name) => {
                if args.iter().any(|t| t.is_error()) {
                    return Type::ERROR;
                }
                match self.scopes.lookup(name.sym) {
                    Some((Entry::Variable(_), _)) => {
                        let message = format!(
                            "{} is a variable, not a function: it hides any function of \
                             that name (§4.2.6)",
                            self.quote(name.sym)
                        );
                        self.error(name.loc, message);
                        Type::ERROR
                    }
                    Some((Entry::Struct(id), _)) => {
                        call.target = Target::Constructor;
                        self.struct_constructor(id, &call.args, &args, name)
                    }
                    Some((Entry::Functions | Entry::Block(_), _)) | None => {
                        self.function_call(call, &args, name)
                    }
                }
            }
        }
    }

    fn function_call(&mut self, call: &mut Call, args: &[Type], name: Name) -> Type {
        // User overloads first, then the built-ins of the outer scope,
        // which a user function overloads rather than hides (issue 10.10).
        let user = self
            .func_names
            .get(&name.sym)
            .and_then(|fs| fs.get(args).copied());
        if let Some(index) = user {
            call.target = Target::Function(index);
            if let Some(caller) = self.current_fn {
                self.funcs[caller as usize].calls.push(index);
            }
            let params = self.funcs[index as usize].params.clone();
            for (param, arg) in params.iter().zip(&call.args) {
                if param.direction != ParameterDirection::In {
                    if let Err(message) = self.lvalue(arg) {
                        let message = format!(
                            "an out or inout argument must be an l-value: {message} (§6.1.1)"
                        );
                        self.error(arg.loc, message);
                    }
                }
            }
            return self.funcs[index as usize].ret;
        }
        let text = &self.symbols[name.sym];
        match builtins::resolve_with(
            self.version,
            self.stage,
            self.derivatives.is_some(),
            text,
            args,
        ) {
            Lookup::Found(id) => {
                call.target = Target::Builtin(id.0);
                self.builtins_used.insert(id.0);
                self.builtin_arguments(id, call);
                if id.template().derivatives && self.derivatives == Some(true) {
                    let message = format!(
                        "{} is a function of {} (#extension {} : warn)",
                        self.quote(name.sym),
                        crate::pp::STANDARD_DERIVATIVES,
                        crate::pp::STANDARD_DERIVATIVES
                    );
                    self.diags.warning(name.loc, message);
                }
                id.ret()
            }
            Lookup::WrongStage(_, stage) => {
                let only = match stage {
                    Stage::Vertex => "vertex",
                    Stage::Fragment => "fragment",
                };
                let message = format!(
                    "this form of {} is available only in the {only} language (§8.7)",
                    self.quote(name.sym)
                );
                self.error(name.loc, message);
                Type::ERROR
            }
            Lookup::NoMatch => self.no_overload(name, args),
            Lookup::NoName if self.func_names.contains_key(&name.sym) => {
                self.no_overload(name, args)
            }
            Lookup::NoName => {
                let message = format!(
                    "no function named {} is declared (a function must be declared before \
                     it is called, §6.1)",
                    self.quote(name.sym)
                );
                self.error(name.loc, message);
                Type::ERROR
            }
        }
    }

    /// The rules a built-in's arguments follow beyond their types: an
    /// `out` argument is an l-value (§6.1.1), and a texel offset is a
    /// constant expression in the range `gl_MinProgramTexelOffset` to
    /// `gl_MaxProgramTexelOffset` (§8.8).
    fn builtin_arguments(&mut self, id: builtins::BuiltinId, call: &Call) {
        let t = id.template();
        for (i, arg) in call.args.iter().enumerate() {
            if t.is_out(i) {
                if let Err(message) = self.lvalue(arg) {
                    let message = format!("an out argument must be an l-value: {message} (§6.1.1)");
                    self.error(arg.loc, message);
                }
            }
        }
        let Some(i) = t.offset else {
            return;
        };
        let arg = &call.args[usize::from(i)];
        let Some(values) = self.constant(arg) else {
            let message = format!(
                "the offset argument of {} must be a constant expression (§8.8)",
                t.name
            );
            self.error(arg.loc, message);
            return;
        };
        let (min, max) = (
            crate::check::MIN_PROGRAM_TEXEL_OFFSET,
            crate::check::MAX_PROGRAM_TEXEL_OFFSET,
        );
        if values
            .iter()
            .any(|v| v.as_int().is_none_or(|o| o < min || o > max))
        {
            let message = format!(
                "a texel offset of {} is out of range: each component must be in \
                 {min}..={max} (gl_MinProgramTexelOffset, gl_MaxProgramTexelOffset, §8.8)",
                t.name
            );
            self.error(arg.loc, message);
        }
    }

    fn no_overload(&mut self, name: Name, args: &[Type]) -> Type {
        let list: Vec<String> = args
            .iter()
            .map(|t| self.types.name(*t, self.symbols))
            .collect();
        let message = format!(
            "no overload of {} takes ({}) (§6.1: arguments match exactly)",
            self.quote(name.sym),
            list.join(", ")
        );
        self.error(name.loc, message);
        Type::ERROR
    }

    /// Whether a user declaration of `name` with these parameter types
    /// redeclares or redefines a built-in function, which GLSL ES 1.00's
    /// §4.2.6, §8 and issue 10.10 forbid (overloading one is allowed), or,
    /// in GLSL ES 3.00, declares any function of a built-in's name: "a
    /// shader cannot redefine or overload built-in functions" (§6.1).
    pub(crate) fn redeclares_builtin(&mut self, name: Name, params: &[Type]) -> bool {
        let text = &self.symbols[name.sym];
        if self.version == Version::V300
            && builtins::is_builtin_name(self.version, self.stage, text)
        {
            let message = format!(
                "{} is a built-in function: a shader cannot redefine or overload built-in \
                 functions (§6.1)",
                self.quote(name.sym)
            );
            self.error(name.loc, message);
            return true;
        }
        let clash = match builtins::resolve_with(
            self.version,
            self.stage,
            self.derivatives.is_some(),
            text,
            params,
        ) {
            Lookup::Found(_) => true,
            Lookup::WrongStage(..) | Lookup::NoMatch | Lookup::NoName => false,
        };
        if clash {
            let message = format!(
                "{} redeclares a built-in function: built-in functions can be overloaded \
                 but not redeclared or redefined (§4.2.6, §8)",
                self.quote(name.sym)
            );
            self.error(name.loc, message);
        }
        clash
    }

    /// GLSL ES 3.00's array constructor `T[n](...)` or `T[](...)`
    /// (§5.4.4): one argument of type `T` per element, as many as `n`
    /// says or, without it, as there are.
    fn array_constructor(&mut self, call: &mut Call, args: &[Type], loc: SourceLoc) -> Type {
        call.target = Target::Constructor;
        let element = match call.callee {
            Callee::Constructor(b) => Type::basic(b),
            Callee::Name(name) => match self.scopes.lookup(name.sym) {
                Some((Entry::Struct(id), _)) => Type::of(Base::Struct(id)),
                _ => {
                    let message = format!("{} is not a type", self.quote(name.sym));
                    self.error(name.loc, message);
                    return Type::ERROR;
                }
            },
        };
        let size = match call.array_size.as_mut() {
            Some(ArraySize::Sized(e)) => Some(self.array_size(e)),
            _ => None,
        };
        if args.iter().any(|t| t.is_error()) {
            return Type::ERROR;
        }
        let n = size.unwrap_or(args.len() as u32);
        if args.is_empty() || args.len() as u32 != n {
            let message = format!(
                "the constructor of {} takes {n} arguments, one per element, not {} (§5.4.4)",
                self.type_name(element.array_of(n)),
                args.len()
            );
            self.error(loc, message);
            return Type::ERROR;
        }
        for (e, t) in call.args.iter().zip(args) {
            if self.types.contains_sampler(*t) {
                self.error(e.loc, "a sampler cannot be a constructor argument (§4.1.7)");
                return Type::ERROR;
            }
            if *t != element {
                let message = format!(
                    "an element of {} cannot be initialized with {} (no implicit conversions, \
                     §5.4.4)",
                    self.type_name(element.array_of(n)),
                    self.type_name(*t)
                );
                self.error(e.loc, message);
                return Type::ERROR;
            }
        }
        element.array_of(n)
    }

    /// A constructor argument's fitness, common to every constructor
    /// (§5.4): no samplers, and in GLSL ES 1.00 no arrays or structures
    /// containing arrays.
    fn constructor_argument(&mut self, arg: &Expr, ty: Type) -> bool {
        if self.version == Version::V100 && self.types.contains_array(ty) {
            self.error(
                arg.loc,
                "an array, or a structure containing one, cannot be a constructor argument \
                 (§5.4)",
            );
            return false;
        }
        if self.types.contains_sampler(ty) {
            self.error(
                arg.loc,
                "a sampler cannot be a constructor argument (§4.1.7)",
            );
            return false;
        }
        true
    }

    /// A basic type's constructor (§5.4.1, §5.4.2).
    fn constructor(&mut self, ty: Type, exprs: &[Expr], args: &[Type], loc: SourceLoc) -> Type {
        if args.iter().any(|t| t.is_error()) {
            return Type::ERROR;
        }
        let name = self.type_name(ty);
        if args.is_empty() {
            self.error(
                loc,
                format!("the {name} constructor needs at least one argument (§5.4)"),
            );
            return Type::ERROR;
        }
        for (e, t) in exprs.iter().zip(args) {
            if !self.constructor_argument(e, *t) {
                return Type::ERROR;
            }
            if t.components().is_none() {
                if t.is_array() {
                    let message = format!(
                        "the {name} constructor takes scalars, vectors and matrices, not the \
                         array {} (§5.4)",
                        self.type_name(*t)
                    );
                    self.error(e.loc, message);
                    return Type::ERROR;
                }
                let message = format!(
                    "the {name} constructor takes scalars, vectors and matrices, not {} (§5.4)",
                    self.type_name(*t)
                );
                self.error(e.loc, message);
                return Type::ERROR;
            }
        }
        let needed = ty.components().unwrap_or(1);
        if args.len() == 1 && (args[0].is_scalar() || (ty.is_matrix() && args[0].is_matrix())) {
            // One scalar fills a vector or a matrix's diagonal; a matrix
            // initializes from a matrix (§5.4.2).
            return ty;
        }
        if ty.is_matrix() && args.iter().any(|t| t.is_matrix()) {
            self.error(
                loc,
                "a matrix argument to a matrix constructor must be its only argument (§5.4.2)",
            );
            return Type::ERROR;
        }
        let mut have = 0;
        for (e, t) in exprs.iter().zip(args) {
            if have >= needed {
                self.error(
                    e.loc,
                    format!(
                        "the {name} constructor has an unused argument: every argument must \
                         contribute a component (§5.4)"
                    ),
                );
                return Type::ERROR;
            }
            have += t.components().unwrap_or(1);
        }
        if have < needed && !ty.is_scalar() {
            self.error(
                loc,
                format!(
                    "the {name} constructor has not enough components: {have} of {needed} \
                     (§5.4.2)"
                ),
            );
            return Type::ERROR;
        }
        ty
    }

    /// A structure's constructor (§5.4.3): each field's type, in order.
    fn struct_constructor(
        &mut self,
        id: StructId,
        exprs: &[Expr],
        args: &[Type],
        name: Name,
    ) -> Type {
        let ty = Type::of(Base::Struct(id));
        let fields: Vec<Type> = self
            .types
            .get_struct(id)
            .fields
            .iter()
            .map(|f| f.ty)
            .collect();
        if args.len() != fields.len() {
            let message = format!(
                "the constructor of {} takes {} arguments, {} given (§5.4.3)",
                self.type_name(ty),
                fields.len(),
                args.len()
            );
            self.error(name.loc, message);
            return Type::ERROR;
        }
        for (i, ((e, t), f)) in exprs.iter().zip(args).zip(&fields).enumerate() {
            if !self.constructor_argument(e, *t) {
                return Type::ERROR;
            }
            if t != f {
                let field = self.types.get_struct(id).fields[i].name;
                let message = format!(
                    "argument {} of the constructor of {} has type {}, but field {} is {} \
                     (§5.4.3)",
                    i + 1,
                    self.type_name(ty),
                    self.type_name(*t),
                    self.quote(field),
                    self.type_name(*f)
                );
                self.error(e.loc, message);
                return Type::ERROR;
            }
        }
        ty
    }

    /// A condition: a scalar boolean (§6.2, §6.3).
    pub(crate) fn condition_expr(&mut self, e: &mut Expr, what: &str) {
        let ty = self.expr(e);
        if !ty.is_error() && ty != Type::BOOL {
            let message = format!(
                "the condition of {what} must be a boolean, not {} (§6.2, §6.3)",
                self.type_name(ty)
            );
            self.error(e.loc, message);
        }
    }
}

use crate::check::Checker;
