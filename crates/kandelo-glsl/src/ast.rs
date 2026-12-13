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
//! and the recursive drop of the boxes cannot exhaust the stack. Chains
//! that real shaders make long are flat lists rather than nested nodes
//! (ruling E7): a binary operator chain at one precedence level
//! ([`Chain`]), the sequence operator ([`ExprKind::Comma`]) and an `if`
//! with its `else if` branches ([`StmtKind::If`]). A walk over a list
//! iterates, so their length costs no stack. Between two nesting levels
//! there are at most seven chain levels, one per binary precedence
//! level, so the tree's depth stays within a constant multiple of the
//! limit.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::{Stage, Version};
use crate::fold::Values;
use crate::source::SourceLoc;
use crate::symbol::{Symbol, Symbols};
use crate::types::{Sampler, Scalar, StructId};

/// A variable of the checked unit: an index into its variable table
/// (`crate::check::Checked::variables`). The parser leaves
/// [`VarId::NONE`]; the semantic phase resolves every identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VarId(pub u32);

impl VarId {
    pub const NONE: VarId = VarId(u32::MAX);
}

/// An expression's type: an index into the checked unit's type table
/// (`crate::types::TypeTable`). The parser leaves [`TypeId::NONE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeId(pub u32);

impl TypeId {
    pub const NONE: TypeId = TypeId(u32::MAX);
}

/// What a call names, once the semantic phase has resolved it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Unresolved,
    /// A user function: an index into `crate::check::Checked::functions`.
    Function(u32),
    /// A built-in function overload: an index into
    /// [`crate::builtins::BUILTINS`].
    Builtin(u32),
    /// A constructor of a basic type or a structure; the call's type is
    /// the constructed type.
    Constructor,
}

/// A parsed shader.
#[derive(Clone, Debug)]
pub struct TranslationUnit {
    pub stage: Stage,
    /// The language version its `#version` line chose.
    pub version: Version,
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
    /// GLSL ES 3.00: `type_qualifier IDENTIFIER { members } [IDENTIFIER
    /// [array]] ;`, an interface block (§4.3.7).
    Block(Box<InterfaceBlock>),
    /// GLSL ES 3.00: `type_qualifier ;`, which sets the default layout of
    /// later blocks (`layout(std140) uniform;`, §4.3.8.3).
    Default(Qualifier),
}

/// An interface block (GLSL ES 3.00 §4.3.7). ES 3.00 has uniform blocks
/// only.
#[derive(Clone, Debug, PartialEq)]
pub struct InterfaceBlock {
    pub qualifier: Qualifier,
    pub name: Name,
    pub members: Vec<BlockMember>,
    /// The instance name, and its array size if the block is an array.
    pub instance: Option<Name>,
    pub array_size: Option<ArraySize>,
    /// The instance's variable, or [`VarId::NONE`] without an instance
    /// name; set by the semantic phase.
    pub var: VarId,
}

/// One member declaration of an interface block: its own layout
/// qualifiers, a type and names.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockMember {
    /// The member's qualifier, if it has one: layout qualifiers and an
    /// optional repeat of the block's storage qualifier.
    pub qualifier: Option<Qualifier>,
    pub ty: TypeSpecifier,
    pub declarators: Vec<FieldDeclarator>,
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

/// `[ constant_expression ]`, or in GLSL ES 3.00 also `[ ]`, whose size
/// an initializer or the constructed arguments give (§4.1.9).
#[derive(Clone, Debug, PartialEq)]
pub enum ArraySize {
    Sized(Box<Expr>),
    /// The `[`.
    Unsized(SourceLoc),
}

/// One `IDENTIFIER [ '[' constant_expression ']' ] [ = initializer ]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Declarator {
    pub name: Name,
    pub array_size: Option<ArraySize>,
    pub initializer: Option<Box<Expr>>,
    /// The variable it declares; set by the semantic phase, [`VarId::NONE`]
    /// when the declaration was refused (or names an `invariant` target).
    pub var: VarId,
    /// The folded value of the initializer of a `const` or global
    /// variable, whose initializer is a constant expression (§4.3, §4.3.2);
    /// set by the semantic phase. The emitter writes it as literals.
    pub value: Option<Values>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FullySpecifiedType {
    pub qualifier: Option<Qualifier>,
    pub ty: TypeSpecifier,
}

