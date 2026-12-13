use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::*;
use crate::pp::preprocess;

/// Preprocesses and parses one source string.
fn compile(stage: Stage, src: &str) -> Result<TranslationUnit, String> {
    let mut diags = Diagnostics::new();
    let result = preprocess(stage, Version::V100, &[src], &mut diags)
        .and_then(|pp| parse(stage, pp.tokens, pp.symbols, &mut diags));
    assert_eq!(
        result.is_none(),
        diags.has_errors(),
        "parse returns None exactly when it reported an error:\n{}",
        diags.log()
    );
    result.ok_or_else(|| diags.log())
}

#[track_caller]
fn ok(src: &str) -> TranslationUnit {
    ok_in(Stage::Fragment, src)
}

#[track_caller]
fn ok_in(stage: Stage, src: &str) -> TranslationUnit {
    match compile(stage, src) {
        Ok(tu) => tu,
        Err(log) => panic!("expected {src:?} to parse, got:\n{log}"),
    }
}

/// The source must fail to parse; returns the log.
#[track_caller]
fn fails(src: &str) -> String {
    fails_in(Stage::Fragment, src)
}

#[track_caller]
fn fails_in(stage: Stage, src: &str) -> String {
    match compile(stage, src) {
        Ok(_) => panic!("expected {src:?} to fail to parse"),
        Err(log) => {
            assert!(log.starts_with("ERROR: "), "{log}");
            log
        }
    }
}

/// The statements of `main`'s body in `src`.
fn main_body(tu: &TranslationUnit) -> &[Stmt] {
    for d in &tu.decls {
        if let ExternalDeclaration::Function(f) = d {
            if &tu.symbols[f.prototype.name.sym] == "main" {
                return &f.body.stmts;
            }
        }
    }
    panic!("no main");
}

/// The initializer of the first declarator of the last global
/// declaration.
fn last_initializer(tu: &TranslationUnit) -> &Expr {
    match tu.decls.last() {
        Some(ExternalDeclaration::Declaration(Declaration {
            kind: DeclarationKind::Variables(v),
            ..
        })) => v.declarators[0]
            .initializer
            .as_deref()
            .expect("an initializer"),
        other => panic!("not a variable declaration: {other:?}"),
    }
}

/// GLSL ES 1.00.17 §3.7: the keywords.
const KEYWORDS: &[&str] = &[
    "attribute",
    "const",
    "uniform",
    "varying",
    "break",
    "continue",
    "do",
    "for",
    "while",
    "if",
    "else",
    "in",
    "out",
    "inout",
    "float",
    "int",
    "void",
    "bool",
    "true",
    "false",
    "lowp",
    "mediump",
    "highp",
    "precision",
    "invariant",
    "discard",
    "return",
    "mat2",
    "mat3",
    "mat4",
    "vec2",
    "vec3",
    "vec4",
    "ivec2",
    "ivec3",
    "ivec4",
    "bvec2",
    "bvec3",
    "bvec4",
    "sampler2D",
    "samplerCube",
    "struct",
];

/// §3.7: the keywords reserved for future use.
const RESERVED: &[&str] = &[
    "asm",
    "class",
    "union",
    "enum",
    "typedef",
    "template",
    "this",
    "packed",
    "goto",
    "switch",
    "default",
    "inline",
    "noinline",
    "volatile",
    "public",
    "static",
    "extern",
    "external",
    "interface",
    "flat",
    "long",
    "short",
    "double",
    "half",
    "fixed",
    "unsigned",
    "superp",
    "input",
    "output",
    "hvec2",
    "hvec3",
    "hvec4",
    "dvec2",
    "dvec3",
    "dvec4",
    "fvec2",
    "fvec3",
    "fvec4",
    "sampler1D",
    "sampler3D",
    "sampler1DShadow",
    "sampler2DShadow",
    "sampler2DRect",
    "sampler3DRect",
    "sampler2DRectShadow",
    "sizeof",
    "cast",
    "namespace",
    "using",
];

/// Keywords and reserved words of later GLSL and GLSL ES versions that
/// GLSL ES 1.00 neither defines nor reserves: ordinary identifiers here.
const LATER_KEYWORDS: &[&str] = &[
    "layout",
    "centroid",
    "smooth",
    "noperspective",
    "uint",
    "uvec2",
    "uvec3",
    "uvec4",
    "mat2x2",
    "mat2x3",
    "mat2x4",
    "mat3x2",
    "mat3x3",
    "mat3x4",
    "mat4x2",
    "mat4x3",
    "mat4x4",
    "dmat2",
    "case",
    "sample",
    "buffer",
    "shared",
    "patch",
    "coherent",
    "restrict",
    "readonly",
    "writeonly",
    "precise",
    "subroutine",
    "atomic_uint",
    "image2D",
    "samplerCubeShadow",
    "sampler2DArray",
    "sampler2DArrayShadow",
    "isampler2D",
    "usampler2D",
    "samplerBuffer",
    "resource",
    "row_major",
    "common",
    "partition",
    "active",
    "filter",
    "lowp_",
];

#[test]
fn keywords_per_version_1_00() {
    for word in LATER_KEYWORDS {
        // As a global, a local, a function, a parameter, a structure and
        // a field.
        ok(&format!(
            "precision mediump float;\nfloat {word} = 1.0;\n\
             struct S_{word} {{ float {word}; }};\n\
             float f_{word}(float {word}) {{ return {word}; }}\n\
             void main() {{ float {word} = 2.0; {word} = f_{word}({word}); }}\n"
        ));
        ok(&format!(
            "struct {word} {{ float x; }};\nvoid main() {{ {word} s; }}\n"
        ));
    }
    for word in KEYWORDS {
        let log = fails(&format!(
            "precision mediump float;\nvoid main() {{ float {word} = 1.0; }}\n"
        ));
        assert!(log.starts_with("ERROR: 0:2: "), "{word}: {log}");
    }
    for word in RESERVED {
        for src in [
            format!("precision mediump float;\nvoid main() {{ float {word} = 1.0; }}\n"),
            format!("precision mediump float;\nvoid main() {{ {word}; }}\n"),
            format!("{word}\n"),
        ] {
            let log = fails(&src);
            assert!(log.contains("reserved"), "{word}: {log}");
            assert!(log.contains(word), "{word}: {log}");
        }
    }
}

