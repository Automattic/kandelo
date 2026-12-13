use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::*;
use crate::Stage;
use crate::log::{Diagnostics, Severity};

fn run(stage: Stage, sources: &[&str]) -> (Option<Preprocessed>, Diagnostics) {
    let mut diags = Diagnostics::new();
    let tokens = preprocess(stage, Version::V100, sources, &mut diags);
    assert_eq!(
        tokens.is_none(),
        diags.has_errors(),
        "preprocess returns None exactly when it reported an error:\n{}",
        diags.log()
    );
    (tokens, diags)
}

fn spell(pp: &Preprocessed) -> String {
    pp.tokens
        .iter()
        .map(|t| &pp.symbols[t.sym])
        .collect::<Vec<_>>()
        .join(" ")
}

/// Preprocesses one fragment-shader string that must succeed; returns the
/// output tokens' spellings joined by spaces.
#[track_caller]
fn ok(src: &str) -> String {
    ok_in(Stage::Fragment, &[src])
}

#[track_caller]
fn ok_in(stage: Stage, sources: &[&str]) -> String {
    let (tokens, diags) = run(stage, sources);
    match tokens {
        Some(tokens) => spell(&tokens),
        None => panic!("expected success for {sources:?}, got:\n{}", diags.log()),
    }
}

/// Preprocesses one string that must fail; returns the info log.
#[track_caller]
fn fails(src: &str) -> String {
    fails_in(&[src])
}

#[track_caller]
fn fails_in(sources: &[&str]) -> String {
    let (tokens, diags) = run(Stage::Fragment, sources);
    if let Some(tokens) = tokens {
        panic!(
            "expected an error for {sources:?}, got tokens: {}",
            spell(&tokens)
        );
    }
    let log = diags.log();
    assert!(
        log.starts_with("ERROR: "),
        "the log leads with the error:\n{log}"
    );
    log
}

fn warnings(src: &str) -> usize {
    let (tokens, diags) = run(Stage::Fragment, &[src]);
    assert!(
        tokens.is_some(),
        "expected success for {src:?}:\n{}",
        diags.log()
    );
    diags
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count()
}

#[test]
fn version_must_be_100_and_first() {
    assert_eq!(ok("#version 100\nx"), "x");
    assert_eq!(ok("/* a */ // b\n  \t#version 100\nx"), "x");
    assert_eq!(
        ok_in(
            Stage::Vertex,
            &["/* only a comment */\n", "#version 100\nx"]
        ),
        "x"
    );
    for bad in [
        "#version 99\n",
        "#version 101\n",
        "#version 300 es\n",
        "#version 100 es\n",
        "#version 100 foobar\n",
        "#version\n",
        "#version 100.0\n",
        "#version foobar\n",
        "#define V 100\n#version V\n",
        "x\n#version 100\n",
        "#define FOO BAR\n#version 100\n",
        "#version 100\n#version 100\n",
    ] {
        fails(bad);
    }
    // The diagnostic names the string and line of the misplaced directive.
    assert!(fails("x\n#version 100\n").starts_with("ERROR: 0:2: "));
    assert!(fails_in(&["x\n", "#version 100\n"]).starts_with("ERROR: 1:1: "));
}

