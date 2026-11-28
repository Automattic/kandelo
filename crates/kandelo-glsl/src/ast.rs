//! The abstract syntax tree of a GLSL ES 1.00 translation unit, as the
//! grammar of GLSL ES 1.00.17 Chapter 9 derives it.
//!
//! The tree is syntax only. Names are [`Symbol`]s into the unit's
//! [`Symbols`]; whether a name denotes a type, a variable or a function,
//! and every other rule of Chapters 4–8, is the semantic phase's to
//! decide. In particular the parser does not track which identifiers name
//! structures (the grammar's TYPE_NAME): an identifier followed by an
//! identifier starts a declaration ([`TypeKind::Named`]), and a call
//! whose callee is an identifier ([`Callee::Name`]) may be a function call
//! or a structure constructor.
//!
//! Every node keeps the position of its first token for diagnostics.
//! Nesting is bounded ([`crate::parse::MAX_NESTING`]), so recursive walks
//! and the recursive drop of the boxes cannot exhaust the stack.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::Stage;
use crate::source::SourceLoc;
use crate::symbol::{Symbol, Symbols};

/// A parsed shader.
#[derive(Clone, Debug)]
pub struct TranslationUnit {
    pub stage: Stage,
    pub decls: Vec<ExternalDeclaration>,
    /// The spellings the tree's [`Symbol`]s refer to.
    pub symbols: Symbols,
}

/// An identifier where it is declared or selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Name {
    pub sym: Symbol,
    pub loc: SourceLoc,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExternalDeclaration {
    Function(FunctionDefinition),
    Declaration(Declaration),
}