/// `type_qualifier`. GLSL ES 1.00 has a storage qualifier only; GLSL ES
/// 3.00 adds layout, invariant, interpolation and centroid qualifiers,
/// which come before the storage qualifier in that order (§4.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Qualifier {
    /// `None` for a GLSL ES 3.00 block member qualified by layout
    /// qualifiers only; a declaration always has one.
    pub kind: Option<StorageQualifier>,
    pub loc: SourceLoc,
    pub layout: Vec<LayoutId>,
    /// GLSL ES 3.00's `invariant` (1.00 has
    /// [`StorageQualifier::InvariantVarying`]).
    pub invariant: bool,
    pub interpolation: Option<Interpolation>,
    pub centroid: bool,
}

impl Qualifier {
    /// A storage qualifier alone.
    pub fn storage(kind: StorageQualifier, loc: SourceLoc) -> Qualifier {
        Qualifier {
            kind: Some(kind),
            loc,
            layout: Vec::new(),
            invariant: false,
            interpolation: None,
            centroid: false,
        }
    }
}

/// The storage qualifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageQualifier {
    Const,
    Attribute,
    Varying,
    /// `invariant varying`.
    InvariantVarying,
    Uniform,
    /// GLSL ES 3.00's `in`: a vertex input or fragment input.
    In,
    /// GLSL ES 3.00's `out`: a vertex output or fragment output.
    Out,
}

/// GLSL ES 3.00's interpolation qualifiers (§4.3.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interpolation {
    Smooth,
    Flat,
}

/// One `layout_qualifier_id`: a name, and the integer constant after `=`
/// if there is one (GLSL ES 3.00 §4.3.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutId {
    pub name: Name,
    pub value: Option<u32>,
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
    /// GLSL ES 3.00: the type is an array of `kind` (`float[3]`).
    pub array_size: Option<ArraySize>,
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

/// The types a keyword names. All but void and the samplers are also
/// constructors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BasicType {
    Void,
    /// A scalar (one component) or a vector of 2, 3 or 4.
    Vector(Scalar, u8),
    /// Columns, then rows.
    Matrix(u8, u8),
    Sampler(Sampler),
}

impl BasicType {
    pub const FLOAT: BasicType = BasicType::Vector(Scalar::Float, 1);
    pub const INT: BasicType = BasicType::Vector(Scalar::Int, 1);
    pub const VEC2: BasicType = BasicType::Vector(Scalar::Float, 2);
    pub const VEC4: BasicType = BasicType::Vector(Scalar::Float, 4);
}