#[test]
fn predefined_macros() {
    // GL_FRAGMENT_PRECISION_HIGH: §4.5.4 "When defined, this macro is
    // available in both the vertex and fragment languages."
    for stage in [Stage::Vertex, Stage::Fragment] {
        assert_eq!(
            ok_in(stage, &["__VERSION__ GL_ES GL_FRAGMENT_PRECISION_HIGH"]),
            "100 1 1"
        );
    }
    assert_eq!(
        ok("__LINE__\n\n__LINE__\r\n__LINE__\r__LINE__\n\r__LINE__"),
        "1 3 4 5 6"
    );
    assert_eq!(
        ok_in(Stage::Vertex, &["__FILE__ __LINE__\n", "__FILE__ __LINE__"]),
        "0 1 1 1"
    );
    assert_eq!(ok("#line 10 5\n__LINE__ __FILE__"), "10 5");
    assert_eq!(
        ok("#define A 7\n#define B 3\n#line A B\n__LINE__ __FILE__"),
        "7 3"
    );
    // Later strings are numbered on from the #line string number; each
    // starts at line 1.
    assert_eq!(
        ok_in(Stage::Vertex, &["#line 10 5\nx\n", "__FILE__ __LINE__"]),
        "x 6 1"
    );
    // A #line ending its string numbers "the following line", the next
    // string's first.
    assert_eq!(
        ok_in(Stage::Vertex, &["#line 10 5\n", "__FILE__ __LINE__"]),
        "5 10"
    );
    // A replacement list's __LINE__ is the line the invocation ends on; an
    // argument's is its own line (dEQP predefined_macros.line_2).
    assert_eq!(ok("#define L __LINE__\nL\n\nL"), "2 4");
    assert_eq!(
        ok(
            "#define BBB __LINE__, /*\n */ __LINE__\n#define AAA(a,b) BBB, a, b\nAAA(__LINE__,\n__LINE__\n)"
        ),
        "6 , 6 , 4 , 5"
    );
    assert_eq!(
        ok(
            "#if defined(GL_ES) && defined __LINE__ && defined(__FILE__) && defined(__VERSION__)\nyes\n#endif"
        ),
        "yes"
    );
    // The one extension exposed (plan ruling F4) defines its macro to 1;
    // no other extension macro is defined.
    assert_eq!(
        ok("#if GL_OES_standard_derivatives == 1\nyes\n#endif\nend"),
        "yes end"
    );
    assert_eq!(
        ok("#ifdef GL_EXT_shader_texture_lod\nyes\n#endif\nend"),
        "end"
    );
}

#[test]
fn no_line_continuation() {
    // `\` is outside the character set (§3.1) and does not join lines: the
    // directive ends at the new-line, and the next line is ordinary text.
    assert_eq!(ok("#define A 1 \\\nB"), "B");
    let log = fails("#define A 1 \\\n+ 2\nA");
    assert!(log.contains('\\'), "{log}");
    fails("float a; \\\nfloat b;");
}

#[test]
fn reserved_macro_names_fail() {
    for bad in [
        "#define GL_FOO 1\n",
        "#define GL_ES 2\n",
        "#define GL_FRAGMENT_PRECISION_HIGH 0\n",
        "#undef GL_ES\n",
        "#undef GL_FRAGMENT_PRECISION_HIGH\n",
        "#define __LINE__ 1\n",
        "#undef __LINE__\n",
        "#undef __FILE__\n",
        "#undef __VERSION__\n",
    ] {
        fails(bad);
    }
    // `defined` is not reserved; outside #if it is an ordinary macro,
    // inside one the operator still wins.
    assert_eq!(ok("#define defined 1\ndefined"), "1");
    assert_eq!(ok("#define defined 0\n#if defined defined\nx\n#endif"), "x");
    // `__` names are reserved for future predefined macros (§3.4), which
    // dEQP's basic.identifier_with_double_underscore requires to compile:
    // defining one warns.
    assert_eq!(warnings("#define __FOO 1\n__FOO"), 1);
    assert_eq!(warnings("#define a__b 1\n"), 1);
    assert_eq!(
        warnings("#define GL 1\n#define GLX_A 1\n#define gl_A 1\n"),
        0
    );
    // A parameter may be named like a predefined macro (dEQP
    // definitions.define_value_and_function).
    assert_eq!(ok("#define F(__LINE__, b) __LINE__+b\nF(7, 8)"), "7 + 8");
    // Undefining a name that is not defined is not an error.
    assert_eq!(ok("#undef GL_UNKNOWN\n#undef nothing\nx"), "x");
}

/// Whether `#if expr` takes its group, after the directives in `defs`.
#[track_caller]
fn if_true(defs: &str, expr: &str) -> bool {
    let out = ok(&format!("{defs}#if {expr}\nyes\n#else\nno\n#endif\n"));
    match out.as_str() {
        "yes" => true,
        "no" => false,
        other => panic!("#if {expr}: unexpected output {other:?}"),
    }
}

