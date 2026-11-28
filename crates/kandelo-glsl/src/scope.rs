//! The symbol table: variables, functions and the scope stack (GLSL ES
//! 1.00.17 §4.2).
//!
//! Scope 0 is the built-in scope, where the built-in variables,
//! constants, the `gl_DepthRangeParameters` structure and (implicitly)
//! the built-in functions live; scope 1 is the global scope (§4.2.5).
//! A function definition opens a scope for its parameters, and its body
//! shares it (`compound_statement_no_new_scope`, §4.2.2).
//!
//! Each scope is one name space (§4.2.6): a name is a variable, a
//! structure (and its constructor), or a set of function overloads.
//! Variable and structure declarations hide every declaration of the
//! same name in outer scopes. Functions are declared only at global
//! scope; a user function overloads the built-ins of its name rather
//! than hiding them (issue 10.10).
//!
//! Each scope also holds the default precision statements made in it
//! (§4.5.3), which follow the same scoping rules.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::ast::{ParameterDirection, Precision, VarId};
use crate::fold::Value;
use crate::source::SourceLoc;
use crate::symbol::Symbol;
use crate::types::{PrecisionClass, StructId, Type};

/// A variable's storage (§4.3), or what kind of built-in it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// An unqualified global or local variable.
    Temporary,
    /// `const` (a compile-time constant), or a `const in` parameter.
    Const,
    Attribute,
    Uniform,
    Varying,
    Parameter(ParameterDirection),
    /// A built-in special variable (§7.1, §7.2).
    Special,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Variable {
    pub name: Symbol,
    pub ty: Type,
    /// The declared precision, or the default in scope at the declaration
    /// (§4.5.3); `None` for types without precision.
    pub precision: Option<Precision>,
    pub storage: Storage,
    /// Assignments are refused (const, attributes, uniforms, fragment
    /// varyings, read-only built-ins, `const` parameters).
    pub read_only: bool,
    /// A `const` variable's value (§4.3.2), folded at its declaration.
    pub value: Option<Vec<Value>>,
    /// `invariant` (§4.6.1), declared or by `#pragma STDGL invariant(all)`.
    pub invariant: bool,
    pub global: bool,
    pub builtin: bool,
    /// The shader refers to the variable after preprocessing (static use,
    /// §4.3.4, §4.3.5).
    pub used: bool,
    /// The shader contains a statement that writes it (static assignment,
    /// §7.2).
    pub written: bool,
    pub loc: SourceLoc,
}

impl Variable {
    pub fn new(name: Symbol, ty: Type, storage: Storage, loc: SourceLoc) -> Self {
        Variable {
            name,
            ty,
            precision: None,
            storage,
            read_only: false,
            value: None,
            invariant: false,
            global: false,
            builtin: false,
            used: false,
            written: false,
            loc,
        }
    }
}

/// One parameter of a user function.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub ty: Type,
    pub precision: Option<Precision>,
    pub direction: ParameterDirection,
    pub is_const: bool,
    pub name: Option<Symbol>,
}

/// A user function: one signature, declared by a prototype, a definition
/// or both (§4.2.7, §6.1).
#[derive(Clone, Debug, PartialEq)]
pub struct Function {
    pub name: Symbol,
    pub params: Vec<Param>,
    pub ret: Type,
    pub ret_precision: Option<Precision>,
    pub defined: bool,
    /// A prototype has been seen.
    pub prototyped: bool,
    /// The user functions this one calls (the static call graph, §6.1).
    pub calls: Vec<u32>,
    pub loc: SourceLoc,
}

impl Function {
    /// Signatures match on parameter types only (§6.1).
    pub fn same_signature(&self, params: &[Type]) -> bool {
        self.params.len() == params.len() && self.params.iter().zip(params).all(|(p, t)| p.ty == *t)
    }
}

/// What a name denotes in one scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Variable(VarId),
    /// A structure type and its constructor.
    Struct(StructId),
    /// User function overloads (global scope only); the checker keeps
    /// them by name.
    Functions,
}

