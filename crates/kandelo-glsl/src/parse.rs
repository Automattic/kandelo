//! The GLSL ES 1.00 parser: recursive descent over the grammar of GLSL ES
//! 1.00.17 Chapter 9, producing [`ast::TranslationUnit`].
//!
//! The parser decides syntax only (see [`crate::ast`] for what it leaves
//! to the semantic phase). It also enforces the rules that are visible in
//! the token stream:
//!
//! - the lexical rules of [`crate::lex`] (reserved keywords, `__`
//!   identifiers, constant forms), checked over all tokens first;
//! - no declared name may begin with `gl_` (§3.8). Built-in variables are
//!   used, not declared; `invariant gl_Position;` redeclares one and is
//!   allowed (§4.6.1);
//! - the operators §5.1 reserves (`%`, `~`, `&`, `|`, `^`, `<<`, `>>`
//!   and their assignment forms) are errors.
//!
//! The first syntax error ends parsing; lexical errors are all reported.
//!
//! # Nesting
//!
//! Hostile input must end in a compile error, never a stack overflow
//! (plan review focus 1), and the tree must stay shallow enough for the
//! later phases' recursive walks and for dropping it. Nesting deeper
//! than [`MAX_NESTING`] is an error:
//!
//! - **Expressions**: each parenthesized expression, unary operator,
//!   call or constructor, conditional, assignment, subscript and field
//!   selection is one level above its operands (a leaf is level 0). The
//!   parser also counts its recursion into operands as it descends, so a
//!   megabyte of `(` fails before it recurses past the limit.
//! - **Statements and declarations**: a function body is one level, and
//!   every statement inside it one more: a block's statements, an `if`
//!   branch, a loop body. A structure specifier is one level above the
//!   declaration that contains it.
//!
//! Chains are not nesting (ruling E7). A binary operator chain, at any
//! precedence level, is parsed by precedence climbing over an explicit
//! stack into flat [`Chain`]s; the sequence operator into one list; and
//! an `if` with its `else if` branches into one [`StmtKind::If`]. None of
//! them recurses or takes a level, so a generated shader's 10,000-term
//! sum or 2,000-branch `else if` chain is limited only by the input's
//! size. That keeps the limit for real nesting low: the parser's stack
//! at 64 levels stays small on a guest thread.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::Stage;
use crate::ast::*;
use crate::lex::{self, Keyword, Lexeme, Literal};
use crate::log::{Diagnostics, Quoted};
use crate::pp::token::{Punct, Token};
use crate::source::SourceLoc;
use crate::symbol::Symbols;

/// Expressions, statements or structures nested deeper than this are a
/// compile error (ruling E7). Operator and `else if` chains do not count.
pub const MAX_NESTING: usize = 64;

/// Parses one compilation unit's tokens. Returns `None` when an error was
/// reported to `diags`.
pub fn parse(
    stage: Stage,
    tokens: Vec<Token>,
    symbols: Symbols,
    diags: &mut Diagnostics,
) -> Option<TranslationUnit> {
    parse_with(stage, tokens, symbols, false, diags)
}

/// [`parse`], with GL_OES_EGL_image_external enabled or not: where it is,
/// `samplerExternalOES` is a type keyword, and elsewhere an identifier,
/// as Mesa's lexer treats it (the extension adds the keyword to §3.7
/// only for shaders that enable it).
pub fn parse_with(
    stage: Stage,
    tokens: Vec<Token>,
    symbols: Symbols,
    external_image: bool,
    diags: &mut Diagnostics,
) -> Option<TranslationUnit> {
    if !lex::check(&tokens, &symbols, diags) {
        return None;
    }
    let external = if external_image { symbols.lookup("samplerExternalOES") } else { None };
    let mut parser = Parser {
        external,
        tokens: &tokens,
        symbols: &symbols,
        diags,
        pos: 0,
        levels: 0,
        descent: 0,
    };
    let mut decls = Vec::new();
    while !parser.at_end() {
        match parser.external_declaration() {
            Ok(d) => decls.push(d),
            Err(Abort) => return None,
        }
    }
    drop(tokens);
    Some(TranslationUnit {
        stage,
        decls,
        symbols,
    })
}

/// An error was reported; parsing stops.
struct Abort;

type PResult<T> = Result<T, Abort>;

struct Parser<'a, 'd> {
    tokens: &'a [Token],
    /// `samplerExternalOES`'s symbol, when GL_OES_EGL_image_external is
    /// enabled: its identifier is then the keyword.
    external: Option<crate::symbol::Symbol>,
    symbols: &'a Symbols,
    diags: &'d mut Diagnostics,
    pos: usize,
    /// Statement and structure nesting.
    levels: usize,
    /// Expression operands being parsed, innermost last.
    descent: usize,
}