#[test]
fn if_expression_semantics() {
    for expr in [
        "1",
        "1 + 2 * 3 == 7",
        "(1 + 2) * 3 == 9",
        "-1 < 0",
        "~0 == -1",
        "!0",
        "!!5 == 1",
        "7 / 2 == 3",
        "-7 / 2 == -3",
        "7 % 3 == 1",
        "1 << 4 == 16",
        "-16 >> 2 == -4",
        "0x10 == 16",
        "0XfF == 255",
        "010 == 8",
        "1 && 2",
        "0 || 3",
        "(5 & 3) == 1",
        "(5 | 3) == 7",
        "(5 ^ 3) == 6",
        "(8 | 3 ^ 2) == 9",
        "(8 & 3 != 2) == 0",
        "(8 >= 3 << 2) == 0",
        "(8 % - 2) == 0",
        "(8 * ~ 2) == -24",
        "2147483647 + 1 == -2147483647 - 1",
        "- - - - - 1 + + + + + +1 == 0",
    ] {
        assert!(if_true("", expr), "#if {expr}");
    }
    for expr in ["0", "1 - 1", "(0 || 4 && 0)", "0 && 3 | 2", "3 < 2"] {
        assert!(!if_true("", expr), "#if {expr}");
    }
    // `defined`, in both forms, and from a macro's replacement list (dEQP
    // conditional_inclusion.basic_2).
    assert!(if_true(
        "#define A\n",
        "defined A && defined(A) && defined ( A )"
    ));
    assert!(if_true("#define A\n#undef A\n", "!defined A"));
    assert!(if_true("#define D defined(X)\n", "!D"));
    assert!(if_true("#define X\n#define D defined X\n", "D"));
    // Short circuit: an operand that is not evaluated may name undefined
    // identifiers and divide by zero (§3.4).
    assert!(!if_true("", "0 && UNDEFINED"));
    assert!(if_true("", "1 || UNDEFINED"));
    assert!(!if_true("", "0 && (1 / 0)"));
    assert!(if_true("", "1 || 1 % 0"));
    // Errors: undefined identifiers, division by zero, non-integers and
    // anything that is not an expression of §3.4's operators.
    for expr in [
        "UNDEFINED",
        "-UNDEFINED",
        "1 && UNDEFINED",
        "0 || UNDEFINED",
        "1 / 0",
        "1 % 0",
        "1.0",
        "1e2",
        "1 ? 2 : 3",
        "1 2",
        "(4)(4)",
        "(1",
        "1)",
        "",
        "!",
        "3 + 4 +",
        "4 * * 4",
        "defined",
        "defined(",
        "defined()",
        "defined(A",
        "defined((A))",
        "defined 1",
        "+ ++1",
        "1 = 1",
        "1 , 2",
        "99999999999",
        "1 << 32",
        "1 >> -1",
    ] {
        let log = fails(&format!("#define A 1\n#if {expr}\n#endif\n"));
        assert!(log.starts_with("ERROR: 0:2: "), "#if {expr}: {log}");
    }
    // A macro that expands to itself is not replaced again, so it is an
    // undefined identifier in #if.
    fails("#define A A\n#if A\n#endif\n");
    // #elif after a taken group is not evaluated (C++ [cpp.cond]).
    assert_eq!(ok("#if 1\nyes\n#elif UNDEFINED\nno\n#endif"), "yes");
}