#[derive(Clone, Debug, Default)]
struct Scope {
    names: BTreeMap<Symbol, Entry>,
    precision: [Option<Precision>; 4],
}

/// The stack of open scopes.
#[derive(Clone, Debug)]
pub struct Scopes {
    stack: Vec<Scope>,
}

pub const BUILTIN_SCOPE: usize = 0;
pub const GLOBAL_SCOPE: usize = 1;

impl Default for Scopes {
    fn default() -> Self {
        Self::new()
    }
}

impl Scopes {
    /// The built-in and global scopes.
    pub fn new() -> Self {
        Scopes {
            stack: Vec::from([Scope::default(), Scope::default()]),
        }
    }

    /// The innermost scope's index: [`GLOBAL_SCOPE`] outside functions.
    pub fn depth(&self) -> usize {
        self.stack.len() - 1
    }

    pub fn push(&mut self) {
        self.stack.push(Scope::default());
    }

    pub fn pop(&mut self) {
        debug_assert!(self.stack.len() > GLOBAL_SCOPE + 1);
        self.stack.pop();
    }

    /// Declares `name` in the innermost scope. Returns what it already
    /// denoted there, if anything, and declares nothing then.
    pub fn declare(&mut self, name: Symbol, entry: Entry) -> Result<(), Entry> {
        self.declare_in(self.depth(), name, entry)
    }

    pub fn declare_in(&mut self, scope: usize, name: Symbol, entry: Entry) -> Result<(), Entry> {
        let names = &mut self.stack[scope].names;
        if let Some(old) = names.get(&name) {
            return Err(*old);
        }
        names.insert(name, entry);
        Ok(())
    }

    /// The innermost declaration of `name`, and the scope it is in.
    pub fn lookup(&self, name: Symbol) -> Option<(Entry, usize)> {
        self.stack
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, s)| s.names.get(&name).map(|e| (*e, i)))
    }

    /// What `name` denotes in the innermost scope itself.
    pub fn in_current(&self, name: Symbol) -> Option<Entry> {
        self.stack.last().and_then(|s| s.names.get(&name).copied())
    }

    /// The default precision in scope for `class` (§4.5.3).
    pub fn default_precision(&self, class: PrecisionClass) -> Option<Precision> {
        self.stack
            .iter()
            .rev()
            .find_map(|s| s.precision[class.index()])
    }

    pub fn set_default_precision(&mut self, class: PrecisionClass, p: Precision) {
        self.stack.last_mut().unwrap().precision[class.index()] = Some(p);
    }

    pub fn set_builtin_precision(&mut self, class: PrecisionClass, p: Precision) {
        self.stack[BUILTIN_SCOPE].precision[class.index()] = Some(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbol::Symbols;

    #[test]
    fn scopes_hide_and_end() {
        let mut symbols = Symbols::new();
        let x = symbols.intern("x");
        let mut s = Scopes::new();
        assert_eq!(s.depth(), GLOBAL_SCOPE);
        s.declare(x, Entry::Variable(VarId(0))).unwrap();
        assert_eq!(
            s.declare(x, Entry::Functions),
            Err(Entry::Variable(VarId(0)))
        );
        s.push();
        assert_eq!(s.lookup(x), Some((Entry::Variable(VarId(0)), GLOBAL_SCOPE)));
        s.declare(x, Entry::Variable(VarId(1))).unwrap();
        assert_eq!(s.lookup(x), Some((Entry::Variable(VarId(1)), 2)));
        s.set_default_precision(PrecisionClass::Float, Precision::Low);
        assert_eq!(
            s.default_precision(PrecisionClass::Float),
            Some(Precision::Low)
        );
        s.pop();
        assert_eq!(s.lookup(x), Some((Entry::Variable(VarId(0)), GLOBAL_SCOPE)));
        assert_eq!(s.default_precision(PrecisionClass::Float), None);
        s.set_builtin_precision(PrecisionClass::Int, Precision::Medium);
        assert_eq!(
            s.default_precision(PrecisionClass::Int),
            Some(Precision::Medium)
        );
    }
}