/// The type a keyword names, if it names one.
fn is_basic_type(k: Keyword) -> Option<BasicType> {
    Some(match k {
        Keyword::Void => BasicType::Void,
        Keyword::Float => BasicType::Float,
        Keyword::Int => BasicType::Int,
        Keyword::Bool => BasicType::Bool,
        Keyword::Vec2 => BasicType::Vec2,
        Keyword::Vec3 => BasicType::Vec3,
        Keyword::Vec4 => BasicType::Vec4,
        Keyword::BVec2 => BasicType::BVec2,
        Keyword::BVec3 => BasicType::BVec3,
        Keyword::BVec4 => BasicType::BVec4,
        Keyword::IVec2 => BasicType::IVec2,
        Keyword::IVec3 => BasicType::IVec3,
        Keyword::IVec4 => BasicType::IVec4,
        Keyword::Mat2 => BasicType::Mat2,
        Keyword::Mat3 => BasicType::Mat3,
        Keyword::Mat4 => BasicType::Mat4,
        Keyword::Sampler2D => BasicType::Sampler2D,
        Keyword::SamplerCube => BasicType::SamplerCube,
        Keyword::SamplerExternalOes => BasicType::SamplerExternalOes,
        _ => return None,
    })
}

/// `constructor_identifier`'s keywords: the basic types except `void` and
/// the samplers.
fn is_constructor(t: BasicType) -> bool {
    !matches!(
        t,
        BasicType::Void | BasicType::Sampler2D | BasicType::SamplerCube | BasicType::SamplerExternalOes
    )
}

fn precision_of(k: Keyword) -> Option<Precision> {
    Some(match k {
        Keyword::Lowp => Precision::Low,
        Keyword::Mediump => Precision::Medium,
        Keyword::Highp => Precision::High,
        _ => return None,
    })
}

/// The binary operators by precedence, lowest first (§5.1).
fn binary_op(p: Punct) -> Option<(BinaryOp, u8)> {
    Some(match p {
        Punct::OrOr => (BinaryOp::LogicalOr, 1),
        Punct::XorXor => (BinaryOp::LogicalXor, 2),
        Punct::AndAnd => (BinaryOp::LogicalAnd, 3),
        Punct::EqualEqual => (BinaryOp::Equal, 4),
        Punct::NotEqual => (BinaryOp::NotEqual, 4),
        Punct::Less => (BinaryOp::Less, 5),
        Punct::Greater => (BinaryOp::Greater, 5),
        Punct::LessEqual => (BinaryOp::LessEqual, 5),
        Punct::GreaterEqual => (BinaryOp::GreaterEqual, 5),
        Punct::Plus => (BinaryOp::Add, 6),
        Punct::Minus => (BinaryOp::Subtract, 6),
        Punct::Star => (BinaryOp::Multiply, 7),
        Punct::Slash => (BinaryOp::Divide, 7),
        _ => return None,
    })
}

fn assign_op(p: Punct) -> Option<AssignOp> {
    Some(match p {
        Punct::Equal => AssignOp::Assign,
        Punct::StarEqual => AssignOp::Multiply,
        Punct::SlashEqual => AssignOp::Divide,
        Punct::PlusEqual => AssignOp::Add,
        Punct::MinusEqual => AssignOp::Subtract,
        _ => return None,
    })
}

/// The operators §5.1 reserves.
fn is_reserved_operator(p: Punct) -> bool {
    matches!(
        p,
        Punct::Percent
            | Punct::Tilde
            | Punct::Ampersand
            | Punct::Pipe
            | Punct::Caret
            | Punct::LeftShift
            | Punct::RightShift
            | Punct::PercentEqual
            | Punct::LeftShiftEqual
            | Punct::RightShiftEqual
            | Punct::AndEqual
            | Punct::OrEqual
            | Punct::XorEqual
    )
}

/// The levels below `e`'s parent.
fn depth(e: &Expr) -> u16 {
    e.depth
}

impl Parser<'_, '_> {
    // ---- Tokens ---------------------------------------------------------

    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek_at(&self, ahead: usize) -> Option<Lexeme> {
        self.tokens.get(self.pos + ahead).map(|t| match lex::classify(t) {
            Lexeme::Identifier if Some(t.sym) == self.external => Lexeme::Keyword(Keyword::SamplerExternalOes),
            other => other,
        })
    }

    fn peek(&self) -> Option<Lexeme> {
        self.peek_at(0)
    }

    /// The current token's position, or the last token's at the end.
    fn loc(&self) -> SourceLoc {
        self.tokens
            .get(self.pos)
            .or(self.tokens.last())
            .map_or_else(SourceLoc::default, |t| t.loc)
    }

    fn bump(&mut self) -> Token {
        let t = self.tokens[self.pos];
        self.pos += 1;
        t
    }

    fn is_punct(&self, p: Punct) -> bool {
        self.peek() == Some(Lexeme::Punct(p))
    }

    fn is_keyword(&self, k: Keyword) -> bool {
        self.peek() == Some(Lexeme::Keyword(k))
    }

    fn eat_punct(&mut self, p: Punct) -> bool {
        let found = self.is_punct(p);
        if found {
            self.pos += 1;
        }
        found
    }

    fn eat_keyword(&mut self, k: Keyword) -> bool {
        let found = self.is_keyword(k);
        if found {
            self.pos += 1;
        }
        found
    }

    fn error(&mut self, loc: SourceLoc, message: impl Into<String>) -> Abort {
        self.diags.error(loc, message);
        Abort
    }