#[test]
fn expansion_limits_are_errors() {
    // Self and mutual recursion end: a macro is not replaced inside its own
    // replacement (C++ [cpp.rescan]).
    assert_eq!(ok("#define A A\nA"), "A");
    assert_eq!(ok("#define A B\n#define B A\nA B"), "A B");
    assert_eq!(ok("#define F(x) F(x)\nF(1)"), "F ( 1 )");
    assert_eq!(ok("#define F(a, b) F(b, a)\nF(1, 2)"), "F ( 2 , 1 )");

    // A chain of distinct macros: depth 64 expands, depth 65 fails.
    let chain = |n: usize| {
        let mut s = String::new();
        for i in 0..n {
            s.push_str(&format!("#define M{i} M{}\n", i + 1));
        }
        s.push_str("M0\n");
        s
    };
    assert_eq!(
        ok(&chain(MAX_MACRO_EXPANSION_DEPTH)),
        format!("M{MAX_MACRO_EXPANSION_DEPTH}")
    );
    let log = fails(&chain(MAX_MACRO_EXPANSION_DEPTH + 1));
    assert!(log.contains("depth"), "{log}");

    // Nested invocations in arguments count towards the same depth.
    let nested = |n: usize| format!("#define F(x) x\n{}1{}", "F(".repeat(n), ")".repeat(n));
    assert_eq!(ok(&nested(MAX_MACRO_EXPANSION_DEPTH)), "1");
    fails(&nested(MAX_MACRO_EXPANSION_DEPTH + 1));

    // Exponential growth stops at the expanded-token limit.
    let mut doubling = String::from("#define A0 x x\n");
    for i in 1..=20 {
        doubling.push_str(&format!("#define A{i} A{} A{}\n", i - 1, i - 1));
    }
    doubling.push_str("A20\n");
    let log = fails(&doubling);
    assert!(log.contains("tokens"), "{log}");
    let (_, diags) = run(Stage::Fragment, &[&doubling]);
    assert_eq!(
        diags.iter().count(),
        1,
        "one error, then the preprocessor stops"
    );

    // #if nesting: 64 levels are allowed, 65 fail.
    let nest = |n: usize| format!("{}x\n{}", "#if 1\n".repeat(n), "#endif\n".repeat(n));
    assert_eq!(ok(&nest(MAX_CONDITIONAL_NESTING)), "x");
    let log = fails(&nest(MAX_CONDITIONAL_NESTING + 1));
    assert!(log.contains("nest"), "{log}");

    // A 1 MiB source string: ordinary text preprocesses; hostile shapes end
    // in one compile error, without exhausting the stack or looping.
    const MIB: usize = 1 << 20;
    let plain = "x ".repeat(MIB / 2);
    let (tokens, _) = run(Stage::Fragment, &[&plain]);
    assert_eq!(
        tokens.expect("plain text preprocesses").tokens.len(),
        MIB / 2
    );
    fails(&format!(
        "#if {}1{}\n#endif\n",
        "(".repeat(MIB / 2),
        ")".repeat(MIB / 2)
    ));
    fails(&format!("#if {}1\n#endif\n", "! ".repeat(MIB / 2)));
    fails(&"#if 1\n".repeat(MIB / 6));
    fails(&format!("#define F(x) x\n{}", "F(".repeat(MIB / 2)));
    let log = fails(&"@".repeat(MIB));
    assert!(
        log.lines().count() <= crate::log::MAX_DIAGNOSTICS + 1,
        "the log is bounded"
    );

    // Function-like replacement that multiplies its argument: the
    // substituted output is charged to the budget before it is built, so
    // ~2 KB of source cannot allocate 10^8 tokens (Task 1 review).
    let multiply = format!(
        "#define A(x) {}\n#define B(x) {}\nB(A(A(A(A(A(1))))))\n",
        "x ".repeat(10),
        "x ".repeat(1000)
    );
    let log = fails(&multiply);
    assert!(log.contains("tokens"), "{log}");
    // A 1 MiB identifier copied by nested replacement: a token holds a
    // symbol, not its text, so each copy costs one token of the budget.
    let copy = format!(
        "#define F(x) x x x x x x x x x x\nF(F(F(F(F(F(F({})))))))\n",
        "y".repeat(MIB)
    );
    let log = fails(&copy);
    assert!(log.contains("tokens"), "{log}");
    assert!(log.len() < 400, "{log}");
}

#[test]
fn extension_require_fails_enable_warns() {
    // An extension not supported: require fails, the others warn.
    let ext = "GL_EXT_shader_texture_lod";
    fails(&format!("#extension {ext} : require\n"));
    assert_eq!(warnings(&format!("#extension {ext} : enable\n")), 1);
    assert_eq!(warnings(&format!("#extension {ext} : warn\n")), 1);
    assert_eq!(warnings(&format!("#extension {ext} : disable\n")), 1);
    // The supported one (plan ruling F4) takes every behavior silently.
    for behavior in ["require", "enable", "warn", "disable"] {
        let directive = format!("#extension GL_OES_standard_derivatives : {behavior}\n");
        assert_eq!(warnings(&directive), 0, "{behavior}");
    }
    fails("#extension all : require\n");
    fails("#extension all : enable\n");
    assert_eq!(
        warnings("#extension all : warn\n#extension all : disable\n"),
        0
    );
    for bad in [
        "#extension\n",
        "#extension all\n",
        "#extension all ;\n",
        "#extension all :\n",
        "#extension all : WARN\n",
        "#extension 2 : all\n",
        "#extension all : warn extra\n",
        "#extension all\u{a4} : warn\n",
        "#extension all : war\u{a4}n\n",
        // Before any non-preprocessor token (§3.4).
        "x\n#extension all : warn\n",
    ] {
        fails(bad);
    }
    // No macro expansion on #extension lines (§3.4; dEQP
    // extensions.macro_exp).
    assert_eq!(warnings("#define warn enable\n#extension all : warn\n"), 0);
}