#[test]
fn reserved_identifiers() {
    // §3.8: no user-defined identifier may begin with gl_; §3.7:
    // identifiers containing __ are reserved.
    for src in [
        "float gl_Invalid = 1.0;",
        "void main() { float gl_x; }",
        "void gl_f() {}",
        "void gl_f();",
        "void f(float gl_p) {}",
        "struct gl_S { float a; };",
        "struct S { float gl_m; };",
        "void main() { for (int gl_i = 0; ; ) {} }",
        "void main() { while (bool gl_b = true) {} }",
        "float a__b;",
        "float __a;",
        "float a__;",
        "void main() { a__b; }",
    ] {
        let log = fails(src);
        assert!(log.contains("reserved"), "{src}: {log}");
    }
    // Built-ins are used, not declared, and `invariant` redeclares one
    // (§4.6.1).
    ok_in(
        Stage::Vertex,
        "invariant gl_Position;\nvoid main() { gl_Position = vec4(0.0); gl_PointSize = 1.0; }",
    );
    ok("void main() { gl_FragColor = gl_FragCoord; }");
    ok("float a_b; float _a; float a_; float _;");
}

/// The 13 reserved operators of dEQP's reserved_operators.test.
const RESERVED_OPERATORS: &[(&str, &str)] = &[
    ("operator_modulo", "value % 1;"),
    ("operator_bitwise_not", "value = ~value;"),
    ("operator_bitwise_shift_left", "value << 1;"),
    ("operator_bitwise_shift_right", "value >> 1;"),
    ("operator_bitwise_and", "value & 1;"),
    ("operator_bitwise_xor", "value ^ 1;"),
    ("operator_bitwise_or", "value | 1;"),
    ("operator_assign_modulo", "value %= 1;"),
    ("operator_assign_shift_left", "value <<= 1;"),
    ("operator_assign_shift_right", "value >>= 1;"),
    ("operator_assign_and", "value &= 1;"),
    ("operator_assign_xor", "value ^= 1;"),
    ("operator_assign_or", "value |= 1;"),
];

#[test]
fn reserved_operators_fail() {
    // All 26 corpus cases: each operator in both stages, in the corpus's
    // shader shape.
    let mut cases = 0;
    for (name, statement) in RESERVED_OPERATORS {
        for stage in [Stage::Vertex, Stage::Fragment] {
            let log = fails_in(
                stage,
                &format!(
                    "precision mediump float;\nprecision mediump int;\n\
                     void main()\n{{\n    int value = 100;\n    {statement}\n}}\n"
                ),
            );
            assert!(log.contains("reserved"), "{name}: {log}");
            assert!(log.starts_with("ERROR: 0:6: "), "{name}: {log}");
            cases += 1;
        }
    }
    assert_eq!(cases, 26);
    // The same operators fail anywhere an expression may appear.
    for op in ["%", "&", "|", "^", "<<", ">>"] {
        fails(&format!("const int a = 1 {op} 2;"));
    }
    fails("int a = ~1;");
}

#[test]
fn literal_forms() {
    // §4.1.3: decimal, octal, hexadecimal; no suffix.
    for (text, value) in [
        ("0", 0u32),
        ("7", 7),
        ("123", 123),
        ("00", 0),
        ("0777", 0o777),
        ("0x1F", 0x1f),
        ("0XaBc", 0xabc),
        ("0x0", 0),
        ("2147483647", 2_147_483_647),
        ("4294967295", u32::MAX),
        ("0xFFFFFFFF", u32::MAX),
        ("037777777777", u32::MAX),
    ] {
        let tu = ok(&format!("int a = {text};"));
        assert_eq!(
            last_initializer(&tu).kind,
            ExprKind::IntConstant(value),
            "{text}"
        );
    }
    // §4.1.4: fractional constants with an optional exponent, or digits
    // with an exponent; no suffix.
    for (text, value) in [
        ("1.0", 1.0f32),
        ("1.", 1.0),
        (".5", 0.5),
        ("0.25", 0.25),
        ("1e3", 1000.0),
        ("1E-3", 0.001),
        ("1.5e+2", 150.0),
        (".5e1", 5.0),
        ("2.e2", 200.0),
        ("00.5", 0.5),
        ("09.5", 9.5),
        ("1e-50", 0.0),
    ] {
        let tu = ok(&format!("float a = {text};"));
        assert_eq!(
            last_initializer(&tu).kind,
            ExprKind::FloatConstant(value),
            "{text}"
        );
    }
    let tu = ok("bool a = true; bool b = false;");
    assert_eq!(last_initializer(&tu).kind, ExprKind::BoolConstant(false));
    // A leading minus is an operator, not part of the constant.
    let tu = ok("int a = -1;");
    assert!(matches!(
        last_initializer(&tu).kind,
        ExprKind::Unary(UnaryOp::Minus, _)
    ));
    for bad in [
        "08",
        "09",
        "0778",
        "0x",
        "0X",
        "0x1G",
        "1f",
        "1.0f",
        "1.0F",
        "1u",
        "1U",
        "1l",
        "1e",
        "1e+",
        "1.0e",
        "1xyz",
        "1.0.0",
        "1..0",
        "0x1.0",
        "4294967296",
        "0x100000000",
        "1h",
        "1.5hf",
        "1_0",
    ] {
        let log = fails(&format!("float a = {bad};"));
        assert!(log.contains(bad), "{bad}: {log}");
    }
}