    /// A syntax error at the current token.
    fn unexpected(&mut self, expected: &str) -> Abort {
        let message = match self.tokens.get(self.pos) {
            Some(t) => {
                let text = &self.symbols[t.sym];
                if matches!(lex::classify(t), Lexeme::Punct(p) if is_reserved_operator(p)) {
                    format!("operator '{text}' is reserved (§5.1)")
                } else {
                    format!(
                        "syntax error: unexpected '{}', expected {expected}",
                        Quoted(text)
                    )
                }
            }
            None => format!("syntax error: unexpected end of input, expected {expected}"),
        };
        let loc = self.loc();
        self.error(loc, message)
    }

    fn expect_punct(&mut self, p: Punct) -> PResult<Token> {
        if self.is_punct(p) {
            Ok(self.bump())
        } else {
            Err(self.unexpected(&format!("'{}'", p.as_str())))
        }
    }

    fn identifier(&mut self, what: &str) -> PResult<Name> {
        if self.peek() == Some(Lexeme::Identifier) {
            let t = self.bump();
            Ok(Name {
                sym: t.sym,
                loc: t.loc,
            })
        } else {
            Err(self.unexpected(what))
        }
    }

    /// An identifier being declared: it may not begin with `gl_` (§3.8).
    fn declared_name(&mut self, what: &str) -> PResult<Name> {
        let name = self.identifier(what)?;
        let text = &self.symbols[name.sym];
        if text.starts_with("gl_") {
            let message = format!(
                "'{}' is reserved: no user-defined identifier may begin with 'gl_' (§3.8)",
                Quoted(text)
            );
            return Err(self.error(name.loc, message));
        }
        Ok(name)
    }

    // ---- Nesting --------------------------------------------------------