#[test]
fn macro_definitions_and_invocations() {
    assert_eq!(ok("#define E\n[E]"), "[ ]");
    assert_eq!(
        ok("#define F(a) a\n#define G() g\nF(1) F() G() F (2) F"),
        "1 g 2 F"
    );
    assert_eq!(ok("#define F(a, b) (a b)\nF(, x) F(y, )"), "( x ) ( y )");
    // Only parentheses group commas.
    assert_eq!(ok("#define F(a, b) a b\nF((1, 2), [3])"), "( 1 , 2 ) [ 3 ]");
    fails("#define F(a, b) a b\nF((1, 2), [3, 4])");
    assert_eq!(
        ok("#define FOO(a, b) (1 a 9) b 2\nFOO(+, *)"),
        "( 1 + 9 ) * 2"
    );
    assert_eq!(ok("#define F(A) A\n#define A 2\nF(A - 1)"), "2 - 1");
    // Arguments may span lines.
    assert_eq!(ok("#define F(a, b) a b\nF(1,\n2\n)"), "1 2");
    // A function-like macro's name followed by something else is left.
    assert_eq!(ok("#define F(a) a\n#define G F\nG(3)"), "3");
    for bad in [
        "#define F(a, b) a\nF(1)",
        "#define F(a, b) a\nF()",
        "#define F(a, b) a\nF(1, 2, 3)",
        "#define F() a\nF(1)",
        "#define F(a) a\nF((1)",
        "#define F(a, a) a\n",
        "#define F(a b) a\n",
        "#define F(a + b) a\n",
        "#define F(, a) a\n",
        "#define F(a,) a\n",
        "#define F(\n",
        "#define F(a\n",
        "#define\n",
        "#define 123 321\n",
        "#undef 123\n",
        "#undef foo.bar\n",
        "#undef A B\n",
    ] {
        fails(bad);
    }
    // Redefinition must be identical: same parameters, same tokens, same
    // white-space separation (comments count as white space).
    assert_eq!(
        ok("#define A (x - 1)\n#define A  (x  /* c */ -\t1)\nA"),
        "( x - 1 )"
    );
    assert_eq!(
        ok("#define F(a,b) (a  +b)\n#define F( a, b )(a /*\n*/ +b)\nF(1,2)"),
        "( 1 + 2 )"
    );
    for bad in [
        "#define A (x - 1)\n#define A (x- 1)\n",
        "#define A (x - 1)\n#define A (x + 1)\n",
        "#define A 1\n#define A 1.0\n",
        "#define A 1\n#define A() 1\n",
        "#define F(a,b) a+b\n#define F(A,b) A+b\n",
        "#define F(a,b) a+b\n#define F(a,b,c) a+b\n",
    ] {
        fails(bad);
    }
    assert_eq!(ok("#define A 1\n#undef A\n#define A 2\nA"), "2");
}

#[test]
fn directives_comments_and_characters() {
    // Null directives, directive names after comments, # after a comment.
    assert_eq!(
        ok("#\n  # // c\n/* c */ # /* */\n#/* c */define /* c */ A 1\nA"),
        "1"
    );
    // # must begin its line (after white space).
    fails("x # define A 1\n");
    fails("#defin A\n");
    fails("#123\n");
    // A comment is one space and keeps its new-lines.
    assert_eq!(ok("a/* x */b /* y\n */ __LINE__ // z\n__LINE__"), "a b 2 3");
    assert_eq!(ok("/*/ hidden /*/ shown /**/"), "shown");
    fails("/* unterminated");
    fails("#extension all : warn /* unterminated");
    // Tokens may span source strings, which are concatenated as is (§3.2).
    assert_eq!(ok_in(Stage::Vertex, &["flo", "at x;"]), "float x ;");
    // Maximal munch, and pp-numbers that later phases reject (issue 10.15).
    assert_eq!(
        ok("a<<=b>>c+++d ^^ e 1e 1xyz .5 1.0e-3 0x1F"),
        "a <<= b >> c ++ + d ^^ e 1e 1xyz .5 1.0e-3 0x1F"
    );
    assert_eq!(ok("#define e +1\n1e"), "1e");
    // Characters outside the set are errors where they would reach the
    // parser, not in skipped groups or ignored pragmas.
    fails("float a@;");
    fails("int \u{a4};");
    fails("\"str\"");
    assert_eq!(
        ok("#if 0\n@ \u{a4} \"\n#endif\n#pragma \u{a4}\u{a4}\u{bd}\nx"),
        "x"
    );
    // #pragma lines are not macro expanded and are otherwise ignored.
    assert_eq!(
        ok("#define off INVALID\n#pragma debug(off)\n#pragma\n#pragma STDGL invariant(all)\nx"),
        "x"
    );
    // #error reports its tokens.
    let log = fails("#define AAA asdf\n#error 1 * AAA /* c */\n");
    assert!(log.contains("1 * AAA"), "{log}");
    fails("#error\n");
}