/// Runs `f` on a thread with `stack` bytes of stack, so a test shows the
/// parser's worst-case nesting fits in a known stack.
pub(crate) fn with_stack<T: Send + 'static>(
    stack: usize,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn nesting_limit_is_an_error() {
    let n = MAX_NESTING;
    assert_eq!(n, 64, "ruling E7");
    // Each shape with `levels` levels of nesting.
    type Shape = fn(usize) -> String;
    let shapes: &[(&str, Shape)] = &[
        // Expressions: each parenthesized expression, unary operator,
        // call or constructor, conditional, assignment, subscript and
        // field selection is a level. Binary operator chains and the
        // sequence operator are not (see operator_chains_are_not_nesting).
        ("parentheses", |k| {
            format!("float a = {}1.0{};", "(".repeat(k), ")".repeat(k))
        }),
        // `- ` with a space: `--` is one (decrement) token.
        ("unary operators", |k| {
            format!("float a = {}1.0;", "- ".repeat(k))
        }),
        ("right-nested assignments", |k| {
            format!("void main() {{ {}x; }}", "x = ".repeat(k))
        }),
        ("conditionals", |k| {
            format!("float a = {}1.0;", "true ? 1.0 : ".repeat(k))
        }),
        ("calls", |k| {
            format!("float a = {}1.0{};", "f(".repeat(k), ")".repeat(k))
        }),
        ("constructors", |k| {
            format!("float a = {}1.0{};", "float(".repeat(k), ")".repeat(k))
        }),
        ("subscripts", |k| format!("float a = b{};", "[0]".repeat(k))),
        ("field selections", |k| {
            format!("float a = b{};", ".x".repeat(k))
        }),
        // Parentheses around operator chains: only the parentheses count.
        ("parenthesized chains", |k| {
            format!(
                "float a = {}1.0{};",
                "(1.0 + 2.0 * ".repeat(k),
                ")".repeat(k)
            )
        }),
        // Statements: the function body is the first level, and each
        // statement inside it one more (a block's statements, a branch, a
        // loop body).
        ("blocks", |k| {
            format!("void main() {}{}", "{".repeat(k), "}".repeat(k))
        }),
        ("if statements", |k| {
            format!("void main() {{{} ; }}", " if (true)".repeat(k - 2))
        }),
        ("loops", |k| {
            format!("void main() {{{} ; }}", " while (true)".repeat(k - 2))
        }),
        // Structures: each structure specifier is a level.
        ("structures", |k| {
            format!("{} float x; {}", "struct { ".repeat(k), "} s;".repeat(k))
        }),
    ];
    for (name, shape) in shapes {
        let src = shape(n);
        let worst = src.clone();
        // The limit itself parses, on a 1 MiB stack in this unoptimized
        // build; one more level is an error that names the limit.
        let parsed = with_stack(1 << 20, move || {
            compile(Stage::Fragment, &worst).map(|_| ())
        });
        if let Err(log) = parsed {
            panic!("{name}: {n} levels should parse:\n{log}");
        }
        let over = shape(n + 1);
        let log = with_stack(1 << 20, move || fails(&over));
        assert!(log.contains("nest"), "{name}: {log}");
        assert!(log.contains("64"), "{name}: {log}");
        assert_eq!(log.lines().count(), 1, "{name}: {log}");
    }
    // Statement and expression nesting together.
    let both = format!(
        "void main() {}x = {}1.0{};{}",
        "{".repeat(n - 1),
        "(".repeat(n - 1),
        ")".repeat(n - 1),
        "}".repeat(n - 1)
    );
    with_stack(1 << 20, move || compile(Stage::Fragment, &both).map(|_| ()))
        .expect("statement and expression limits are separate");

    // Hostile 1 MiB shapes end in one compile error, without exhausting
    // the stack. An unoptimized build takes about 5 KB of stack per
    // expression level (parentheses), so the limit needs about 350 KB
    // here; optimized builds need a fifth of that.
    const MIB: usize = 1 << 20;
    for src in [
        "(".repeat(MIB),
        format!("float a = {}", "(".repeat(MIB)),
        format!("float a = {}1.0;", "- ".repeat(MIB / 2)),
        format!("float a = {}1.0;", "!".repeat(MIB)),
        format!("void main() {}", "{".repeat(MIB)),
        format!("void main() {{{}", " if (true)".repeat(MIB / 10)),
        format!("{}", "struct {".repeat(MIB / 8)),
        format!("float a = {}", "f(".repeat(MIB / 2)),
        format!("float a = b{};", "[0]".repeat(MIB / 3)),
        format!("void main() {{ {}x; }}", "x=".repeat(MIB / 2)),
        format!("float a = {}1.0;", "(1.0+".repeat(MIB / 5)),
    ] {
        let log = with_stack(1 << 20, move || fails(&src));
        assert_eq!(log.lines().count(), 1, "{log}");
    }
}