#[derive(Clone, Debug, PartialEq)]
pub struct FunctionDefinition {
    pub prototype: FunctionPrototype,
    /// `compound_statement_no_new_scope`: the parameters' scope.
    pub body: Block,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    pub kind: DeclarationKind,
    pub loc: SourceLoc,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeclarationKind {
    /// `function_prototype ;`
    Prototype(FunctionPrototype),
    /// `init_declarator_list ;`
    Variables(VariableDeclaration),
    /// `precision precision_qualifier type_specifier_no_prec ;`
    Precision {
        precision: Precision,
        ty: TypeKind,
        ty_loc: SourceLoc,
    },
}

/// `init_declarator_list`.
#[derive(Clone, Debug, PartialEq)]
pub struct VariableDeclaration {
    pub head: DeclarationHead,
    /// May be empty after a type (`float;`, `struct S { ... };`). After
    /// [`DeclarationHead::Invariant`] the first is a bare name; the grammar
    /// allows anything after it, which the semantic phase refuses.
    pub declarators: Vec<Declarator>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeclarationHead {
    /// `fully_specified_type`, followed by the declarators.
    Type(FullySpecifiedType),
    /// `invariant IDENTIFIER`: redeclares an existing varying or output
    /// as invariant (§4.6.1).
    Invariant(SourceLoc),
}

/// One `IDENTIFIER [ '[' constant_expression ']' ] [ = initializer ]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Declarator {
    pub name: Name,
    pub array_size: Option<Box<Expr>>,
    pub initializer: Option<Box<Expr>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FullySpecifiedType {
    pub qualifier: Option<Qualifier>,
    pub ty: TypeSpecifier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Qualifier {
    pub kind: StorageQualifier,
    pub loc: SourceLoc,
}

/// `type_qualifier`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageQualifier {
    Const,
    Attribute,
    Varying,
    /// `invariant varying`.
    InvariantVarying,
    Uniform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Precision {
    Low,
    Medium,
    High,
}

/// `type_specifier`: an optional precision and the type.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeSpecifier {
    pub precision: Option<Precision>,
    pub kind: TypeKind,
    pub loc: SourceLoc,
}

/// `type_specifier_no_prec`.
#[derive(Clone, Debug, PartialEq)]
pub enum TypeKind {
    Basic(BasicType),
    Struct(Box<StructSpecifier>),
    /// An identifier in type position (the grammar's TYPE_NAME); the
    /// semantic phase checks that it names a structure.
    Named(Name),
}

/// The types a keyword names. The ones in `constructor_identifier` are
/// also constructors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BasicType {
    Void,
    Float,
    Int,
    Bool,
    Vec2,
    Vec3,
    Vec4,
    BVec2,
    BVec3,
    BVec4,
    IVec2,
    IVec3,
    IVec4,
    Mat2,
    Mat3,
    Mat4,
    Sampler2D,
    SamplerCube,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StructSpecifier {
    pub name: Option<Name>,
    pub fields: Vec<StructField>,
    pub loc: SourceLoc,
}

/// `struct_declaration`: a type and its field names.
#[derive(Clone, Debug, PartialEq)]
pub struct StructField {
    pub ty: TypeSpecifier,
    pub declarators: Vec<FieldDeclarator>,
}

/// `struct_declarator`.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldDeclarator {
    pub name: Name,
    pub array_size: Option<Box<Expr>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FunctionPrototype {
    pub return_type: FullySpecifiedType,
    pub name: Name,
    /// `f(void)` has one unnamed `void` parameter, as the grammar derives
    /// it; the semantic phase reads it as an empty list.
    pub params: Vec<Parameter>,
    pub loc: SourceLoc,
}

/// `parameter_declaration`.
#[derive(Clone, Debug, PartialEq)]
pub struct Parameter {
    /// `type_qualifier`; only `const` is meaningful (§6.1.1).
    pub qualifier: Option<Qualifier>,
    pub direction: Option<ParameterDirection>,
    pub ty: TypeSpecifier,
    pub name: Option<Name>,
    pub array_size: Option<Box<Expr>>,
    pub loc: SourceLoc,
}

/// `parameter_qualifier`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterDirection {
    In,
    Out,
    InOut,
}

/// `{ statement_list }`.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    /// The grammar's `compound_statement_with_scope` opens a scope;
    /// `compound_statement_no_new_scope` (a function body, or the branch
    /// of an `if` or the body of a `do`, whose enclosing statement opened
    /// one) does not.
    pub new_scope: bool,
    pub loc: SourceLoc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub loc: SourceLoc,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StmtKind {
    Compound(Block),
    Declaration(Box<Declaration>),
    Expr(Expr),
    /// `;`. An empty statement in a statement list does nothing and is not
    /// kept; it is kept where it is a whole branch or loop body.
    Empty,
    /// `if ( expression ) statement_with_scope [ else statement_with_scope ]`.
    /// Each branch is its own scope.
    If {
        condition: Box<Expr>,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },
    /// `while ( condition ) statement_no_new_scope`.
    While {
        condition: Box<Condition>,
        body: Box<Stmt>,
    },
    /// `do statement_with_scope while ( expression ) ;`.
    DoWhile {
        body: Box<Stmt>,
        condition: Box<Expr>,
    },
    /// `for ( for_init_statement condition_opt ; expression_opt )
    /// statement_no_new_scope`. `init` is an expression statement (possibly
    /// [`StmtKind::Empty`]) or a declaration.
    For {
        init: Box<Stmt>,
        condition: Option<Box<Condition>>,
        step: Option<Box<Expr>>,
        body: Box<Stmt>,
    },
    Continue,
    Break,
    Return(Option<Box<Expr>>),
    Discard,
}

/// `condition`.
#[derive(Clone, Debug, PartialEq)]
pub enum Condition {
    Expr(Expr),
    /// `fully_specified_type IDENTIFIER = initializer`.
    Declaration {
        ty: FullySpecifiedType,
        name: Name,
        initializer: Expr,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub loc: SourceLoc,
    /// Levels below this node, counting operators, calls, subscripts,
    /// field selections and parentheses ([`crate::parse::MAX_NESTING`]).
    pub(crate) depth: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Identifier(Symbol),
    /// The literal's value (§4.1.3: decimal, octal or hexadecimal, no
    /// suffix), at most 2^32 - 1. The semantic phase decides how a value
    /// above `i32::MAX` is read.
    IntConstant(u32),
    /// The literal rounded to the nearest `f32` (§4.1.4).
    FloatConstant(f32),
    BoolConstant(bool),
    /// `postfix_expression [ integer_expression ]`.
    Index(Box<Expr>, Box<Expr>),
    /// `postfix_expression . FIELD_SELECTION`: a structure field or a
    /// swizzle.
    Field(Box<Expr>, Name),
    Call(Box<Call>),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    Assign(AssignOp, Box<Expr>, Box<Expr>),
    /// `condition ? if_true : if_false`.
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `expression , assignment_expression`.
    Comma(Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub callee: Callee,
    /// `f()` and `f(void)` both have none.
    pub args: Vec<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callee {
    /// A function, or a structure's constructor.
    Name(Name),
    /// A basic type's constructor (`constructor_identifier`).
    Constructor(BasicType),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Plus,
    Minus,
    Not,
    PreIncrement,
    PreDecrement,
    PostIncrement,
    PostDecrement,
}

/// The binary operators GLSL ES 1.00 defines; `%`, `&`, `|`, `^`, `<<`
/// and `>>` are reserved, and the parser refuses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Multiply,
    Divide,
    Add,
    Subtract,
    Less,
    Greater,
    LessEqual,
    GreaterEqual,
    Equal,
    NotEqual,
    LogicalAnd,
    LogicalXor,
    LogicalOr,
}

/// The assignment operators; `%=`, `<<=`, `>>=`, `&=`, `^=` and `|=` are
/// reserved, and the parser refuses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    Multiply,
    Divide,
    Add,
    Subtract,
}