#[test]
fn conditional_directive_errors() {
    assert_eq!(
        ok("#if 0\n#if UNDEFINED garbage\n#bogus\n#else x\n#endif\n#elif 1\ny\n#endif"),
        "y"
    );
    assert_eq!(ok("#ifndef A\na\n#elif 1\nb\n#endif"), "a");
    assert_eq!(ok("#if 0\na\n#elif 0\nb\n#else\nc\n#endif"), "c");
    for bad in [
        "#if\n#endif\n",
        "#ifdef\n#endif\n",
        "#ifndef\n#endif\n",
        "#ifdef 1\n#endif\n",
        "#ifdef A B\n#endif\n",
        "#ifndef A ,,\n#endif\n",
        "#if 1\n",
        "#if 0\n#else\n",
        "#if 1\n#if 1\n#endif\n",
        "#else\n#endif\n",
        "#elif 1\n#endif\n",
        "#endif\n",
        "#if 1\n#else\n#else\n#endif\n",
        "#if 0\n#else\n#elif 1\n#endif\n",
        "#if 1\n#else foobar\n#endif\n",
        "#if 1\n#endif foobar\n",
        "#line\n",
        "#line foobar\n",
        "#line 22 1.234\n",
        "#line 233 10 2\n",
        "#line -1\n",
    ] {
        fails(bad);
    }
}

#[test]
fn warnings_do_not_truncate_output() {
    // 150 warnings (more than the log keeps) before a valid shader: the
    // output is complete and the compile succeeds (Task 1 review).
    let mut src = String::new();
    for i in 0..150 {
        src.push_str(&format!("#extension GL_X{i} : enable\n"));
    }
    src.push_str("void main() { x; }\n");
    let (tokens, diags) = run(Stage::Fragment, &[&src]);
    let log = diags.log();
    assert_eq!(
        spell(&tokens.expect("warnings are not errors")),
        "void main ( ) { x ; }"
    );
    assert!(!log.contains("ERROR"), "{log}");
    let warnings = log.lines().filter(|l| l.starts_with("WARNING: ")).count();
    assert_eq!(
        warnings,
        crate::log::MAX_DIAGNOSTICS + 1,
        "the kept warnings, then one note for the rest:\n{log}"
    );
    assert!(
        log.ends_with("50 more warnings were not recorded\n"),
        "{log}"
    );
}

#[test]
fn errors_stop_at_the_cap() {
    let log = fails(&"@ ".repeat(500));
    let errors = log.lines().filter(|l| l.starts_with("ERROR: ")).count();
    // The compiler stops once the log holds the cap's worth of errors.
    assert_eq!(errors, crate::log::MAX_DIAGNOSTICS, "{log}");
    assert_eq!(log.lines().count(), errors, "{log}");
}

#[test]
fn quoted_token_text_is_capped() {
    // A diagnostic quotes at most 64 bytes of a token's spelling, so a
    // hostile log stays bounded (Task 1 review).
    let long = "z".repeat(10_000);
    for src in [
        format!("#if {long}\n#endif\n"),
        format!("#ifdef A {long}\n#endif\n"),
        format!("#undef A {long}\n"),
        format!("#extension {long} : require\n"),
        format!("#version {long}\n"),
        format!("#line 1 2 {long}\n"),
    ] {
        let log = fails(&src);
        assert!(log.len() < 400, "{log}");
        assert!(log.contains(&format!("{}...", "z".repeat(64))), "{log}");
    }
}