/// Ruling E7: binary operator chains, at every precedence level, the
/// sequence operator and `else if` chains are parsed iteratively. They
/// take no nesting level and no stack, however long they are.
#[test]
fn operator_chains_are_not_nesting() {
    // Run on a 256 KiB stack, in this unoptimized build.
    const STACK: usize = 256 << 10;
    let sum = with_stack(STACK, || {
        let tu = ok(&format!("float a = 1.0{};", " + 1.0".repeat(9_999)));
        match &last_initializer(&tu).kind {
            ExprKind::Binary(chain) => chain.rest.len(),
            other => panic!("{other:?}"),
        }
    });
    assert_eq!(sum, 9_999);

    // Every precedence level, repeated: each level is one chain whose
    // operands are the next level's chains.
    with_stack(STACK, || {
        let term = "a || b ^^ c && d == e < f + g * h";
        let tu = ok(&format!("bool x = {};", [term; 2_000].join(" || ")));
        let ExprKind::Binary(or) = &last_initializer(&tu).kind else {
            panic!()
        };
        assert_eq!(or.rest.len(), 2 * 2_000 - 1);
        assert!(or.rest.iter().all(|l| l.op == BinaryOp::LogicalOr));
    });

    let branches = with_stack(STACK, || {
        let tu = ok(&format!(
            "void main() {{ if (a) x = 0.0;{} else x = 2.0; }}",
            " else if (a) x = 1.0;".repeat(1_999)
        ));
        match &main_body(&tu)[0].kind {
            StmtKind::If {
                branches,
                else_branch,
            } => {
                assert!(else_branch.is_some());
                branches.len()
            }
            other => panic!("{other:?}"),
        }
    });
    assert_eq!(branches, 2_000);

    let commas = with_stack(STACK, || {
        let tu = ok(&format!("void main() {{ x{}; }}", ", x".repeat(9_999)));
        match &main_body(&tu)[0].kind {
            StmtKind::Expr(Expr {
                kind: ExprKind::Comma(list),
                ..
            }) => list.len(),
            other => panic!("{other:?}"),
        }
    });
    assert_eq!(commas, 10_000);

    // A 1 MiB chain, and a 1 MiB else-if chain, parse in the same stack.
    const MIB: usize = 1 << 20;
    with_stack(STACK, || {
        ok(&format!("float a = 1.0{};", "+1.0".repeat(MIB / 4)));
        ok(&format!(
            "void main() {{ if (a) ;{} }}",
            " else if (a) ;".repeat(MIB / 14)
        ));
    });
}

#[test]
fn grammar_productions() {
    // Every production of Chapter 9 in one shader.
    let tu = ok_in(
        Stage::Vertex,
        "precision highp float;
         precision mediump int;
         attribute vec4 pos;
         uniform mat4 mvp, m2[2];
         varying lowp vec2 uv;
         invariant varying mediump vec3 n;
         invariant uv;
         const float k = 1.0, k2 = 0.0;
         float k3[2], k4;
         struct Light { vec3 dir; float power[2]; } light, lights[3];
         struct { int a, b[2]; } anon;
         float;
         struct T { bvec2 b; };
         T t;
         float f(const in float a, out vec2 b, inout ivec3 c[2], float);
         float g(void);
         void h();
         float f(const in float a, out vec2 b, inout ivec3 c[2], float d) {
             b = vec2(a);
             return a;
         }
         float g(void) { return 1.0; }
         void h() {}
         void main() {
             float x = 1.0, y[4], z = x;
             int i;
             Light l = Light(vec3(1.0), y);
             {}
             { float s; }
             ;
             x = y[i] + l.dir.x * -k / +k - mvp[0][1];
             x += 1.0; x -= 1.0; x *= 2.0; x /= 2.0;
             i++; i--; ++i; --i;
             bool p = !(x < y[0]) && x > 0.0 || x <= 1.0 ^^ x >= 1.0;
             p = x == y[1] || x != y[2];
             x = p ? x : y[0];
             x = (x, y[1]);
             x = f(x, uv, t.b == bvec2(true) ? i : i, 0.0);
             if (p) x = 1.0;
             if (p) { x = 1.0; } else x = 2.0;
             if (p) float scoped = 1.0; else if (!p) ; else {}
             while (p) { break; }
             while (bool q = p) continue;
             do x += 1.0; while (x < 10.0);
             do { x += 1.0; } while (x < 10.0);
             for (;;) break;
             for (i = 0; i < 4; i++) {}
             for (int j = 0; j < 4; ++j) x += y[j];
             for (int j = 0; bool c = j < 4; j++) {}
             for (; i < 4;) ;
             gl_Position = mvp * pos;
             return;
         }",
    );
    assert_eq!(tu.decls.len(), 21);
    let body = main_body(&tu);
    // The `;` empty statement in the list is not kept.
    assert_eq!(body.len(), 33);
    assert!(matches!(&body[3].kind, StmtKind::Compound(b) if b.stmts.is_empty() && b.new_scope));
    match &body[body.len() - 1].kind {
        StmtKind::Return(None) => {}
        other => panic!("{other:?}"),
    }
    // A function body opens no scope of its own (the parameters' does).
    match &tu.decls[17] {
        ExternalDeclaration::Function(f) => {
            assert!(!f.body.new_scope);
            assert_eq!(f.prototype.params.len(), 4);
            assert_eq!(
                f.prototype.params[0].qualifier.as_ref().map(|q| q.kind),
                Some(Some(StorageQualifier::Const))
            );
            assert_eq!(
                f.prototype.params[2].direction,
                Some(ParameterDirection::InOut)
            );
            assert!(f.prototype.params[2].array_size.is_some());
            assert!(f.prototype.params[3].name.is_some());
        }
        other => panic!("{other:?}"),
    }
}

/// An expression's tree, spelled with explicit parentheses.
fn shape(tu: &TranslationUnit, e: &Expr) -> String {
    let sub = |e: &Expr| shape(tu, e);
    match &e.kind {
        ExprKind::Identifier(s, _) => String::from(&tu.symbols[*s]),
        ExprKind::IntConstant(v) => format!("{v}"),
        ExprKind::UintConstant(v) => format!("{v}u"),
        ExprKind::Length(a) => format!("{}.length()", sub(a)),
        ExprKind::FloatConstant(v) => format!("{v:?}"),
        ExprKind::BoolConstant(v) => format!("{v}"),
        ExprKind::Index(a, i, _) => format!("{}[{}]", sub(a), sub(i)),
        ExprKind::Field(a, n) => format!("{}.{}", sub(a), &tu.symbols[n.sym]),
        ExprKind::Call(c) => {
            let name = match c.callee {
                Callee::Name(n) => String::from(&tu.symbols[n.sym]),
                Callee::Constructor(t) => format!("{t:?}"),
            };
            let args: Vec<String> = c.args.iter().map(sub).collect();
            format!("{name}({})", args.join(", "))
        }
        ExprKind::Unary(op, a) => format!("({op:?} {})", sub(a)),
        ExprKind::Binary(chain) => {
            let mut out = sub(&chain.first);
            for link in &chain.rest {
                out = format!("({out} {:?} {})", link.op, sub(&link.operand));
            }
            out
        }
        ExprKind::Assign(op, a, b) => format!("({} {op:?}= {})", sub(a), sub(b)),
        ExprKind::Conditional(c, a, b) => format!("({} ? {} : {})", sub(c), sub(a), sub(b)),
        ExprKind::Comma(list) => {
            let mut out = sub(&list[0]);
            for e in &list[1..] {
                out = format!("({out}, {})", sub(e));
            }
            out
        }
    }
}