    /// Runs `f` one statement or structure level deeper.
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        if self.levels >= MAX_NESTING {
            let loc = self.loc();
            return Err(self.error(
                loc,
                format!("statement or structure nesting exceeds {MAX_NESTING} levels"),
            ));
        }
        self.levels += 1;
        let result = f(self);
        self.levels -= 1;
        result
    }

    /// Parses an operand one expression level deeper.
    fn descend<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        if self.descent >= MAX_NESTING {
            return Err(self.too_deep(self.loc()));
        }
        self.descent += 1;
        let result = f(self);
        self.descent -= 1;
        result
    }

    fn too_deep(&mut self, loc: SourceLoc) -> Abort {
        self.error(
            loc,
            format!("expression nesting exceeds {MAX_NESTING} levels"),
        )
    }

    /// A node `kind`, one level above its operands.
    fn node(&mut self, kind: ExprKind, loc: SourceLoc) -> PResult<Expr> {
        let below = match &kind {
            ExprKind::Identifier(..)
            | ExprKind::IntConstant(_)
            | ExprKind::FloatConstant(_)
            | ExprKind::BoolConstant(_) => 0,
            ExprKind::Index(a, b, _) | ExprKind::Assign(_, a, b) => depth(a).max(depth(b)),
            // A chain or a sequence is no level of its own.
            ExprKind::Binary(c) => {
                let d = c.rest.iter().map(|l| depth(&l.operand)).max();
                return Ok(Expr {
                    depth: d.unwrap_or(0).max(depth(&c.first)),
                    kind,
                    loc,
                    ty: TypeId::NONE,
                });
            }
            ExprKind::Comma(list) => {
                return Ok(Expr {
                    depth: list.iter().map(depth).max().unwrap_or(0),
                    kind,
                    loc,
                    ty: TypeId::NONE,
                });
            }
            ExprKind::Field(a, _) | ExprKind::Unary(_, a) => depth(a),
            ExprKind::Call(c) => c.args.iter().map(depth).max().unwrap_or(0),
            ExprKind::Conditional(a, b, c) => depth(a).max(depth(b)).max(depth(c)),
        };
        let level = usize::from(below) + 1;
        if level > MAX_NESTING {
            return Err(self.too_deep(loc));
        }
        Ok(Expr {
            kind,
            loc,
            depth: level as u16,
            ty: TypeId::NONE,
        })
    }

    fn leaf(kind: ExprKind, loc: SourceLoc) -> Expr {
        Expr {
            kind,
            loc,
            depth: 0,
            ty: TypeId::NONE,
        }
    }

    // ---- Declarations ---------------------------------------------------

    fn external_declaration(&mut self) -> PResult<ExternalDeclaration> {
        self.declaration(true)
    }

    /// `declaration`, or at global scope also `function_definition`.
    fn declaration(&mut self, global: bool) -> PResult<ExternalDeclaration> {
        let loc = self.loc();
        if self.eat_keyword(Keyword::Precision) {
            let precision = self.precision_qualifier()?;
            let ty_loc = self.loc();
            let ty = self.type_specifier_no_prec()?;
            self.expect_punct(Punct::Semicolon)?;
            return Ok(ExternalDeclaration::Declaration(Declaration {
                kind: DeclarationKind::Precision {
                    precision,
                    ty,
                    ty_loc,
                },
                loc,
            }));
        }
        if self.is_keyword(Keyword::Invariant) && self.peek_at(1) == Some(Lexeme::Identifier) {
            // `invariant IDENTIFIER` redeclares a built-in or a varying:
            // the name is not a new declaration, so gl_ is allowed.
            self.bump();
            let v = self.invariant_list(loc)?;
            return Ok(Self::variables(v, loc));
        }
        let ty = self.fully_specified_type()?;
        if self.eat_punct(Punct::Semicolon) {
            let v = VariableDeclaration {
                head: DeclarationHead::Type(ty),
                declarators: Vec::new(),
            };
            return Ok(Self::variables(v, loc));
        }
        let name = self.declared_name("an identifier or ';'")?;
        if self.eat_punct(Punct::LeftParen) {
            let prototype = self.function_prototype(ty, name, loc)?;
            if global && self.is_punct(Punct::LeftBrace) {
                let body = self.nested(|p| p.block(false))?;
                return Ok(ExternalDeclaration::Function(FunctionDefinition {
                    prototype,
                    body,
                }));
            }
            let expected = if global { "'{' or ';'" } else { "';'" };
            if !self.eat_punct(Punct::Semicolon) {
                return Err(self.unexpected(expected));
            }
            return Ok(ExternalDeclaration::Declaration(Declaration {
                kind: DeclarationKind::Prototype(prototype),
                loc,
            }));
        }
        let first = self.declarator_rest(name)?;
        let v = self.declarator_list(DeclarationHead::Type(ty), first)?;
        Ok(Self::variables(v, loc))
    }

    fn variables(v: VariableDeclaration, loc: SourceLoc) -> ExternalDeclaration {
        ExternalDeclaration::Declaration(Declaration {
            kind: DeclarationKind::Variables(v),
            loc,
        })
    }

    /// After `invariant`: `IDENTIFIER ( , IDENTIFIER )* ;`. Chapter 9
    /// lets the list continue as any declarator list does, but the names
    /// are existing variables (§4.6.1), so each is a bare name, `gl_`
    /// included, and an array size or initializer is an error.
    fn invariant_list(&mut self, loc: SourceLoc) -> PResult<VariableDeclaration> {
        let mut declarators = Vec::new();
        loop {
            let name = self.identifier("an identifier")?;
            declarators.push(Declarator {
                name,
                array_size: None,
                initializer: None,
                var: VarId::NONE,
                value: None,
            });
            if self.is_punct(Punct::LeftBracket) || self.is_punct(Punct::Equal) {
                let at = self.loc();
                return Err(self.error(
                    at,
                    "'invariant' names existing variables: an array size or initializer \
                     has no meaning here (§4.6.1)",
                ));
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        if !self.eat_punct(Punct::Semicolon) {
            return Err(self.unexpected("',' or ';'"));
        }
        Ok(VariableDeclaration {
            head: DeclarationHead::Invariant(loc),
            declarators,
        })
    }

    /// After the first declarator: `( , IDENTIFIER ... )* ;`.
    fn declarator_list(
        &mut self,
        head: DeclarationHead,
        first: Declarator,
    ) -> PResult<VariableDeclaration> {
        let mut declarators = Vec::from([first]);
        while self.eat_punct(Punct::Comma) {
            let name = self.declared_name("an identifier")?;
            declarators.push(self.declarator_rest(name)?);
        }
        if !self.eat_punct(Punct::Semicolon) {
            return Err(self.unexpected("',' or ';'"));
        }
        Ok(VariableDeclaration { head, declarators })
    }

    /// `[ constant_expression ]` or `= initializer` after a declared name;
    /// not both (an array cannot be initialized in GLSL ES 1.00).
    fn declarator_rest(&mut self, name: Name) -> PResult<Declarator> {
        let mut d = Declarator {
            name,
            array_size: None,
            initializer: None,
            var: VarId::NONE,
            value: None,
        };
        if self.is_punct(Punct::LeftBracket) {
            d.array_size = Some(Box::new(self.array_size()?));
        } else if self.eat_punct(Punct::Equal) {
            d.initializer = Some(Box::new(self.assignment()?));
        }
        Ok(d)
    }

    /// `[ constant_expression ]`.
    fn array_size(&mut self) -> PResult<Expr> {
        self.expect_punct(Punct::LeftBracket)?;
        let size = self.descend(|p| p.conditional())?;
        self.expect_punct(Punct::RightBracket)?;
        Ok(size)
    }

    /// After `fully_specified_type IDENTIFIER (`: the parameters and `)`.
    fn function_prototype(
        &mut self,
        return_type: FullySpecifiedType,
        name: Name,
        loc: SourceLoc,
    ) -> PResult<FunctionPrototype> {
        let mut params = Vec::new();
        if !self.eat_punct(Punct::RightParen) {
            loop {
                params.push(self.parameter()?);
                if self.eat_punct(Punct::RightParen) {
                    break;
                }
                if !self.eat_punct(Punct::Comma) {
                    return Err(self.unexpected("',' or ')'"));
                }
            }
        }
        Ok(FunctionPrototype {
            return_type,
            name,
            params,
            loc,
            func: None,
        })
    }

    /// `parameter_declaration`.
    fn parameter(&mut self) -> PResult<Parameter> {
        let loc = self.loc();
        let qualifier = self.type_qualifier()?;
        let direction = match self.peek() {
            Some(Lexeme::Keyword(Keyword::In)) => Some(ParameterDirection::In),
            Some(Lexeme::Keyword(Keyword::Out)) => Some(ParameterDirection::Out),
            Some(Lexeme::Keyword(Keyword::InOut)) => Some(ParameterDirection::InOut),
            _ => None,
        };
        if direction.is_some() {
            self.pos += 1;
        }
        let ty = self.type_specifier()?;
        let name = if self.peek() == Some(Lexeme::Identifier) {
            Some(self.declared_name("a parameter name")?)
        } else {
            None
        };
        let array_size = if self.is_punct(Punct::LeftBracket) {
            Some(Box::new(self.array_size()?))
        } else {
            None
        };
        Ok(Parameter {
            qualifier,
            direction,
            ty,
            name,
            array_size,
            loc,
            var: VarId::NONE,
        })
    }

    /// `type_qualifier`, if one is next.
    fn type_qualifier(&mut self) -> PResult<Option<Qualifier>> {
        let loc = self.loc();
        let kind = match self.peek() {
            Some(Lexeme::Keyword(Keyword::Const)) => StorageQualifier::Const,
            Some(Lexeme::Keyword(Keyword::Attribute)) => StorageQualifier::Attribute,
            Some(Lexeme::Keyword(Keyword::Varying)) => StorageQualifier::Varying,
            Some(Lexeme::Keyword(Keyword::Uniform)) => StorageQualifier::Uniform,
            Some(Lexeme::Keyword(Keyword::Invariant)) => {
                self.pos += 1;
                if !self.is_keyword(Keyword::Varying) {
                    return Err(self.unexpected("'varying' after 'invariant'"));
                }
                StorageQualifier::InvariantVarying
            }
            _ => return Ok(None),
        };
        self.pos += 1;
        Ok(Some(Qualifier { kind, loc }))
    }

    fn fully_specified_type(&mut self) -> PResult<FullySpecifiedType> {
        let qualifier = self.type_qualifier()?;
        let ty = self.type_specifier()?;
        Ok(FullySpecifiedType { qualifier, ty })
    }

    fn precision_qualifier(&mut self) -> PResult<Precision> {
        match self.peek() {
            Some(Lexeme::Keyword(k)) if precision_of(k).is_some() => {
                self.pos += 1;
                Ok(precision_of(k).unwrap())
            }
            _ => Err(self.unexpected("a precision qualifier ('lowp', 'mediump' or 'highp')")),
        }
    }

    /// `type_specifier`: `[precision_qualifier] type_specifier_no_prec`.
    fn type_specifier(&mut self) -> PResult<TypeSpecifier> {
        let loc = self.loc();
        let precision = match self.peek() {
            Some(Lexeme::Keyword(k)) => precision_of(k),
            _ => None,
        };
        if precision.is_some() {
            self.pos += 1;
        }
        let kind = self.type_specifier_no_prec()?;
        Ok(TypeSpecifier {
            precision,
            kind,
            loc,
        })
    }

    fn type_specifier_no_prec(&mut self) -> PResult<TypeKind> {
        match self.peek() {
            Some(Lexeme::Keyword(Keyword::Struct)) => {
                let s = self.nested(|p| p.struct_specifier())?;
                Ok(TypeKind::Struct(Box::new(s)))
            }
            Some(Lexeme::Keyword(k)) if is_basic_type(k).is_some() => {
                self.pos += 1;
                Ok(TypeKind::Basic(is_basic_type(k).unwrap()))
            }
            Some(Lexeme::Identifier) => Ok(TypeKind::Named(self.identifier("a type")?)),
            _ => Err(self.unexpected("a type")),
        }
    }

    /// `struct [IDENTIFIER] { struct_declaration_list }`.
    fn struct_specifier(&mut self) -> PResult<StructSpecifier> {
        let loc = self.loc();
        self.bump();
        let name = if self.peek() == Some(Lexeme::Identifier) {
            Some(self.declared_name("a structure name")?)
        } else {
            None
        };
        self.expect_punct(Punct::LeftBrace)?;
        let mut fields = Vec::new();
        loop {
            let ty = self.type_specifier()?;
            let mut declarators = Vec::new();
            loop {
                let name = self.declared_name("a field name")?;
                let array_size = if self.is_punct(Punct::LeftBracket) {
                    Some(Box::new(self.array_size()?))
                } else {
                    None
                };
                declarators.push(FieldDeclarator { name, array_size });
                if self.eat_punct(Punct::Semicolon) {
                    break;
                }
                if !self.eat_punct(Punct::Comma) {
                    return Err(self.unexpected("',' or ';'"));
                }
            }
            fields.push(StructField { ty, declarators });
            if self.eat_punct(Punct::RightBrace) {
                break;
            }
        }
        Ok(StructSpecifier {
            name,
            fields,
            loc,
            id: None,
        })
    }

    // ---- Statements -----------------------------------------------------

    /// `{ statement_list }`; the caller has counted its level.
    fn block(&mut self, new_scope: bool) -> PResult<Block> {
        let loc = self.expect_punct(Punct::LeftBrace)?.loc;
        let mut stmts = Vec::new();
        while !self.eat_punct(Punct::RightBrace) {
            if self.at_end() {
                return Err(self.unexpected("'}'"));
            }
            let s = self.statement(true)?;
            if s.kind != StmtKind::Empty {
                stmts.push(s);
            }
        }
        Ok(Block {
            stmts,
            new_scope,
            loc,
        })
    }

    /// One statement, a level deeper. `new_scope` is whether a compound
    /// statement here opens a scope (`statement_no_new_scope`, as in a
    /// statement list or a loop body) or not (`statement_with_scope`, an
    /// `if` branch or a `do` body, which is its own scope already).
    fn statement(&mut self, new_scope: bool) -> PResult<Stmt> {
        self.nested(|p| p.statement_inner(new_scope))
    }

    fn statement_inner(&mut self, new_scope: bool) -> PResult<Stmt> {
        let loc = self.loc();
        let kind = match self.peek() {
            Some(Lexeme::Punct(Punct::LeftBrace)) => StmtKind::Compound(self.block(new_scope)?),
            Some(Lexeme::Punct(Punct::Semicolon)) => {
                self.bump();
                StmtKind::Empty
            }
            Some(Lexeme::Keyword(Keyword::If)) => {
                // `else if` continues the chain at this level (ruling E7).
                let mut branches = Vec::new();
                let mut else_branch = None;
                loop {
                    let loc = self.bump().loc;
                    self.expect_punct(Punct::LeftParen)?;
                    let condition = self.expression()?;
                    self.expect_punct(Punct::RightParen)?;
                    let body = self.statement(false)?;
                    branches.push(Branch {
                        condition,
                        body,
                        loc,
                    });
                    if !self.eat_keyword(Keyword::Else) {
                        break;
                    }
                    if !self.is_keyword(Keyword::If) {
                        else_branch = Some(Box::new(self.statement(false)?));
                        break;
                    }
                }
                StmtKind::If {
                    branches,
                    else_branch,
                }
            }
            Some(Lexeme::Keyword(Keyword::While)) => {
                self.bump();
                self.expect_punct(Punct::LeftParen)?;
                let condition = Box::new(self.condition()?);
                self.expect_punct(Punct::RightParen)?;
                let body = Box::new(self.statement(true)?);
                StmtKind::While { condition, body }
            }
            Some(Lexeme::Keyword(Keyword::Do)) => {
                self.bump();
                let body = Box::new(self.statement(false)?);
                if !self.eat_keyword(Keyword::While) {
                    return Err(self.unexpected("'while'"));
                }
                self.expect_punct(Punct::LeftParen)?;
                let condition = Box::new(self.expression()?);
                self.expect_punct(Punct::RightParen)?;
                self.expect_punct(Punct::Semicolon)?;
                StmtKind::DoWhile { body, condition }
            }
            Some(Lexeme::Keyword(Keyword::For)) => {
                self.bump();
                self.expect_punct(Punct::LeftParen)?;
                let init_loc = self.loc();
                let init = if self.eat_punct(Punct::Semicolon) {
                    StmtKind::Empty
                } else if self.is_declaration_start() {
                    self.declaration_statement()?
                } else {
                    let e = self.expression()?;
                    self.expect_punct(Punct::Semicolon)?;
                    StmtKind::Expr(e)
                };
                let init = Box::new(Stmt {
                    kind: init,
                    loc: init_loc,
                });
                let condition = if self.is_punct(Punct::Semicolon) {
                    None
                } else {
                    Some(Box::new(self.condition()?))
                };
                self.expect_punct(Punct::Semicolon)?;
                let step = if self.is_punct(Punct::RightParen) {
                    None
                } else {
                    Some(Box::new(self.expression()?))
                };
                self.expect_punct(Punct::RightParen)?;
                let body = Box::new(self.statement(true)?);
                StmtKind::For {
                    init,
                    condition,
                    step,
                    body,
                }
            }
            Some(Lexeme::Keyword(k @ (Keyword::Continue | Keyword::Break | Keyword::Discard))) => {
                self.bump();
                self.expect_punct(Punct::Semicolon)?;
                match k {
                    Keyword::Continue => StmtKind::Continue,
                    Keyword::Break => StmtKind::Break,
                    _ => StmtKind::Discard,
                }
            }
            Some(Lexeme::Keyword(Keyword::Return)) => {
                self.bump();
                let value = if self.is_punct(Punct::Semicolon) {
                    None
                } else {
                    Some(Box::new(self.expression()?))
                };
                self.expect_punct(Punct::Semicolon)?;
                StmtKind::Return(value)
            }
            _ if self.is_declaration_start() => self.declaration_statement()?,
            _ => {
                let e = self.expression()?;
                self.expect_punct(Punct::Semicolon)?;
                StmtKind::Expr(e)
            }
        };
        Ok(Stmt { kind, loc })
    }

    fn declaration_statement(&mut self) -> PResult<StmtKind> {
        match self.declaration(false)? {
            ExternalDeclaration::Declaration(d) => Ok(StmtKind::Declaration(Box::new(d))),
            // `declaration(false)` never returns a definition.
            ExternalDeclaration::Function(_) => unreachable!(),
        }
    }

    /// Whether a declaration starts here rather than an expression. A
    /// basic type followed by `(` is a constructor call, and an identifier
    /// followed by an identifier is a declaration whose type is a
    /// structure name (the grammar's TYPE_NAME IDENTIFIER).
    fn is_declaration_start(&self) -> bool {
        match self.peek() {
            Some(Lexeme::Keyword(k)) => match k {
                Keyword::Const
                | Keyword::Attribute
                | Keyword::Varying
                | Keyword::Uniform
                | Keyword::Invariant
                | Keyword::Precision
                | Keyword::Lowp
                | Keyword::Mediump
                | Keyword::Highp
                | Keyword::Struct => true,
                _ if is_basic_type(k).is_some() => {
                    self.peek_at(1) != Some(Lexeme::Punct(Punct::LeftParen))
                }
                _ => false,
            },
            Some(Lexeme::Identifier) => self.peek_at(1) == Some(Lexeme::Identifier),
            _ => false,
        }
    }

    /// `condition`: an expression, or `fully_specified_type IDENTIFIER =
    /// initializer`.
    fn condition(&mut self) -> PResult<Condition> {
        if !self.is_declaration_start() {
            return Ok(Condition::Expr(self.expression()?));
        }
        let ty = self.fully_specified_type()?;
        let name = self.declared_name("an identifier")?;
        self.expect_punct(Punct::Equal)?;
        let initializer = self.assignment()?;
        Ok(Condition::Declaration {
            ty,
            name,
            initializer,
            var: VarId::NONE,
        })
    }

    // ---- Expressions ----------------------------------------------------

    /// `expression`: assignment expressions separated by `,`.
    fn expression(&mut self) -> PResult<Expr> {
        let first = self.assignment()?;
        if !self.is_punct(Punct::Comma) {
            return Ok(first);
        }
        let loc = first.loc;
        let mut list = Vec::from([first]);
        while self.eat_punct(Punct::Comma) {
            list.push(self.assignment()?);
        }
        self.node(ExprKind::Comma(list), loc)
    }

    /// `assignment_expression`. Its left side must be a
    /// `unary_expression`, so the unary expression is parsed first and the
    /// next token decides between an assignment and the rest of a
    /// conditional expression.
    fn assignment(&mut self) -> PResult<Expr> {
        let lhs = self.unary()?;
        let op = match self.peek() {
            Some(Lexeme::Punct(p)) => assign_op(p),
            _ => None,
        };
        let Some(op) = op else {
            return self.conditional_rest(lhs);
        };
        self.bump();
        let rhs = self.descend(|p| p.assignment())?;
        let loc = lhs.loc;
        self.node(ExprKind::Assign(op, Box::new(lhs), Box::new(rhs)), loc)
    }

    /// `conditional_expression` (`constant_expression`).
    fn conditional(&mut self) -> PResult<Expr> {
        let first = self.unary()?;
        self.conditional_rest(first)
    }

    fn conditional_rest(&mut self, first: Expr) -> PResult<Expr> {
        let condition = self.binary_chain(first)?;
        if !self.eat_punct(Punct::Question) {
            return Ok(condition);
        }
        let if_true = self.descend(|p| p.expression())?;
        self.expect_punct(Punct::Colon)?;
        let if_false = self.descend(|p| p.assignment())?;
        let loc = condition.loc;
        self.node(
            ExprKind::Conditional(Box::new(condition), Box::new(if_true), Box::new(if_false)),
            loc,
        )
    }

    /// The binary operator next, if any; a reserved one is an error.
    fn next_binary_op(&mut self) -> PResult<Option<(BinaryOp, u8)>> {
        match self.peek() {
            Some(Lexeme::Punct(p)) if is_reserved_operator(p) => Err(self.unexpected("")),
            Some(Lexeme::Punct(p)) => Ok(binary_op(p)),
            _ => Ok(None),
        }
    }

    /// The binary operators after `first`, by precedence climbing over an
    /// explicit stack (ruling E7): no recursion, and no nesting level.
    ///
    /// The stack holds the open chains, their precedences strictly rising
    /// from bottom to top. After each operand, the next operator's
    /// precedence `q` closes every open chain above `q` (the operand
    /// completes the top one, which becomes the operand of the one below),
    /// then extends the chain at `q` or opens one.
    fn binary_chain(&mut self, first: Expr) -> PResult<Expr> {
        let mut open: Vec<(u8, Chain, SourceLoc)> = Vec::new();
        let mut operand = first;
        loop {
            let next = self.next_binary_op()?;
            let q = next.map_or(0, |(_, prec)| prec);
            while open.last().is_some_and(|(prec, _, _)| *prec > q) {
                let (_, mut chain, loc) = open.pop().unwrap();
                chain.rest.last_mut().unwrap().operand = operand;
                operand = self.node(ExprKind::Binary(Box::new(chain)), loc)?;
            }
            let Some((op, prec)) = next else {
                return Ok(operand);
            };
            let loc = self.bump().loc;
            // The operand placeholder is replaced when the chain grows or
            // closes.
            let link = Link {
                op,
                loc,
                operand: Self::leaf(ExprKind::BoolConstant(false), loc),
            };
            match open.last_mut() {
                Some((top, chain, _)) if *top == prec => {
                    chain.rest.last_mut().unwrap().operand = operand;
                    chain.rest.push(link);
                }
                _ => {
                    let at = operand.loc;
                    let chain = Chain {
                        first: operand,
                        rest: Vec::from([link]),
                    };
                    open.push((prec, chain, at));
                }
            }
            operand = self.unary()?;
        }
    }

    /// `unary_expression`.
    fn unary(&mut self) -> PResult<Expr> {
        let op = match self.peek() {
            Some(Lexeme::Punct(Punct::Plus)) => UnaryOp::Plus,
            Some(Lexeme::Punct(Punct::Minus)) => UnaryOp::Minus,
            Some(Lexeme::Punct(Punct::Bang)) => UnaryOp::Not,
            Some(Lexeme::Punct(Punct::PlusPlus)) => UnaryOp::PreIncrement,
            Some(Lexeme::Punct(Punct::MinusMinus)) => UnaryOp::PreDecrement,
            Some(Lexeme::Punct(Punct::Tilde)) => return Err(self.unexpected("")),
            _ => return self.postfix(),
        };
        let loc = self.bump().loc;
        let operand = self.descend(|p| p.unary())?;
        self.node(ExprKind::Unary(op, Box::new(operand)), loc)
    }

    /// `postfix_expression`.
    fn postfix(&mut self) -> PResult<Expr> {
        let mut e = self.primary()?;
        loop {
            let loc = e.loc;
            let kind = match self.peek() {
                Some(Lexeme::Punct(Punct::LeftBracket)) => {
                    self.bump();
                    let index = self.descend(|p| p.expression())?;
                    self.expect_punct(Punct::RightBracket)?;
                    ExprKind::Index(Box::new(e), Box::new(index), IndexKind::Unchecked)
                }
                Some(Lexeme::Punct(Punct::Dot)) => {
                    self.bump();
                    let field = self.identifier("a field or swizzle name after '.'")?;
                    ExprKind::Field(Box::new(e), field)
                }
                Some(Lexeme::Punct(Punct::PlusPlus)) => {
                    self.bump();
                    ExprKind::Unary(UnaryOp::PostIncrement, Box::new(e))
                }
                Some(Lexeme::Punct(Punct::MinusMinus)) => {
                    self.bump();
                    ExprKind::Unary(UnaryOp::PostDecrement, Box::new(e))
                }
                _ => return Ok(e),
            };
            e = self.node(kind, loc)?;
        }
    }

    /// `primary_expression`, or a `function_call` (whose callee is an
    /// identifier or a constructor keyword; nothing else can be called).
    fn primary(&mut self) -> PResult<Expr> {
        let loc = self.loc();
        match self.peek() {
            Some(Lexeme::Identifier) => {
                let t = self.bump();
                let name = Name { sym: t.sym, loc };
                if self.is_punct(Punct::LeftParen) {
                    return self.call(Callee::Name(name), loc);
                }
                Ok(Self::leaf(ExprKind::Identifier(t.sym, VarId::NONE), loc))
            }
            Some(Lexeme::Keyword(Keyword::True)) => {
                self.bump();
                Ok(Self::leaf(ExprKind::BoolConstant(true), loc))
            }
            Some(Lexeme::Keyword(Keyword::False)) => {
                self.bump();
                Ok(Self::leaf(ExprKind::BoolConstant(false), loc))
            }
            Some(Lexeme::Keyword(k)) if is_basic_type(k).is_some_and(is_constructor) => {
                self.bump();
                if !self.is_punct(Punct::LeftParen) {
                    return Err(self.unexpected("'(' after a constructor's type"));
                }
                self.call(Callee::Constructor(is_basic_type(k).unwrap()), loc)
            }
            Some(Lexeme::Number) => {
                let t = self.bump();
                // lex::check accepted every number before parsing began.
                let kind = match lex::number(&self.symbols[t.sym]) {
                    Ok(Literal::Int(v)) => ExprKind::IntConstant(v),
                    Ok(Literal::Float(v)) => ExprKind::FloatConstant(v),
                    Err(why) => return Err(self.error(loc, why)),
                };
                Ok(Self::leaf(kind, loc))
            }
            Some(Lexeme::Punct(Punct::LeftParen)) => self.parenthesized(loc),
            _ => Err(self.unexpected("an expression")),
        }
    }

    /// `( expression )`. The parentheses are a level of their own.
    fn parenthesized(&mut self, loc: SourceLoc) -> PResult<Expr> {
        self.bump();
        let mut e = self.descend(|p| p.expression())?;
        self.expect_punct(Punct::RightParen)?;
        if usize::from(e.depth) + 1 > MAX_NESTING {
            return Err(self.too_deep(loc));
        }
        e.depth += 1;
        Ok(e)
    }

    /// After a callee, at `(`: the arguments and `)`. `f()` and `f(void)`
    /// have none.
    fn call(&mut self, callee: Callee, loc: SourceLoc) -> PResult<Expr> {
        self.bump();
        let mut args = Vec::new();
        if self.is_keyword(Keyword::Void)
            && self.peek_at(1) == Some(Lexeme::Punct(Punct::RightParen))
        {
            self.bump();
        } else if !self.is_punct(Punct::RightParen) {
            args = self.descend(|p| {
                let mut args = Vec::new();
                loop {
                    args.push(p.assignment()?);
                    if !p.eat_punct(Punct::Comma) {
                        return Ok(args);
                    }
                }
            })?;
        }
        self.expect_punct(Punct::RightParen)?;
        self.node(
            ExprKind::Call(Box::new(Call {
                callee,
                args,
                target: Target::Unresolved,
            })),
            loc,
        )
    }
}

#[cfg(test)]
#[path = "parse_tests.rs"]
pub(crate) mod tests;