#[test]
fn pragmas_and_extensions_are_recorded() {
    // Ruling E6: the semantic phase gets the pragma state and the
    // #extension directives, with their positions.
    let (pp, _) = run(
        Stage::Vertex,
        &[
            "#extension all : warn\n#extension GL_OES_foo : enable\n#pragma STDGL invariant(all)\n\
           float a;\n#pragma optimize(off)\n#pragma debug(on)\n#pragma optimize(maybe)\n\
           #pragma STDGL other\n#pragma whatever\n#if 0\n#pragma debug(off)\n#endif\n",
        ],
    );
    let pp = pp.expect("compiles");
    let kinds: Vec<_> = pp
        .pragmas
        .iter()
        .map(|p| (p.kind, p.token_index, p.loc.line))
        .collect();
    assert_eq!(
        kinds,
        [
            (PragmaKind::InvariantAll, 0, 3),
            (PragmaKind::Optimize(false), 3, 5),
            (PragmaKind::Debug(true), 3, 6),
        ]
    );
    let exts: Vec<_> = pp
        .extensions
        .iter()
        .map(|e| (&pp.symbols[e.name], e.behavior))
        .collect();
    assert_eq!(
        exts,
        [
            ("all", ExtensionBehavior::Warn),
            ("GL_OES_foo", ExtensionBehavior::Enable),
        ]
    );
}

#[test]
fn token_storage_is_bounded() {
    // Ruling E6: tokens own no heap memory (Token is Copy), so token
    // storage is a fixed number of bytes per token plus the interned
    // spellings, each held once.
    const MIB: usize = 1 << 20;
    let mut distinct = String::new();
    let mut i = 0;
    while distinct.len() < MIB - 16 {
        distinct.push_str(&format!("v{i} "));
        i += 1;
    }
    for src in [
        ";".repeat(MIB),
        "x ".repeat(MIB / 2),
        "x".repeat(MIB),
        distinct,
    ] {
        let (pp, _) = run(Stage::Fragment, &[&src]);
        let pp = pp.expect("preprocesses");
        let bytes = pp.tokens.len() * core::mem::size_of::<Token>() + pp.symbols.heap_bytes();
        let per_source_byte = bytes as f64 / src.len() as f64;
        assert!(
            per_source_byte <= 17.0,
            "{} tokens: {bytes} bytes, {per_source_byte:.1} per source byte",
            pp.tokens.len()
        );
    }
}

/// Task 2 review: the expansion budget saturates. On the 32-bit guest a
/// substituted length can reach `u32::MAX`, and adding it after an
/// earlier charge must not wrap past the check.
#[test]
fn expansion_budget_saturates() {
    let mut diags = Diagnostics::new();
    let sources = [""];
    let mut pp = Preprocessor::new(&sources, Version::V100, &mut diags);
    let loc = SourceLoc::default();
    assert!(pp.count_expanded(5, loc));
    assert!(!pp.count_expanded(usize::MAX, loc));
    assert!(!pp.count_expanded(usize::MAX, loc));
    drop(pp);
    assert!(diags.has_errors());
    assert!(diags.log().contains("macro expansion produced more than"));
}

/// Task 2 review: every body token of an invocation is charged, an empty
/// argument's references included, so many invocations of a long macro
/// with empty arguments exhaust the budget instead of costing quadratic
/// time.
#[test]
fn empty_arguments_are_charged() {
    let body = "x ".repeat(1000);
    let log = fails(&format!(
        "#define F(x) {body}\n{}\n",
        "F() ".repeat(MAX_EXPANDED_TOKENS / 1000 + 1)
    ));
    assert!(log.contains("macro expansion produced more than"), "{log}");
    // Below the budget the same shape expands to nothing.
    assert_eq!(ok(&format!("#define F(x) {body}\nF() F()\n")), "");
}