#[test]
fn expression_precedence_and_associativity() {
    // §5.1's table: the tree's shape, spelled with explicit parentheses.
    let check = |src: &str, expected: &str| {
        let tu = ok(&format!("void main() {{ {src}; }}"));
        match &main_body(&tu)[0].kind {
            StmtKind::Expr(e) => assert_eq!(shape(&tu, e), expected, "{src}"),
            other => panic!("{src}: {other:?}"),
        }
    };
    check("a + b * c", "(a Add (b Multiply c))");
    check("a - b - c", "((a Subtract b) Subtract c)");
    check("a / b * c", "((a Divide b) Multiply c)");
    check("a < b == c > d", "((a Less b) Equal (c Greater d))");
    check(
        "a || b ^^ c && d",
        "(a LogicalOr (b LogicalXor (c LogicalAnd d)))",
    );
    check("a = b = c", "(a Assign= (b Assign= c))");
    check("a += b ? c : d", "(a Add= (b ? c : d))");
    check("a ? b : c ? d : e", "(a ? b : (c ? d : e))");
    check("a ? b = c : d", "(a ? (b Assign= c) : d)");
    check("a, b, c", "((a, b), c)");
    check("-a.x[1]++", "(Minus (PostIncrement a.x[1]))");
    check("!-+a", "(Not (Minus (Plus a)))");
    check("++a--", "(PreIncrement (PostDecrement a))");
    check("f(a, b = c)[0].xy", "f(a, (b Assign= c))[0].xy");
    check(
        "vec2(1.0).x + float(i)",
        "(Vector(Float, 2)(1.0).x Add Vector(Float, 1)(i))",
    );
    check("f() + g(void)", "(f() Add g())");
    check("(a + b) * c", "((a Add b) Multiply c)");
    // A parenthesized expression is a unary expression, so it may be
    // assigned to syntactically (the semantic phase checks l-values).
    check("(a) = b", "(a Assign= b)");
}