#[derive(Clone, Debug, PartialEq)]
pub struct StructSpecifier {
    pub name: Option<Name>,
    pub fields: Vec<StructField>,
    pub loc: SourceLoc,
    /// The structure it declares; set by the semantic phase.
    pub id: Option<StructId>,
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
    pub array_size: Option<ArraySize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FunctionPrototype {
    pub return_type: FullySpecifiedType,
    pub name: Name,
    /// `f(void)` has one unnamed `void` parameter, as the grammar derives
    /// it; the semantic phase reads it as an empty list.
    pub params: Vec<Parameter>,
    pub loc: SourceLoc,
    /// The function signature it declares
    /// (`crate::check::Checked::functions`); set by the semantic phase,
    /// `None` when the declaration was refused.
    pub func: Option<u32>,
}

/// `parameter_declaration`.
#[derive(Clone, Debug, PartialEq)]
pub struct Parameter {
    /// `type_qualifier`; only `const` is meaningful (§6.1.1).
    pub qualifier: Option<Qualifier>,
    pub direction: Option<ParameterDirection>,
    pub ty: TypeSpecifier,
    pub name: Option<Name>,
    pub array_size: Option<ArraySize>,
    pub loc: SourceLoc,
    /// The parameter's variable in a function definition; set by the
    /// semantic phase, [`VarId::NONE`] in a prototype.
    pub var: VarId,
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
    /// `if ( expression ) statement_with_scope [ else statement_with_scope ]`,
    /// with the `else if` chain flattened: `if (a) s1 else if (b) s2 else
    /// s3` has the branches `(a, s1)` and `(b, s2)`, tested in order, and
    /// the else branch `s3`. Each statement is its own scope, and no
    /// condition can declare a variable, so the flat form scopes exactly
    /// as the nested one.
    If {
        branches: Vec<Branch>,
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
    /// GLSL ES 3.00: `switch ( expression ) { statements }` (§6.2). The
    /// body is a scope whose statements include the labels.
    Switch {
        selector: Box<Expr>,
        /// Boxed, so a statement stays as small as a compound one.
        body: Box<Block>,
    },
    /// GLSL ES 3.00: `case constant_expression :`.
    Case(Box<Expr>),
    /// GLSL ES 3.00: `default :`.
    Default,
}

/// One `if ( condition ) statement` of an [`StmtKind::If`].
#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub condition: Expr,
    pub body: Stmt,
    /// The `if` keyword.
    pub loc: SourceLoc,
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
        /// The variable it declares; set by the semantic phase.
        var: VarId,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub loc: SourceLoc,
    /// Nesting levels below this node ([`crate::parse::MAX_NESTING`]):
    /// parentheses, unary operators, calls and constructors,
    /// conditionals, assignments, subscripts and field selections. A
    /// [`Chain`] or a sequence takes the depth of its deepest operand.
    pub(crate) depth: u16,
    /// Set by the semantic phase.
    pub ty: TypeId,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    /// A name, and the variable it names once the semantic phase has
    /// resolved it.
    Identifier(Symbol, VarId),
    /// The literal's value (§4.1.3: decimal, octal or hexadecimal, no
    /// suffix), at most 2^32 - 1. The semantic phase decides how a value
    /// above `i32::MAX` is read.
    IntConstant(u32),
    /// GLSL ES 3.00: a literal with a `u` or `U` suffix.
    UintConstant(u32),
    /// The literal rounded to the nearest `f32` (§4.1.4).
    FloatConstant(f32),
    BoolConstant(bool),
    /// `postfix_expression [ integer_expression ]`, and what the semantic
    /// phase found the index to be.
    Index(Box<Expr>, Box<Expr>, IndexKind),
    /// `postfix_expression . FIELD_SELECTION`: a structure field or a
    /// swizzle.
    Field(Box<Expr>, Name),
    Call(Box<Call>),
    Unary(UnaryOp, Box<Expr>),
    /// Binary operators of one precedence level, left-associative.
    Binary(Box<Chain>),
    Assign(AssignOp, Box<Expr>, Box<Expr>),
    /// `condition ? if_true : if_false`.
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `expression , assignment_expression`, flattened: the operands of a
    /// sequence, at least two, evaluated left to right.
    Comma(Vec<Expr>),
    /// GLSL ES 3.00: `postfix_expression . length ( )`, an array's size
    /// (§5.9).
    Length(Box<Expr>),
}

/// Whether a subscript's index is a constant expression (§5.10), as the
/// semantic phase decided it. The emitter writes a constant index as its
/// value and bounds a dynamic one (plan ruling F2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IndexKind {
    /// Not checked yet.
    #[default]
    Unchecked,
    /// A constant expression of this value, in range.
    Constant(i32),
    /// Not a constant expression.
    Dynamic,
}

/// `a op b op c ...`: operators of one precedence level (§5.1), applied
/// left to right, so the value is `((a op b) op c) ...`. An operand is a
/// higher-precedence expression, possibly a chain of a higher level.
#[derive(Clone, Debug, PartialEq)]
pub struct Chain {
    pub first: Expr,
    /// At least one.
    pub rest: Vec<Link>,
}

/// One `op operand` of a [`Chain`].
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub op: BinaryOp,
    /// The operator.
    pub loc: SourceLoc,
    pub operand: Expr,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub callee: Callee,
    /// GLSL ES 3.00: the callee is an array type's constructor
    /// (`float[3](...)`, §5.4.4), of this size.
    pub array_size: Option<ArraySize>,
    /// `f()` and `f(void)` both have none.
    pub args: Vec<Expr>,
    pub target: Target,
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
    /// GLSL ES 3.00's `~`.
    BitNot,
}

/// The binary operators. GLSL ES 1.00 reserves `%`, `&`, `|`, `^`, `<<`
/// and `>>`, and its parser refuses them; GLSL ES 3.00 defines them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Multiply,
    Divide,
    Modulo,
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
    ShiftLeft,
    ShiftRight,
    BitAnd,
    BitXor,
    BitOr,
}

/// The assignment operators. GLSL ES 1.00 reserves `%=`, `<<=`, `>>=`,
/// `&=`, `^=` and `|=`; GLSL ES 3.00 defines them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    Multiply,
    Divide,
    Add,
    Subtract,
    Modulo,
    ShiftLeft,
    ShiftRight,
    BitAnd,
    BitXor,
    BitOr,
}