/// Task 2 review: `#define` finds each parameter once, so a macro with
/// many parameters and a long body is linear to define and invoke.
#[test]
fn many_parameters_are_linear() {
    let n = 60_000;
    let params: Vec<String> = (0..n).map(|i| format!("p{i}")).collect();
    let src = format!(
        "#define F({}) {}\nF({})\n",
        params.join(","),
        params.join(" "),
        (0..n).map(|_| "1").collect::<Vec<_>>().join(",")
    );
    let start = std::time::Instant::now();
    let out = ok(&src);
    assert_eq!(out.split(' ').count(), n);
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

/// Preprocesses for an OpenGL ES 3.0 context, which accepts
/// `#version 300 es`; returns the tokens' spellings and the version, or
/// the log.
fn run_300(sources: &[&str]) -> Result<(String, Version), String> {
    let mut diags = Diagnostics::new();
    match preprocess(Stage::Fragment, Version::V300, sources, &mut diags) {
        Some(pp) => Ok((spell(&pp), pp.version)),
        None => Err(diags.log()),
    }
}

#[test]
fn version_300_es_needs_a_3_0_context_and_es() {
    assert_eq!(
        run_300(&["#version 300 es\n__VERSION__"]),
        Ok(("300".into(), Version::V300))
    );
    assert_eq!(
        run_300(&["/* a */\n#version 300 es\nx"]),
        Ok(("x".into(), Version::V300))
    );
    // No #version, or #version 100, is GLSL ES 1.00 in a 3.0 context too.
    assert_eq!(run_300(&["__VERSION__"]), Ok(("100".into(), Version::V100)));
    assert_eq!(
        run_300(&["#version 100\n__VERSION__"]),
        Ok(("100".into(), Version::V100))
    );
    let log = fails("#version 300 es\n");
    assert!(log.contains("need an OpenGL ES 3.0 context"), "{log}");
    for (bad, message) in [
        ("#version 300\n", "#version 300 requires 'es'"),
        ("#version 300 foo\n", "#version 300 requires 'es'"),
        (
            "#version 300 es foo\n",
            "unexpected 'foo' after #version 300 es",
        ),
        (
            "#version 300 es.0\n",
            "unexpected '.0' after #version 300 es",
        ),
        (
            "#version 299 es\n",
            "GLSL ES version 299 is not supported (only 100 and 300 es)",
        ),
        ("#version 100 es\n", "unexpected 'es' after #version 100"),
        (
            "x\n#version 300 es\n",
            "#version must come before anything else",
        ),
    ] {
        let log = run_300(&[bad]).expect_err(bad);
        assert!(log.contains(message), "{bad:?}: {log}");
    }
}

#[test]
fn line_continuation_only_in_300() {
    // 3.00: a backslash before a new-line joins the lines, in a directive,
    // a comment or a token; the lines still count.
    assert_eq!(
        run_300(&["#version 300 es\n#define A(X) \\\n (X)\nA(1) __LINE__"]).map(|r| r.0),
        Ok("( 1 ) 4".into())
    );
    assert_eq!(
        run_300(&["#version 300 es\na // comment \\\nb\nc"]).map(|r| r.0),
        Ok("a c".into())
    );
    assert_eq!(
        run_300(&["#version 300 es\nfo\\\no\r\nfo\\\r\no"]).map(|r| r.0),
        Ok("foo foo".into())
    );
    assert_eq!(
        run_300(&["#version 300 es\n#def\\\nine B 2\nB"]).map(|r| r.0),
        Ok("2".into())
    );
    // A backslash elsewhere stays outside the character set, harmless in
    // a macro that is never expanded.
    assert_eq!(
        run_300(&["#version 300 es\n#define A a \\ b\nx"]).map(|r| r.0),
        Ok("x".into())
    );
    assert!(run_300(&["#version 300 es\na \\ b"]).is_err());
    // 1.00 has no continuation.
    assert!(fails("#define A(X) \\\n (X)\nA(1)").contains("'\\'"));
    // An error after a continuation names the physical line.
    let log = run_300(&["#version 300 es\nx \\\n\n#error here"]).unwrap_err();
    assert!(log.starts_with("ERROR: 0:4: "), "{log}");
}

#[test]
fn glsl_es_100_extensions_are_absent_in_300() {
    // Derivatives are core in 3.00 and external images have a 3.00
    // extension of their own, which is not exposed: neither name is a
    // macro, and requiring one fails.
    assert_eq!(
        run_300(&["#version 300 es\nGL_OES_standard_derivatives GL_OES_EGL_image_external"])
            .map(|r| r.0),
        Ok("GL_OES_standard_derivatives GL_OES_EGL_image_external".into())
    );
    for ext in [STANDARD_DERIVATIVES, EGL_IMAGE_EXTERNAL] {
        let log =
            run_300(&[&format!("#version 300 es\n#extension {ext} : require\n")]).unwrap_err();
        assert!(log.contains("is not supported"), "{log}");
    }
    // In a 1.00 shader of a 3.0 context they are still supported.
    assert_eq!(
        run_300(&["#extension GL_OES_standard_derivatives : require\nGL_OES_standard_derivatives"])
            .map(|r| r.0),
        Ok("1".into())
    );
}