#[test]
fn syntax_errors() {
    // Each invalid shader and a fragment of its first error.
    for (src, fragment) in [
        // Declarations.
        (
            "float",
            "unexpected end of input, expected an identifier or ';'",
        ),
        ("float a", "unexpected end of input, expected ',' or ';'"),
        ("float a b;", "unexpected 'b', expected ',' or ';'"),
        ("float a[];", "unexpected ']', expected an expression"),
        ("float a[2;", "unexpected ';', expected ']'"),
        // GLSL ES 1.00 has no array initializers.
        ("float a[2] = 1.0;", "unexpected '=', expected ',' or ';'"),
        (
            "float b, a[2] = 1.0;",
            "unexpected '=', expected ',' or ';'",
        ),
        ("float a = ;", "unexpected ';', expected an expression"),
        ("float a, ;", "unexpected ';', expected an identifier"),
        ("float a = 1.0,;", "unexpected ';', expected an identifier"),
        ("const;", "unexpected ';', expected a type"),
        ("lowp const float a;", "unexpected 'const', expected a type"),
        (
            "varying invariant vec4 v;",
            "unexpected 'invariant', expected a type",
        ),
        (
            "invariant uniform vec4 v;",
            "unexpected 'uniform', expected 'varying' after 'invariant'",
        ),
        (
            "invariant;",
            "unexpected ';', expected 'varying' after 'invariant'",
        ),
        (
            "invariant 1;",
            "unexpected '1', expected 'varying' after 'invariant'",
        ),
        (
            "uniform uniform float a;",
            "unexpected 'uniform', expected a type",
        ),
        ("highp lowp float a;", "unexpected 'lowp', expected a type"),
        (
            "precision float;",
            "unexpected 'float', expected a precision qualifier ('lowp', 'mediump' or 'highp')",
        ),
        ("precision highp;", "unexpected ';', expected a type"),
        (
            "precision highp float",
            "unexpected end of input, expected ';'",
        ),
        ("precision highp float a;", "unexpected 'a', expected ';'"),
        ("struct;", "unexpected ';', expected '{'"),
        ("struct S;", "unexpected ';', expected '{'"),
        ("struct S {};", "unexpected '}', expected a type"),
        (
            "struct S { float; };",
            "unexpected ';', expected a field name",
        ),
        (
            "struct S { float a };",
            "unexpected '}', expected ',' or ';'",
        ),
        (
            "struct S { float a = 1.0; };",
            "unexpected '=', expected ',' or ';'",
        ),
        (
            "struct S { float a; }",
            "unexpected end of input, expected an identifier or ';'",
        ),
        (
            "struct S { const float a; };",
            "unexpected 'const', expected a type",
        ),
        (
            "struct { float a; } s",
            "unexpected end of input, expected ',' or ';'",
        ),
        // Functions.
        ("void f(;", "unexpected ';', expected a type"),
        ("void f(float a,) {}", "unexpected ')', expected a type"),
        (
            "void f(float a float b) {}",
            "unexpected 'float', expected ',' or ')'",
        ),
        ("void f() {", "unexpected end of input, expected '}'"),
        ("void f() }", "unexpected '}', expected '{' or ';'"),
        ("void f()", "unexpected end of input, expected '{' or ';'"),
        ("void f(in in float a);", "unexpected 'in', expected a type"),
        (
            "void f(in const float a);",
            "unexpected 'const', expected a type",
        ),
        (
            "void f(float a[]);",
            "unexpected ']', expected an expression",
        ),
        ("void f() {} ;", "unexpected ';', expected a type"),
        (
            "void main() { void f() {} }",
            "unexpected '{', expected ';'",
        ),
        // Statements and expressions.
        ("void main() { x }", "unexpected '}', expected ';'"),
        (
            "void main() { x = ; }",
            "unexpected ';', expected an expression",
        ),
        (
            "void main() { = x; }",
            "unexpected '=', expected an expression",
        ),
        ("void main() { a + b = c; }", "unexpected '=', expected ';'"),
        (
            "void main() { f(a,); }",
            "unexpected ')', expected an expression",
        ),
        (
            "void main() { f(,a); }",
            "unexpected ',', expected an expression",
        ),
        (
            "void main() { f(void, a); }",
            "unexpected 'void', expected an expression",
        ),
        ("void main() { (a).f(); }", "unexpected '(', expected ';'"),
        ("void main() { a.f(); }", "unexpected '(', expected ';'"),
        ("void main() { a.1; }", "unexpected '.1', expected ';'"),
        (
            "void main() { a.float; }",
            "unexpected 'float', expected a field or swizzle name after '.'",
        ),
        (
            "void main() { a[]; }",
            "unexpected ']', expected an expression",
        ),
        ("void main() { a[1; }", "unexpected ';', expected ']'"),
        ("void main() { (a; }", "unexpected ';', expected ')'"),
        ("void main() { a); }", "unexpected ')', expected ';'"),
        ("void main() { float(1.0; }", "unexpected ';', expected ')'"),
        (
            "void main() { float; x; float x = float; }",
            "unexpected ';', expected '(' after a constructor's type",
        ),
        ("void main() { a ? b; }", "unexpected ';', expected ':'"),
        ("void main() { if a; }", "unexpected 'a', expected '('"),
        (
            "void main() { if (a) }",
            "unexpected '}', expected an expression",
        ),
        (
            "void main() { if (a) else b; }",
            "unexpected 'else', expected an expression",
        ),
        (
            "void main() { else b; }",
            "unexpected 'else', expected an expression",
        ),
        ("void main() { while a; }", "unexpected 'a', expected '('"),
        (
            "void main() { while (a) }",
            "unexpected '}', expected an expression",
        ),
        (
            "void main() { do a; while (b) }",
            "unexpected '}', expected ';'",
        ),
        ("void main() { do a; }", "unexpected '}', expected 'while'"),
        (
            "void main() { for (;) ; }",
            "unexpected ')', expected an expression",
        ),
        (
            "void main() { for (a; b) ; }",
            "unexpected ')', expected ';'",
        ),
        (
            "void main() { for (; ; ; ) ; }",
            "unexpected ';', expected an expression",
        ),
        (
            "void main() { for (int i = 0; i < 1; i++ ; }",
            "unexpected ';', expected ')'",
        ),
        (
            "void main() { while (bool c) ; }",
            "unexpected ')', expected '='",
        ),
        (
            "void main() { while (bool c) ; }",
            "unexpected ')', expected '='",
        ),
        (
            "void main() { return }",
            "unexpected '}', expected an expression",
        ),
        ("void main() { break }", "unexpected '}', expected ';'"),
        ("void main() { continue }", "unexpected '}', expected ';'"),
        ("void main() { discard }", "unexpected '}', expected ';'"),
        ("void main() { a++ ++ b; }", "unexpected 'b', expected ';'"),
        ("void main() { } }", "unexpected '}', expected a type"),
        (
            "void main() { x = .; }",
            "unexpected '.', expected an expression",
        ),
        (
            "void main() { :; }",
            "unexpected ':', expected an expression",
        ),
        (
            "void main() { {; }",
            "unexpected end of input, expected '}'",
        ),
        ("x = 1.0;", "unexpected '=', expected an identifier or ';'"),
        ("1.0;", "unexpected '1.0', expected a type"),
        ("{}", "unexpected '{', expected a type"),
        (";", "unexpected ';', expected a type"),
        ("*/", "unexpected '*', expected a type"),
    ] {
        let log = fails(src);
        let first = log.lines().next().unwrap();
        assert!(first.contains(fragment), "{src:?}: {first}");
    }
    // An empty shader parses (the semantic phase requires main).
    ok("");
    // The log names the offending token and its line.
    let log = fails("void main() {\n  float a\n  a = 1.0;\n}\n");
    assert!(log.starts_with("ERROR: 0:3: "), "{log}");
    assert!(log.contains("'a'"), "{log}");
    let log = fails("void main() {\n");
    assert!(log.contains("end of"), "{log}");
}

/// Chapter 9 lets `invariant` take a list (Task 2 review); the names are
/// existing variables (§4.6.1), built-ins included.
#[test]
fn invariant_lists() {
    let tu = ok_in(Stage::Vertex, "invariant gl_Position, gl_PointSize, v;");
    let ExternalDeclaration::Declaration(Declaration {
        kind: DeclarationKind::Variables(v),
        ..
    }) = &tu.decls[0]
    else {
        panic!()
    };
    assert!(matches!(v.head, DeclarationHead::Invariant(_)));
    let names: Vec<&str> = v
        .declarators
        .iter()
        .map(|d| &tu.symbols[d.name.sym])
        .collect();
    assert_eq!(names, ["gl_Position", "gl_PointSize", "v"]);
    for src in [
        "invariant a[2];",
        "invariant a, b[2];",
        "invariant a = 1.0;",
        "invariant a, b = 1.0;",
    ] {
        let log = fails(src);
        assert!(log.contains("§4.6.1"), "{src}: {log}");
        assert_eq!(log.lines().count(), 1, "{log}");
    }
    let log = fails("invariant a, ;");
    assert!(log.contains("expected an identifier"), "{log}");
    let log = fails("invariant a b;");
    assert!(log.contains("expected ',' or ';'"), "{log}");
}

