use alloc::format;
use alloc::string::String;

use crate::{Phase, Stage, compile};

/// The shader must compile; returns its log.
#[track_caller]
pub(crate) fn ok_in(stage: Stage, src: &str) -> String {
    let c = compile(stage, &[src]);
    assert!(c.ok(), "expected {src:?} to compile, got:\n{}", c.log());
    c.log()
}

#[track_caller]
pub(crate) fn ok(src: &str) -> String {
    ok_in(Stage::Fragment, src)
}

/// The shader must fail in the semantic phase with `fragment` in its first
/// error.
#[track_caller]
pub(crate) fn fails_in(stage: Stage, src: &str, fragment: &str) {
    let c = compile(stage, &[src]);
    let log = c.log();
    assert_eq!(
        c.failed,
        Some(Phase::Semantic),
        "expected {src:?} to fail semantic checks, got:\n{log}"
    );
    let first = log.lines().find(|l| l.starts_with("ERROR: ")).unwrap_or("");
    assert!(
        first.contains(fragment),
        "{src:?}: expected '{fragment}' in the first error, got:\n{log}"
    );
}

#[track_caller]
pub(crate) fn fails(src: &str, fragment: &str) {
    fails_in(Stage::Fragment, src, fragment)
}

/// A fragment shader with default float precision and `body` in main.
pub(crate) fn main_with(decls: &str, body: &str) -> String {
    format!("precision mediump float;\n{decls}\nvoid main() {{\n{body}\n}}\n")
}

#[test]
fn fragment_default_precision_required() {
    // §4.5.3: no default float precision in the fragment language.
    let p = "no precision specified";
    fails("float a; void main() {}", p);
    fails("vec2 a; void main() {}", p);
    fails("mat3 a; void main() {}", p);
    fails("uniform vec4 u; void main() {}", p);
    fails("void main() { float x; }", p);
    fails("float f(); void main() {}", p);
    fails("void f(vec2 v); void main() {}", p);
    fails("struct S { float x; }; void main() {}", p);
    fails("void main() { precision mediump float; } float a;", p);
    // Explicit, defaulted, int and sampler declarations are fine.
    ok("lowp float a; void main() {}");
    ok("precision highp float; float a; void main() { vec2 b; }");
    ok("int i; ivec3 v; uniform sampler2D s; bool b; void main() {}");
    ok("void main() { precision lowp float; float x; }");
    ok("struct S { mediump float x; }; void main() {}");
    // The vertex language defaults float to highp.
    ok_in(
        Stage::Vertex,
        "float a; void main() { gl_Position = vec4(a); }",
    );
    // A precision on a type without one, or a default for another type.
    fails(
        "lowp bool b; void main() {}",
        "applies only to float, int and sampler",
    );
    fails(
        "precision mediump vec4; void main() {}",
        "takes float, int, sampler2D or samplerCube",
    );
    fails(
        "precision mediump float; struct S { int x; }; lowp S s; void main() {}",
        "applies only to float, int and sampler",
    );
}