#[test]
fn ast_keeps_positions_and_names() {
    let tu = ok("\n\nuniform  highp vec4 u_color;\nvoid main()\n{\n  gl_FragColor = u_color;\n}\n");
    let ExternalDeclaration::Declaration(d) = &tu.decls[0] else {
        panic!()
    };
    assert_eq!((d.loc.string, d.loc.line), (0, 3));
    let DeclarationKind::Variables(v) = &d.kind else {
        panic!()
    };
    let DeclarationHead::Type(t) = &v.head else {
        panic!()
    };
    assert_eq!(
        t.qualifier.as_ref().map(|q| q.kind),
        Some(Some(StorageQualifier::Uniform))
    );
    assert_eq!(t.ty.precision, Some(Precision::High));
    assert_eq!(t.ty.kind, TypeKind::Basic(BasicType::VEC4));
    assert_eq!(&tu.symbols[v.declarators[0].name.sym], "u_color");
    let stmt = &main_body(&tu)[0];
    assert_eq!(stmt.loc.line, 6);
    let StmtKind::Expr(e) = &stmt.kind else {
        panic!()
    };
    let ExprKind::Assign(AssignOp::Assign, lhs, _) = &e.kind else {
        panic!()
    };
    assert!(matches!(lhs.kind, ExprKind::Identifier(s, _) if &tu.symbols[s] == "gl_FragColor"));
    assert_eq!(tu.stage, Stage::Fragment);
}

// ---- GLSL ES 3.00 -------------------------------------------------------

/// Preprocesses and parses one GLSL ES 3.00 source string (the
/// `#version 300 es` line is added).
fn compile_300(stage: Stage, src: &str) -> Result<TranslationUnit, String> {
    let src = format!("#version 300 es\n{src}");
    let mut diags = Diagnostics::new();
    let result = preprocess(stage, Version::V300, &[src.as_str()], &mut diags).and_then(|pp| {
        assert_eq!(pp.version, Version::V300);
        parse_with(stage, pp.version, pp.tokens, pp.symbols, false, &mut diags)
    });
    assert_eq!(result.is_none(), diags.has_errors(), "{}", diags.log());
    result.ok_or_else(|| diags.log())
}

#[track_caller]
fn ok_300(src: &str) -> TranslationUnit {
    match compile_300(Stage::Fragment, src) {
        Ok(tu) => tu,
        Err(log) => panic!("expected {src:?} to parse, got:\n{log}"),
    }
}

#[track_caller]
fn fails_300(src: &str) -> String {
    match compile_300(Stage::Fragment, src) {
        Ok(_) => panic!("expected {src:?} to fail to parse"),
        Err(log) => log,
    }
}

/// The qualifier of the `i`th global declaration of variables.
fn global_qualifier(tu: &TranslationUnit, i: usize) -> &Qualifier {
    match &tu.decls[i] {
        ExternalDeclaration::Declaration(Declaration {
            kind: DeclarationKind::Variables(v),
            ..
        }) => match &v.head {
            DeclarationHead::Type(t) => t.qualifier.as_ref().expect("a qualifier"),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

#[test]
fn operators_of_3_00() {
    let check = |src: &str, expected: &str| {
        let tu = ok_300(&format!("void main() {{ {src}; }}"));
        match &main_body(&tu)[0].kind {
            StmtKind::Expr(e) => assert_eq!(shape(&tu, e), expected, "{src}"),
            other => panic!("{src}: {other:?}"),
        }
    };
    // §5.1: multiplicative, additive, shift, relational, equality, &, ^, |,
    // then the logical operators.
    check("a % b * c", "((a Modulo b) Multiply c)");
    check("a << b + c", "(a ShiftLeft (b Add c))");
    check("a < b >> c", "(a Less (b ShiftRight c))");
    check("a & b == c", "(a BitAnd (b Equal c))");
    check("a | b ^ c & d", "(a BitOr (b BitXor (c BitAnd d)))");
    check("a && b | c", "(a LogicalAnd (b BitOr c))");
    check("~a + 1u", "((BitNot a) Add 1u)");
    check("a %= b", "(a Modulo= b)");
    check("a <<= b >>= c", "(a ShiftLeft= (b ShiftRight= c))");
    check("a &= b ^= c |= d", "(a BitAnd= (b BitXor= (c BitOr= d)))");
    check("a.length() + 1", "(a.length() Add 1)");
    check("a.length", "a.length");
    // The same operators stay reserved in GLSL ES 1.00.
    assert!(fails("void main() { a % b; }").contains("operator '%' is reserved"));
    assert!(fails("void main() { ~a; }").contains("operator '~' is reserved"));
}

#[test]
fn qualifiers_of_3_00_and_their_order() {
    let tu = ok_300(
        "layout(location = 2) in vec4 a;\n\
         invariant smooth centroid out lowp float b;\n\
         flat in mediump int c;\n\
         layout(std140, row_major) uniform;\n\
         uniform float u;\n",
    );
    let q = global_qualifier(&tu, 0);
    assert_eq!(q.kind, Some(StorageQualifier::In));
    assert_eq!(q.layout.len(), 1);
    assert_eq!(&tu.symbols[q.layout[0].name.sym], "location");
    assert_eq!(q.layout[0].value, Some(2));
    let q = global_qualifier(&tu, 1);
    assert_eq!(q.kind, Some(StorageQualifier::Out));
    assert!(q.invariant && q.centroid);
    assert_eq!(q.interpolation, Some(Interpolation::Smooth));
    assert_eq!(
        global_qualifier(&tu, 2).interpolation,
        Some(Interpolation::Flat)
    );
    match &tu.decls[3] {
        ExternalDeclaration::Declaration(Declaration {
            kind: DeclarationKind::Default(q),
            ..
        }) => {
            assert_eq!(q.kind, Some(StorageQualifier::Uniform));
            assert_eq!(q.layout.len(), 2);
            assert_eq!(q.layout[1].value, None);
        }
        other => panic!("{other:?}"),
    }
    // §4.7: layout, invariant, interpolation, storage, then precision.
    for (src, message) in [
        (
            "smooth invariant out float x;",
            "'invariant' must come before 'smooth'",
        ),
        ("out smooth float x;", "'smooth' must come before 'out'"),
        (
            "invariant lowp out float x;",
            "precision qualifier must come after",
        ),
        ("lowp in float x;", "precision qualifier must come after"),
        ("in centroid float x;", "at most one storage qualifier"),
        (
            "flat smooth in float x;",
            "at most one interpolation qualifier",
        ),
        (
            "centroid float x;",
            "expected 'in' or 'out' after 'centroid'",
        ),
        ("flat float x;", "must be followed by a storage qualifier"),
        ("layout() uniform;", "expected a layout qualifier name"),
        (
            "layout(location = 1u) out vec4 x;",
            "must be a signed integer constant",
        ),
        (
            "layout(location = x) out vec4 x;",
            "expected an integer constant",
        ),
    ] {
        let log = fails_300(src);
        assert!(log.contains(message), "{src}: {log}");
    }
    // 1.00's qualifiers are reserved words in 3.00.
    assert!(fails_300("attribute vec4 a;").contains("reserved"));
}

#[test]
fn uniform_blocks() {
    let tu = ok_300(
        "uniform B { layout(row_major) mat4 m; uniform vec4 v[2], w; } b[3];\n\
         layout(std140) uniform C { float f; };\n",
    );
    let block = |i: usize| match &tu.decls[i] {
        ExternalDeclaration::Declaration(Declaration {
            kind: DeclarationKind::Block(b),
            ..
        }) => b,
        other => panic!("{other:?}"),
    };
    let b = block(0);
    assert_eq!(&tu.symbols[b.name.sym], "B");
    assert_eq!(b.members.len(), 2);
    assert_eq!(b.members[0].qualifier.as_ref().unwrap().kind, None);
    assert_eq!(b.members[1].declarators.len(), 2);
    assert!(b.members[1].declarators[0].array_size.is_some());
    assert_eq!(b.instance.map(|n| &tu.symbols[n.sym]), Some("b"));
    assert!(b.array_size.is_some());
    let c = block(1);
    assert!(c.instance.is_none() && c.qualifier.layout.len() == 1);
    for (src, message) in [
        ("uniform B { };", "expected a type"),
        ("in B { float f; };", "only uniform blocks"),
        (
            "uniform B { in float f; };",
            "only by layout qualifiers and 'uniform'",
        ),
        (
            "uniform B { struct S { float f; } s; };",
            "cannot declare a structure",
        ),
        (
            "uniform B { float f; } b",
            "expected an instance name or ';'",
        ),
    ] {
        let log = fails_300(src);
        assert!(log.contains(message), "{src}: {log}");
    }
}

#[test]
fn arrays_of_3_00() {
    let tu = ok_300(
        "float[3] a;\n\
         float b[] = float[](1.0, 2.0);\n\
         float[2] c = float[2](1.0, 2.0), d[2];\n\
         struct S { float[2] f; };\n\
         float[2] g(float[2] x) { return x; }\n\
         void main() { S[2] s = S[2](S(float[2](0.0, 1.0)), S(float[](2.0, 3.0))); \
         float e[2] = c; s[1].f[0] = e.length() > 0 ? 1.0 : 0.0; }\n",
    );
    let ExternalDeclaration::Declaration(Declaration {
        kind: DeclarationKind::Variables(v),
        ..
    }) = &tu.decls[1]
    else {
        panic!()
    };
    assert!(matches!(
        v.declarators[0].array_size,
        Some(ArraySize::Unsized(_))
    ));
    let init = v.declarators[0].initializer.as_deref().unwrap();
    let ExprKind::Call(call) = &init.kind else {
        panic!("{init:?}")
    };
    assert!(matches!(call.array_size, Some(ArraySize::Unsized(_))));
    let body = main_body(&tu);
    assert!(matches!(body[0].kind, StmtKind::Declaration(_)));
    assert!(matches!(body[2].kind, StmtKind::Expr(_)));
    // GLSL ES 1.00 has neither unsized arrays nor array initializers.
    assert!(fails("float a[] ;").contains("expected an expression"));
    assert!(fails("float a[2] = b;").contains("expected ',' or ';'"));
}

#[test]
fn switch_statements() {
    let tu = ok_300(
        "void main() { int x = 1; switch (x) { case 0: case 1 + 1: x++; break; \
         default: { x = 0; } } }",
    );
    let StmtKind::Switch { body, .. } = &main_body(&tu)[1].kind else {
        panic!()
    };
    assert!(body.new_scope);
    assert!(matches!(body.stmts[0].kind, StmtKind::Case(_)));
    assert!(matches!(body.stmts[1].kind, StmtKind::Case(_)));
    assert!(matches!(body.stmts[4].kind, StmtKind::Default));
    assert!(fails_300("void main() { switch (x) case 0: ; }").contains("expected '{'"));
    assert!(fails_300("void main() { switch (x) { case 0 } }").contains("expected ':'"));
}

#[test]
fn parameters_of_3_00() {
    let tu = ok_300("void f(const in highp float a, out vec2 b, inout int c[2]) {}");
    let ExternalDeclaration::Function(f) = &tu.decls[0] else {
        panic!()
    };
    let p = &f.prototype.params;
    assert_eq!(
        p[0].qualifier.as_ref().map(|q| q.kind),
        Some(Some(StorageQualifier::Const))
    );
    assert_eq!(p[0].direction, Some(ParameterDirection::In));
    assert_eq!(p[1].direction, Some(ParameterDirection::Out));
    assert!(p[2].array_size.is_some());
    assert!(fails_300("void f(uniform float a) {}").contains("expected a type"));
}