#[test]
fn qualifier_order() {
    // §4.7: invariant, storage, precision; storage, parameter, precision.
    ok_in(
        Stage::Vertex,
        "invariant varying highp vec4 v; attribute mediump vec4 a;\n\
         void f(const in lowp float x, inout highp vec2 y, out mediump int z) { y = vec2(x); z = 1; }\n\
         void main() { gl_Position = a; }",
    );
    // Misordered qualifiers are syntax errors (the parser decides them).
    for (src, phase) in [
        ("varying invariant vec4 v; void main() {}", Phase::Parse),
        ("lowp varying vec4 v; void main() {}", Phase::Parse),
        ("void f(in const float x); void main() {}", Phase::Parse),
        ("void f(lowp in float x); void main() {}", Phase::Parse),
    ] {
        let c = compile(Stage::Vertex, &[src]);
        assert_eq!(c.failed, Some(phase), "{src}\n{}", c.log());
    }
    // The storage qualifiers each declaration allows (§4.3, §6.1.1).
    let v = Stage::Vertex;
    fails_in(
        v,
        "void f(uniform float x); void main() {}",
        "only the const storage qualifier",
    );
    fails_in(
        v,
        "void f(const out float x); void main() {}",
        "cannot be out or inout",
    );
    fails_in(
        v,
        "const float f(); void main() {}",
        "only a precision qualifier",
    );
    fails_in(
        v,
        "varying vec4 f(); void main() {}",
        "only a precision qualifier",
    );
    fails_in(
        v,
        "void main() { uniform float u; }",
        "a uniform (§4.3.4) must be global",
    );
    fails_in(
        v,
        "void main() { attribute float a; }",
        "an attribute (§4.3.3) must be global",
    );
    fails_in(
        v,
        "void main() { varying float a; }",
        "a varying (§4.3.5) must be global",
    );
    fails(
        "attribute vec4 a; void main() {}",
        "only in a vertex shader",
    );
    fails_in(
        v,
        "attribute int a; void main() {}",
        "an attribute can only be float",
    );
    fails_in(
        v,
        "attribute vec4 a[2]; void main() {}",
        "an attribute cannot be an array",
    );
    fails_in(
        v,
        "attribute bool b; void main() {}",
        "an attribute can only be float",
    );
    fails_in(
        v,
        "varying ivec2 v; void main() {}",
        "a varying can only be float",
    );
    fails_in(
        v,
        "varying struct { vec4 a; } v; void main() {}",
        "a varying can only be float",
    );
    ok_in(v, "varying vec4 v[2]; varying mat3 m; void main() {}");
    fails_in(
        v,
        "uniform float u = 1.0; void main() {}",
        "a uniform cannot have an initializer",
    );
    fails_in(
        v,
        "varying float u = 1.0; void main() {}",
        "a varying cannot have an initializer",
    );
    fails_in(v, "const float c; void main() {}", "must be initialized");
    fails_in(v, "sampler2D s; void main() {}", "contains a sampler");
    fails_in(v, "void main() { samplerCube s; }", "contains a sampler");
    fails_in(
        v,
        "struct S { sampler2D s; }; S s; void main() {}",
        "contains a sampler",
    );
    ok_in(
        v,
        "struct S { sampler2D s; }; uniform S s; void f(sampler2D t) {} void main() {}",
    );
    fails_in(
        v,
        "void f(out sampler2D s) {} void main() {}",
        "cannot be an out or inout",
    );
    fails_in(v, "void a; void main() {}", "cannot be void");
}

#[test]
fn invariant_rules() {
    let v = Stage::Vertex;
    ok_in(
        v,
        "varying vec4 c; invariant c; invariant gl_Position, gl_PointSize; void main() {}",
    );
    ok(
        "invariant gl_FragCoord; invariant gl_PointCoord; varying lowp vec4 c; invariant c;\n\
        void main() {}",
    );
    fails(
        "invariant gl_FrontFacing; void main() {}",
        "gl_FrontFacing cannot be declared invariant",
    );
    fails_in(
        v,
        "uniform vec4 u; invariant u; void main() {}",
        "cannot be declared invariant",
    );
    fails_in(
        v,
        "void main() { invariant gl_Position; }",
        "only at global scope",
    );
    fails_in(
        v,
        "invariant nothing; void main() {}",
        "not a declared variable",
    );
    fails_in(
        v,
        "varying vec4 c; void f() { c = vec4(1.0); } invariant c; void main() {}",
        "before it is used",
    );
    let c = compile(
        v,
        &["#pragma STDGL invariant(all)\nvarying vec4 c; void main() {}"],
    );
    assert!(c.ok(), "{}", c.log());
    assert!(c.varyings().all(|v| v.invariant));
    assert!(c.special_variables().all(|v| v.invariant));
    assert!(c.checked.as_ref().unwrap().invariant_all);
    let c = compile(
        v,
        &["varying vec4 c;\n#pragma STDGL invariant(all)\nvoid main() {}"],
    );
    assert!(c.ok() && c.log().contains("undefined"), "{}", c.log());
}

#[test]
fn scoping_and_redeclaration() {
    // §4.2.2: a name is visible after its initializer.
    ok(&main_with("float x = 1.0;", "{ float x = x; }"));
    fails(&main_with("", "float x = x;"), "undeclared identifier 'x'");
    fails(
        &main_with("", "{ float a; } a;"),
        "undeclared identifier 'a'",
    );
    fails(
        &main_with("", "if (true) { float a; } else { a; }"),
        "undeclared identifier 'a'",
    );
    fails(
        &main_with("", "for (int i = 0; i < 2; i++) {} i;"),
        "undeclared identifier 'i'",
    );
    // A loop body shares its init statement's scope (dEQP's reading).
    fails(
        &main_with("", "for (int i = 0; i < 2; i++) { int i = 1; }"),
        "redefinition of 'i'",
    );
    // A local hides a parameter: the body is its own scope (§4.2.2).
    ok(&main_with(
        "float f(float x) { float x = 2.0; return x; }",
        "",
    ));
    // §4.2.7: one declaration per name and scope.
    fails(&main_with("float a; float a;", ""), "redefinition of 'a'");
    fails(
        &main_with("struct f { int x; }; int f;", ""),
        "already a structure",
    );
    fails(
        &main_with("void f(int x); struct f { int x; };", ""),
        "already a function",
    );
    fails(
        &main_with("int f; void f(int x);", ""),
        "already a variable",
    );
    // A structure's name is visible after its specifier; members are
    // their own name space.
    ok(&main_with("struct S { float S; };", "{ S S; }"));
    fails(
        &main_with("struct S { float a, a; };", ""),
        "declared twice",
    );
    fails(&main_with("", "T t;"), "undeclared type 'T'");
    fails(&main_with("float T;", "T t;"), "is not a type");
    fails(
        &main_with("struct S { struct T { float a; } t; };", ""),
        "cannot be defined in another structure",
    );
    // Built-in variables live in the outer scope and can be hidden.
    ok(&main_with("", "float gl_x;").replace("gl_x", "glx"));
    ok(&main_with("float sin;", ""));
}

#[test]
fn function_declarations() {
    ok(&main_with(
        "float f(float); float f(float x) { return x; } float f(int y) { return 1.0; }",
        "",
    ));
    // §4.2.7: one prototype and one definition per signature.
    fails(
        &main_with("void f(); void f();", ""),
        "already declared by a prototype",
    );
    fails(
        &main_with("void f() {} void f() {}", ""),
        "redefinition of function 'f'",
    );
    // §6.1: the second declaration must agree.
    fails(
        &main_with("int f(); float f() { return 1.0; }", ""),
        "different return type",
    );
    fails(
        &main_with("void f(in float x); void f(out float x) {}", ""),
        "parameter qualifiers",
    );
    fails(
        &main_with("void f(float x); void f(const float x) {}", ""),
        "const qualifiers",
    );
    // Prototype parameter names are not in scope in the definition.
    fails(
        &main_with("float f(float a); float f(float b) { return a; }", ""),
        "undeclared identifier 'a'",
    );
    // Only at global scope (§4.2.6), and main is `void main()` (§6.1).
    fails(&main_with("", "void g();"), "only at global scope");
    fails(
        "precision mediump float; int main() { return 1; }",
        "void main()",
    );
    fails(
        "precision mediump float; void main(int x) {}",
        "void main()",
    );
    fails(
        "precision mediump float; void main() {} void main(float x) {}",
        "void main()",
    );
    fails(
        "precision mediump float; void f() {}",
        "does not define 'void main()'",
    );
    fails(
        "precision mediump float; void main();",
        "does not define 'void main()'",
    );
    // `(void)` is an empty list; void elsewhere is not a parameter.
    ok(&main_with("void f(void); void f() {}", ""));
    fails(&main_with("void f(void x);", ""), "cannot be void");
    // Structures cannot be defined in prototypes (§6.1.1).
    fails(
        &main_with("struct { float a; } f();", ""),
        "cannot be defined in a function's return type",
    );
    fails(
        &main_with("void f(struct S { float a; } s);", ""),
        "cannot be defined in a parameter",
    );
    fails(
        &main_with("struct S { float a[2]; }; S f();", ""),
        "cannot return an array",
    );
    fails(&main_with("void f(float a[0]);", ""), "greater than zero");
}

#[test]
fn checked_ir_exposes_declarations() {
    let c = compile(
        Stage::Vertex,
        &["attribute vec4 pos; attribute vec2 unused;\n\
           uniform mediump mat4 mvp; uniform lowp vec4 tint[2];\n\
           varying lowp vec2 uv;\n\
           void main() { gl_Position = pos; uv = pos.xy; }"],
    );
    assert!(c.ok(), "{}", c.log());
    let names = |it: &mut dyn Iterator<Item = &crate::scope::Variable>| -> alloc::vec::Vec<String> {
        it.map(|v| String::from(c.name(v.name))).collect()
    };
    assert_eq!(names(&mut c.attributes()), ["pos", "unused"]);
    assert_eq!(names(&mut c.uniforms()), ["gl_DepthRange", "mvp", "tint"]);
    assert_eq!(names(&mut c.varyings()), ["uv"]);
    assert!(c.statically_used("pos") && c.statically_used("gl_Position"));
    assert!(!c.statically_used("unused") && !c.statically_used("mvp"));
    let tint = c.uniforms().find(|v| c.name(v.name) == "tint").unwrap();
    assert_eq!(tint.precision, Some(crate::ast::Precision::Low));
    assert_eq!(tint.ty.array, Some(2));
    let mvp = c.uniforms().find(|v| c.name(v.name) == "mvp").unwrap();
    assert_eq!(mvp.precision, Some(crate::ast::Precision::Medium));
}
