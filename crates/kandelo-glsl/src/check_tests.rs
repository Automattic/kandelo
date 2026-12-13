use alloc::format;
use alloc::string::String;

use crate::{Phase, Stage, Version, compile};

/// The shader must compile; returns its log.
#[track_caller]
pub(crate) fn ok_in(stage: Stage, src: &str) -> String {
    let c = compile(stage, Version::V100, &[src]);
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
    let c = compile(stage, Version::V100, &[src]);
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
        "takes float, int, sampler2D, samplerCube or, with GL_OES_EGL_image_external, samplerExternalOES",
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
        let c = compile(Stage::Vertex, Version::V100, &[src]);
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
    let c = compile(v, Version::V100,
        &["#pragma STDGL invariant(all)\nvarying vec4 c; void main() {}"],
    );
    assert!(c.ok(), "{}", c.log());
    assert!(c.varyings().all(|v| v.invariant));
    assert!(c.special_variables().all(|v| v.invariant));
    assert!(c.checked.as_ref().unwrap().invariant_all);
    let c = compile(v, Version::V100,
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
    let c = compile(Stage::Vertex, Version::V100,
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

/// `body` in a fragment main with a few variables of each type declared.
fn with_vars(body: &str) -> String {
    main_with(
        "uniform sampler2D tex; uniform samplerCube cube;",
        &format!(
            "float f; int i; bool b; vec2 v2; vec3 v3; vec4 v4; ivec2 i2; ivec3 i3; ivec4 i4;\n\
             bvec2 b2; bvec3 b3; bvec4 b4; mat2 m2; mat3 m3; mat4 m4;\n{body}"
        ),
    )
}

#[test]
fn implicit_conversion_is_an_error() {
    // ES 1.00 has no implicit conversions (§5.8, §5.9, §6.1).
    let e = "no implicit conversions";
    for body in [
        "f = 1;",
        "i = 1.0;",
        "f = f + i;",
        "f = i * 2.0;",
        "v2 = v2 + i;",
        "v3 = v2.xyy + i2.xyy;",
        "b = f;",
        "f += 1;",
        "v4 = vec4(1.0) * 2;",
        "i = i / 2.0;",
        "m2 = m2 * 2;",
        "f = b ? 1.0 : 1;",
        "float g = 1;",
        "int j = 1.0;",
        "vec3 c = v4;",
        "f = (i, 1);",
        "bool c = 1 < 2.0;",
    ] {
        fails(&with_vars(body), e);
    }
    for body in [
        "f = f + 1.0;",
        "i = i * 2 - 1;",
        "v2 = v2 * 2.0 + 1.0;",
        "i3 = i3 + 1;",
        "v4 = m4 * v4;",
        "v4 = v4 * m4;",
        "m3 = m3 * m3 * 2.0;",
        "b = f < 1.0 && i >= 2 || !b ^^ b;",
        "b = v3 == v3 && m2 != m2 && b2 == b2;",
        "f = b ? 1.0 : 2.0;",
        "f = float(i) + float(b);",
        "v3 = -v3; i = -i; ++i; f--; v2++;",
    ] {
        ok(&with_vars(body));
    }
    // Operand rules other than conversions (§5.9).
    fails(&with_vars("b = v2 < v2;"), "operate only on scalar");
    fails(&with_vars("b = i && b;"), "boolean");
    fails(&with_vars("b = !i;"), "boolean");
    fails(&with_vars("f = -b;"), "numeric");
    fails(&with_vars("v3 = m4 * v3;"), "mat4");
    fails(&with_vars("v3 = v2 + v3;"), "vec2");
    fails(&with_vars("f = v2 ? 1.0 : 2.0;"), "scalar boolean");
    fails(&with_vars("b = tex == tex;"), "sampler");
    fails(&with_vars("if (i) {}"), "must be a boolean");
    fails(
        &with_vars("for (int k = 0; v2; k++) {}"),
        "must be a boolean",
    );
}

#[test]
fn constructor_rules() {
    for body in [
        "f = float(i); i = int(b); b = bool(f);",
        "f = float(v4);",
        "v4 = vec4(1.0); v4 = vec4(i); v4 = vec4(b);",
        "v4 = vec4(v2, 1, false); v3 = vec3(v4); v2 = vec2(m2);",
        "i4 = ivec4(v4); b3 = bvec3(1.0, 2, true);",
        "m2 = mat2(1.0); m3 = mat3(m4); m4 = mat4(m2); m2 = mat2(v4);",
        "m2 = mat2(1.0, 2.0, 3.0, 4.0); m2 = mat2(v2, v2); m3 = mat3(v3, v3, v3);",
        "m2 = mat2(v3, 1.0);",
    ] {
        ok(&with_vars(body));
    }
    for (body, fragment) in [
        ("v4 = vec4(1.0, 2.0);", "not enough"),
        ("v2 = vec2(1.0, 2.0, 3.0);", "unused"),
        ("v2 = vec2(v2, 1.0);", "unused"),
        ("m2 = mat2(m2, 1.0);", "only argument"),
        ("m2 = mat2(1.0, 2.0, 3.0);", "not enough"),
        ("f = float();", "at least one"),
        ("v4 = vec4(tex);", "sampler"),
        ("f = float(v2, 1.0);", "unused"),
    ] {
        fails(&with_vars(body), fragment);
    }
    // Structure constructors take each field's exact type in order
    // (§5.4.3), and arrays are not constructor arguments (§5.4).
    let decls = "struct S { float a; vec2 b; }; struct A { float x[2]; };";
    ok(&main_with(decls, "S s = S(1.0, vec2(2.0));"));
    fails(&main_with(decls, "S s = S(vec2(2.0), 1.0);"), "field");
    fails(&main_with(decls, "S s = S(1.0);"), "2 arguments");
    fails(&main_with(decls, "S s = S(1, vec2(2.0));"), "field");
    fails(&main_with(decls, "float x[2]; vec2 v = vec2(x);"), "array");
    fails(&main_with(decls, "A a; vec2 v = vec2(a);"), "array");
}

#[test]
fn swizzle_rules() {
    for body in [
        "f = v2.x + v2.y + v3.z + v4.w;",
        "v4 = v2.xyxy; v3 = v4.rgb; v2 = v4.st; v4 = v3.zzzz;",
        "i2 = i4.wy; b2 = b3.zx;",
        "v4.xw = vec2(5.0, 6.0); v4.wx = v2; v3.zyx = v3;",
        "f = (v4 + v4).x; f = vec4(1.0).w;",
        "f = v4[3] + m4[3][3] + m4[0].x;",
    ] {
        ok(&with_vars(body));
    }
    for (body, fragment) in [
        ("f = v2.z;", "beyond"),
        ("v4 = v4.xgba;", "same set"),
        ("f = v4.xyzwx.x;", "at most 4"),
        ("f = f.x;", "scalar"),
        ("f = v4.q2;", "swizzle"),
        ("v4.xx = v2;", "repeats"),
        ("v2 = v4.xyz;", "no implicit conversions"),
        ("f = m2.x;", "field"),
        ("f = v2[2];", "out of range"),
        ("f = m3[3][0];", "out of range"),
        ("f = v2[1.0];", "integer"),
    ] {
        fails(&with_vars(body), fragment);
    }
    let decls = "struct S { float a; vec2 b; };";
    ok(&main_with(decls, "S s; float f = s.a + s.b.y;"));
    fails(&main_with(decls, "S s; float f = s.c;"), "no field 'c'");
}

#[test]
fn lvalue_rules() {
    let s = "struct S { float a; }; struct T { float a[2]; }; uniform float u;\n\
             const float k = 1.0; varying vec4 vary;";
    for body in [
        "float x; x = 1.0; S s; s.a = 1.0; s = S(1.0);",
        "float a[2]; a[1] = 1.0; (a[0]) = 2.0;",
        "vec4 v; v.x = 1.0; v.yz = vec2(1.0); v[2] = 1.0;",
        "T t; t.a[0] = 1.0;",
    ] {
        ok(&main_with(s, body));
    }
    for (body, fragment) in [
        ("u = 1.0;", "read-only"),
        ("k = 2.0;", "read-only"),
        ("vary = vec4(1.0);", "read-only"),
        ("gl_FragCoord = vec4(1.0);", "read-only"),
        ("1.0 = 2.0;", "l-value"),
        ("float x; (x = 1.0) = 2.0;", "l-value"),
        ("vec4 v; v.xx = vec2(1.0);", "repeats"),
        ("float a[2]; float b[2]; a = b;", "array"),
        ("T t; T w; t = w;", "array"),
        ("float x; ++(x + 1.0);", "l-value"),
        ("u++;", "read-only"),
    ] {
        fails(&main_with(s, body), fragment);
    }
    fails(
        &main_with("uniform float u; void g(out float y) { y = 1.0; }", "g(u);"),
        "read-only",
    );
    fails(&main_with("void g(inout float y) {}", "g(1.0);"), "l-value");
    fails(
        &main_with("void g(const float y) { y = 1.0; }", ""),
        "read-only",
    );
    ok(&main_with("void g(float y) { y = 1.0; }", ""));
    fails(
        &main_with("", "gl_FragColor = vec4(1.0); gl_FragData[0] = vec4(1.0);"),
        "gl_FragData",
    );
}

#[test]
fn calls_and_overloads() {
    let d = "float f(float x) { return x; } int f(int x) { return x; }\n\
             void g(vec2 a[2]) {} int sin(int x) { return x; }";
    ok(&main_with(
        d,
        "float a = f(1.0); int b = f(1); vec2 v[2]; g(v); int c = sin(1); float s = sin(1.0);",
    ));
    fails(&main_with(d, "f(true);"), "no overload");
    fails(&main_with(d, "vec2 v[3]; g(v);"), "no overload");
    fails(&main_with(d, "f(1.0, 2.0);"), "no overload");
    fails(&main_with(d, "h(1.0);"), "no function");
    fails(
        &main_with("float f(float x) { return x; }", "float f = 1.0; f(1.0);"),
        "not a function",
    );
    // A function is visible after its prototype (§6.1).
    fails(
        &main_with("void a() { b(); } void b() {}", ""),
        "no function named 'b'",
    );
    // Redeclaring or redefining a built-in signature (§4.2.6, §8).
    fails(&main_with("float sin(float x);", ""), "built-in");
    fails(
        &main_with("float sin(float x) { return x; }", ""),
        "built-in",
    );
    fails(
        &main_with(
            "vec4 texture2D(sampler2D s, vec2 c) { return vec4(1.0); }",
            "",
        ),
        "built-in",
    );
    ok(&main_with(
        "float sin(int x) { return 1.0; }",
        "float s = sin(1);",
    ));
}

#[test]
fn builtin_stage_restrictions() {
    let v = Stage::Vertex;
    let frag = "uniform sampler2D t; uniform samplerCube c; varying mediump vec2 uv;";
    // §8.7: bias only in the fragment language, Lod only in the vertex one.
    ok(&main_with(
        frag,
        "gl_FragColor = texture2D(t, uv, 1.0) + textureCube(c, vec3(uv, 1.0), 0.5)\n\
        + texture2DProj(t, vec3(uv, 1.0), 1.0) + texture2DProj(t, vec4(uv, 1.0, 1.0));",
    ));
    fails(
        &main_with(frag, "gl_FragColor = texture2DLod(t, uv, 0.0);"),
        "vertex",
    );
    fails(
        &main_with(frag, "gl_FragColor = textureCubeLod(c, vec3(1.0), 0.0);"),
        "vertex",
    );
    fails(
        &main_with(frag, "gl_FragColor = texture2DProjLod(t, vec3(1.0), 0.0);"),
        "vertex",
    );
    let vert = "uniform sampler2D t; uniform samplerCube c; attribute vec2 uv;";
    ok_in(
        v,
        &format!(
            "{vert} void main() {{ gl_Position = texture2DLod(t, uv, 0.0)\n\
        + textureCubeLod(c, vec3(uv, 1.0), 1.0) + texture2DProjLod(t, vec4(uv, 1.0, 1.0), 2.0) + texture2D(t, uv); }}"
        ),
    );
    fails_in(
        v,
        &format!("{vert} void main() {{ gl_Position = texture2D(t, uv, 1.0); }}"),
        "fragment",
    );
    fails_in(
        v,
        &format!("{vert} void main() {{ gl_Position = textureCube(c, vec3(1.0), 1.0); }}"),
        "fragment",
    );
    // Every family resolves with its exact overloads (§8.1-§8.6).
    ok(&with_vars(
        "f = radians(f) + degrees(f) + sin(f) + cos(f) + tan(f) + asin(f) + acos(f) + atan(f) + atan(f, f);\n\
         v3 = pow(v3, v3) + exp(v3) + log(v3) + exp2(v3) + log2(v3) + sqrt(v3) + inversesqrt(v3);\n\
         v4 = abs(v4) + sign(v4) + floor(v4) + ceil(v4) + fract(v4) + mod(v4, 1.0) + mod(v4, v4)\n\
            + min(v4, v4) + min(v4, 1.0) + max(v4, 1.0) + clamp(v4, 0.0, 1.0) + clamp(v4, v4, v4)\n\
            + mix(v4, v4, 0.5) + mix(v4, v4, v4) + step(0.5, v4) + step(v4, v4)\n\
            + smoothstep(0.0, 1.0, v4) + smoothstep(v4, v4, v4);\n\
         f = length(v2) + distance(v3, v3) + dot(v4, v4);\n\
         v3 = cross(v3, v3) + normalize(v3) + faceforward(v3, v3, v3) + reflect(v3, v3) + refract(v3, v3, 1.5);\n\
         m3 = matrixCompMult(m3, m3);\n\
         b4 = lessThan(v4, v4); b3 = lessThanEqual(i3, i3); b2 = greaterThan(v2, v2);\n\
         b2 = greaterThanEqual(i2, i2); b4 = equal(b4, b4); b3 = notEqual(v3, v3);\n\
         b = any(b2) || all(b3); b4 = not(b4);\n\
         v4 = texture2D(tex, v2) + textureCube(cube, v3);",
    ));
    for (body, fragment) in [
        ("f = sin(i);", "no overload"),
        ("f = mod(v2, v3);", "no overload"),
        ("v3 = cross(v2, v2);", "no overload"),
        ("b = any(v2);", "no overload"),
        ("b2 = lessThan(b2, b2);", "no overload"),
        ("f = dot(v2, v3);", "no overload"),
        ("m2 = matrixCompMult(m2, m3);", "no overload"),
        ("f = clamp(f, 0, 1);", "no overload"),
        ("v4 = texture2D(cube, v2);", "no overload"),
        ("v4 = texture2D(tex);", "no overload"),
        ("f = dFdx(f);", "no function"),
    ] {
        fails(&with_vars(body), fragment);
    }
}

/// The folded value of the const `name` in a fragment shader.
fn const_value(decls: &str, name: &str) -> alloc::vec::Vec<crate::fold::Value> {
    const_value_at(Version::V100, decls, name)
}

#[track_caller]
fn const_value_at(
    version: Version,
    decls: &str,
    name: &str,
) -> alloc::vec::Vec<crate::fold::Value> {
    let directive = if version == Version::V300 { "#version 300 es\n" } else { "" };
    let src = format!("{directive}precision highp float;\n{decls}\nvoid main() {{}}\n");
    let c = compile(Stage::Fragment, version, &[&src]);
    assert!(c.ok(), "{src}\n{}", c.log());
    let v = c
        .checked
        .as_ref()
        .unwrap()
        .variables
        .iter()
        .find(|v| c.name(v.name) == name);
    v.and_then(|v| v.value.as_deref().map(<[_]>::to_vec))
        .unwrap_or_else(|| panic!("{name} has no value"))
}

#[test]
fn const_folding_matches_spec_examples() {
    use crate::fold::Value::{Bool as B, Float as F, Int as I};
    // §5.4.1 conversions, §5.4.2 vector and matrix construction.
    assert_eq!(
        const_value("const int a = int(2.9) + int(true);", "a"),
        [I(3)]
    );
    assert_eq!(const_value("const bool a = bool(0.0);", "a"), [B(false)]);
    assert_eq!(
        const_value("const vec3 a = vec3(vec2(1.0, 2.0), 3);", "a"),
        [F(1.0), F(2.0), F(3.0)]
    );
    assert_eq!(
        const_value("const mat2 m = mat2(2.0);", "m"),
        [F(2.0), F(0.0), F(0.0), F(2.0)]
    );
    // A smaller matrix fills from the identity (§5.4.2).
    assert_eq!(
        const_value("const mat3 m = mat3(mat2(5.0));", "m"),
        [
            F(5.0),
            F(0.0),
            F(0.0),
            F(0.0),
            F(5.0),
            F(0.0),
            F(0.0),
            F(0.0),
            F(1.0)
        ]
    );
    // §5.5 swizzles, §5.6 matrix components (column-major).
    assert_eq!(
        const_value(
            "const vec4 p = vec4(1.0, 2.0, 3.0, 4.0); const vec4 s = p.wzyx;",
            "s"
        ),
        [F(4.0), F(3.0), F(2.0), F(1.0)]
    );
    assert_eq!(
        const_value(
            "const mat2 m = mat2(1.0, 2.0, 3.0, 4.0); const float e = m[1][0];",
            "e"
        ),
        [F(3.0)]
    );
    // §5.11: m * v, v * m and m * m are linear algebra.
    assert_eq!(
        const_value(
            "const mat2 m = mat2(1.0, 2.0, 3.0, 4.0); const vec2 u = m * vec2(1.0, 1.0);",
            "u"
        ),
        [F(4.0), F(6.0)]
    );
    assert_eq!(
        const_value(
            "const mat2 m = mat2(1.0, 2.0, 3.0, 4.0); const vec2 u = vec2(1.0, 1.0) * m;",
            "u"
        ),
        [F(3.0), F(7.0)]
    );
    assert_eq!(
        const_value(
            "const mat2 m = mat2(1.0, 2.0, 3.0, 4.0); const mat2 r = m * m;",
            "r"
        ),
        [F(7.0), F(10.0), F(15.0), F(22.0)]
    );
    // Scalars replicate (§5.9); ints wrap; division truncates.
    assert_eq!(
        const_value("const vec2 a = 2.0 * vec2(1.0, 3.0) - 1.0;", "a"),
        [F(1.0), F(5.0)]
    );
    assert_eq!(const_value("const int a = 7 / 2 - -3;", "a"), [I(6)]);
    assert_eq!(const_value("const int a = 0xFFFFFFFF;", "a"), [I(-1)]);
    // Built-in functions fold (issue 10.11), with libm.
    assert_eq!(
        const_value("const float a = max(2.0, 3.0) + abs(-1.0);", "a"),
        [F(4.0)]
    );
    assert_eq!(
        const_value("const float a = dot(vec3(1.0), vec3(2.0));", "a"),
        [F(6.0)]
    );
    assert_eq!(
        const_value(
            "const vec3 c = cross(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0));",
            "c"
        ),
        [F(0.0), F(0.0), F(1.0)]
    );
    assert_eq!(
        const_value("const float a = sqrt(16.0) + exp2(3.0);", "a"),
        [F(12.0)]
    );
    assert_eq!(const_value("const float a = mod(5.5, 2.0);", "a"), [F(1.5)]);
    assert_eq!(
        const_value("const bvec2 b = lessThan(vec2(1.0, 3.0), vec2(2.0));", "b"),
        [B(true), B(false)]
    );
    assert_eq!(
        const_value("const bool b = any(bvec2(false, true));", "b"),
        [B(true)]
    );
    // The derivatives too: a constant does not vary across the
    // primitive, so its derivative is zero.
    assert_eq!(
        const_value_at(
            Version::V300,
            "const vec2 d = dFdx(vec2(123.0)) + dFdy(vec2(4.0)) + fwidth(vec2(5.0));",
            "d"
        ),
        [F(0.0), F(0.0)]
    );
    // Structures, fields, conditionals and relational operators.
    assert_eq!(
        const_value(
            "struct S { float a; vec2 b; }; const S s = S(1.0, vec2(2.0, 3.0)); const float y = s.b.y;",
            "y"
        ),
        [F(3.0)]
    );
    assert_eq!(
        const_value("const float a = 1.0 < 2.0 ? 5.0 : 6.0;", "a"),
        [F(5.0)]
    );
    assert_eq!(
        const_value(
            "const bool b = vec2(1.0) == vec2(1.0, 1.0) && !(2 > 3) ^^ false;",
            "b"
        ),
        [B(true)]
    );
    // An array size folds, and must be positive (§4.1.9).
    ok(&main_with(
        "const int n = 2; float a[n * 2 - 1];",
        "a[2] = 1.0;",
    ));
    fails(
        &main_with("const int n = 2; float a[n * 2 - 1];", "a[3] = 1.0;"),
        "out of range",
    );
    fails(&main_with("", "float a[2 - 3];"), "greater than zero");
    fails(&main_with("", "vec2 v; float f = v[-1];"), "out of range");
    fails(
        &main_with("", "mat3 m; float f = m[0][-1];"),
        "out of range",
    );
    // Not constant: parameters, uniforms, user functions, texture lookups.
    fails(
        &main_with("uniform float u;", "const float a = u;"),
        "constant expression",
    );
    fails(
        &main_with("float f() { return 1.0; }", "const float a = f();"),
        "constant expression",
    );
    fails(
        &main_with("void g(const int a) { const int b = a; }", ""),
        "constant expression",
    );
    fails(
        &main_with(
            "uniform sampler2D t;",
            "const vec4 a = texture2D(t, vec2(0.0));",
        ),
        "constant expression",
    );
    fails(
        &main_with("const int n = 2;", "float x = 1.0; float a[int(x)];"),
        "integral constant",
    );
    // Global initializers must be constant expressions (§4.3).
    fails(
        &main_with("uniform float u; float g = u;", ""),
        "constant expression",
    );
    ok(&main_with("float g = sin(1.0) * 2.0;", ""));
}

#[test]
fn jump_and_return_rules() {
    // §6.4: break and continue only in loops; discard only in fragments.
    fails(&main_with("", "break;"), "break");
    fails(&main_with("", "if (true) continue;"), "continue");
    fails(&main_with("void f() { break; }", ""), "break");
    ok(&main_with(
        "",
        "for (int i = 0; i < 2; i++) { if (i == 1) break; continue; }",
    ));
    ok(&main_with("", "discard;"));
    fails_in(Stage::Vertex, "void main() { discard; }", "discard");
    // §6.1: return values match the declared return type.
    fails(&main_with("void f() { return 1.0; }", ""), "void");
    fails(&main_with("float f() { return; }", ""), "must return");
    fails(
        &main_with("float f() { return 1; }", ""),
        "no implicit conversions",
    );
    ok(&main_with(
        "float f() { return 1.0; } vec2 g(vec2 v) { return v.yx; }",
        "return;",
    ));
    fails(&main_with("", "return 1.0;"), "void");
}

#[test]
fn recursion_is_an_error() {
    // §6.1: no static recursion, even in functions never called.
    fails(
        &main_with("float f(float x) { return f(x); }", ""),
        "recursion",
    );
    fails(
        &main_with(
            "float g(float x); float f(float x) { return g(x); } float g(float x) { return f(x); }",
            "",
        ),
        "recursion",
    );
    fails(
        &main_with(
            "void c(); void b() { c(); } void a() { b(); } void c() { a(); }",
            "",
        ),
        "recursion",
    );
    ok(&main_with(
        "float g(float x) { return x; } float f(float x) { return g(x) + g(x); }",
        "float y = f(1.0);",
    ));
    // A deep chain of calls is fine, and is checked without recursion.
    let mut decls = String::from("void f0() {}");
    for i in 1..2000 {
        decls.push_str(&format!(" void f{i}() {{ f{}(); }}", i - 1));
    }
    let src = main_with(&decls, "f1999();");
    crate::parse::tests::with_stack(256 << 10, move || ok(&src));
}

/// Ruling E8: the whole of GLSL ES 1.00, not only Appendix A's minimum.
/// `while`, `do-while` and general `for` loops compile, and so does
/// indexing uniforms, attributes, varyings and temporaries with any
/// integer expression. Only sampler arrays keep the §A.5 rule (GLSL ES
/// 3.00, the emitter's target, cannot index them dynamically).
#[test]
fn full_glsl_es_100_loops_and_indexing() {
    for body in [
        "for (int i = 0; i < 4; i++) {}",
        "for (float f = 0.0; f <= 1.0; f += 0.25) {}",
        "for (int i = 0; i >= -1; --i) {}",
        "int i = 0; while (i < 4) { i++; }",
        "int i = 0; do { i++; } while (i < 4);",
        "int i = 0; while (bool b = (i < 4)) { i++; }",
        "int i; for (i = 0; i < 4; i++) {}",
        "for (;;) { break; }",
        "for (int i = 0, j = 0; i < 4; i++) {}",
        "for (bool b = true; b == true; b = false) {}",
        "for (const int i = 0; i < 4;) { break; }",
        "int n = 4; for (int i = 0; i < n; i++) {}",
        "for (int i = 0; 4 > i; i++) {}",
        "for (int i = 0; i < 4 && true; i++) {}",
        "for (int i = 1; i < 4; i *= 2) {}",
        "int k = 1; for (int i = 0; i < 4; i += k) {}",
        "for (int i = 0; i < 4;) { i += 1; }",
        "for (int i = 0; i < 4; i++) { i = 2; }",
        "for (int i = 0; i < 4; i++) { i++; }",
    ] {
        ok(&main_with("", body));
    }
    ok(&main_with(
        "void g(inout int x) { x++; }",
        "for (int i = 0; i < 4; i++) { g(i); }",
    ));
    // Dynamic indexing of everything but sampler arrays.
    let decls = "uniform vec4 u[4]; varying vec4 v[4]; uniform mat3 m; uniform int n; \
                 const vec4 k = vec4(1.0); struct S { vec2 a[3]; }; uniform S st[2];";
    ok(&main_with(
        decls,
        "int j = n; float a[4]; vec4 w; a[j] = 1.0; w[j] = u[j][j] + v[j].x + k[j] + m[j][j] \
         + st[j].a[j].y; gl_FragColor = w;",
    ));
    ok_in(
        Stage::Vertex,
        "attribute vec4 at; attribute mat2 am; uniform int n; varying vec4 v[2];\n\
         void main() { v[n] = vec4(at[n] + am[n][n]); gl_Position = v[n]; }",
    );
    // Sampler arrays: constant-index expressions only (§A.5): constants,
    // and the loop index of a for loop of the §A.4 form that the body
    // does not modify.
    let s = "uniform sampler2D s[2]; uniform int n;";
    ok(&main_with(
        s,
        "const int c = 1; gl_FragColor = texture2D(s[c - 1], vec2(0.0));\n\
         for (int i = 0; i < 2; i++) { gl_FragColor += texture2D(s[i], vec2(0.0)); }\n\
         for (int i = 0; i < 2; i++) { for (int j = 0; j < 1; j++) {\n\
         gl_FragColor += texture2D(s[i + j], vec2(0.0)); } }",
    ));
    let sampler = "sampler array";
    for body in [
        "gl_FragColor = texture2D(s[n], vec2(0.0));",
        "int j = 1; gl_FragColor = texture2D(s[j], vec2(0.0));",
        "for (int i = 0; i < 2; i++) { int j = i; gl_FragColor = texture2D(s[j], vec2(0.0)); }",
        "int i; for (i = 0; i < 2; i++) { gl_FragColor = texture2D(s[i], vec2(0.0)); }",
        "int i = 0; while (i < 2) { gl_FragColor = texture2D(s[i], vec2(0.0)); i++; }",
        "for (int i = 0; i < n; i++) { gl_FragColor = texture2D(s[i], vec2(0.0)); }",
        "for (int i = 0; i < 2; i++) { gl_FragColor = texture2D(s[i], vec2(0.0)); i++; }",
        "for (int i = 0; i < 2; i++) { gl_FragColor = texture2D(s[i], vec2(0.0)); \
         for (int j = 0; j < 1; j++) { i = j; } }",
    ] {
        fails(&main_with(s, body), sampler);
    }
    fails(
        &main_with(
            "uniform sampler2D s[2]; void g(inout int x) {}",
            "for (int i = 0; i < 2; i++) { gl_FragColor = texture2D(s[i], vec2(0.0)); g(i); }",
        ),
        sampler,
    );
    fails(
        &main_with(
            "struct T { sampler2D t; }; uniform T ts[2]; uniform int n;",
            "gl_FragColor = texture2D(ts[n].t, vec2(0.0));",
        ),
        sampler,
    );
    fails(
        &main_with(
            "vec4 f(sampler2D a[2], int j) { return texture2D(a[j], vec2(0.0)); }",
            "",
        ),
        sampler,
    );
    fails_in(
        Stage::Vertex,
        "uniform sampler2D s[2]; uniform int n;\n\
         void main() { gl_Position = texture2DLod(s[n], vec2(0.0), 0.0); }",
        sampler,
    );
}

/// Ruling E7: a 10,000-term sum and a 2,000-branch else-if chain compile,
/// through every phase, on a 256 KiB stack in this unoptimized build.
#[test]
fn long_chains_compile_in_bounded_stack() {
    const STACK: usize = 256 << 10;
    let sum = format!(
        "precision mediump float;\nconst float k = 1.0{};\nvoid main() {{ float x = k{}; }}\n",
        " + 1.0".repeat(9_999),
        " + k * 2.0".repeat(9_999)
    );
    let chain = main_with(
        "uniform float u;",
        &format!(
            "float x; if (u < 0.0) x = 0.0;{} else x = 2.0; gl_FragColor = vec4(x);",
            " else if (u < 1.0) x = 1.0;".repeat(1_999)
        ),
    );
    crate::parse::tests::with_stack(STACK, move || {
        let c = compile(Stage::Fragment, Version::V100, &[&sum]);
        assert!(c.ok(), "{}", c.log());
        let k = c
            .checked
            .as_ref()
            .unwrap()
            .variables
            .iter()
            .find(|v| c.name(v.name) == "k");
        assert_eq!(
            k.unwrap().value.as_deref(),
            Some(&[crate::fold::Value::Float(10_000.0)][..])
        );
        ok(&chain);
    });
}

/// The checker and the constant folder recurse as the tree nests; at the
/// parser's limit (64 levels, each with operator chains inside it) they
/// fit the same 1 MiB stack the parser's own limit test uses in this
/// unoptimized build.
#[test]
fn nesting_limit_compiles_in_bounded_stack() {
    let n = crate::MAX_NESTING;
    // A parenthesis and a unary minus are two levels.
    let expr = format!(
        "{}1.0{}",
        "(1.0 + 2.0 * -".repeat(n / 2 - 1),
        ")".repeat(n / 2 - 1)
    );
    let calls = format!(
        "{}1.0{}",
        "max(1.0 + 2.0 * ".repeat(n - 1),
        ", 0.0)".repeat(n - 1)
    );
    let blocks = format!(
        "{}x = 1.0;{}",
        "{ if (x < 1.0) ".repeat(n / 2 - 2),
        "}".repeat(n / 2 - 2)
    );
    let srcs = [
        format!(
            "precision highp float;\nconst float k = {expr};\nvoid main() {{ float y = k * {expr}; }}"
        ),
        format!("precision highp float;\nconst float k = {calls};\nvoid main() {{}}"),
        format!("precision highp float;\nvoid main() {{ float x; {blocks} }}"),
    ];
    // Measured 2026-11-28 on aarch64-apple-darwin: the release build fits
    // in 256 KiB; this unoptimized build needs more than 512 KiB.
    crate::parse::tests::with_stack(1 << 20, move || {
        for src in &srcs {
            let c = compile(Stage::Fragment, Version::V100, &[src]);
            assert!(c.ok(), "{}", c.log());
        }
    });
}

/// Task 3 review: `==` and `!=` are not defined for void (§5.9).
#[test]
fn void_operands_do_not_compare() {
    for body in ["bool b = f() == f();", "bool b = f() != f();"] {
        fails(&main_with("void f() {}", body), "void");
    }
}

/// Task 3 review: a sampler, or a value holding one, is not an l-value
/// (§4.1.7), but the other fields of a structure parameter that holds
/// one are; and a failed assignment marks nothing written.
#[test]
fn sampler_lvalues_and_static_assignment() {
    let decls = "struct T { sampler2D s; float x; };";
    ok(&main_with(decls, ""));
    ok(&main_with(
        &format!("{decls} void f(T p) {{ p.x = 1.0; }}"),
        "",
    ));
    fails(
        &main_with(&format!("{decls} void f(T p, T q) {{ p = q; }}"), ""),
        "contains a sampler",
    );
    fails(
        &main_with(
            &format!("{decls} void f(T p, sampler2D t) {{ p.s = t; }}"),
            "",
        ),
        "is a sampler",
    );
    fails(
        &main_with("void f(sampler2D a, sampler2D b) { a = b; }", ""),
        "is a sampler",
    );
    // The first assignment fails to type-check, so it does not count as
    // a static assignment of gl_FragColor (§7.2).
    let c = compile(Stage::Fragment, Version::V100,
        &[&main_with(
            "",
            "gl_FragColor = 1.0; gl_FragData[0] = vec4(1.0);",
        )],
    );
    let log = c.log();
    assert!(!c.ok());
    assert!(!log.contains("both gl_FragColor and gl_FragData"), "{log}");
}

/// Task 3 review: a constant's size is capped, by its type, before any
/// folding (each level of nesting doubles it).
#[test]
fn constant_size_is_capped() {
    let mut decls = String::from("struct S0 { float x; }; const S0 c0 = S0(1.0);");
    for k in 1..=13 {
        decls.push_str(&format!(
            " struct S{k} {{ S{j} a, b; }}; const S{k} c{k} = S{k}(c{j}, c{j});",
            j = k - 1
        ));
    }
    // S12 has 4,096 components, the limit; S13 has 8,192.
    fails(
        &main_with(&decls, ""),
        "a constant of type 'struct S13' has 8192 components, more than the limit of 4096",
    );
    let mut decls = String::from("struct S0 { float x; }; const S0 c0 = S0(1.0);");
    for k in 1..=12 {
        decls.push_str(&format!(
            " struct S{k} {{ S{j} a, b; }}; const S{k} c{k} = S{k}(c{j}, c{j});",
            j = k - 1
        ));
    }
    let v = const_value(&decls, "c12");
    assert_eq!(v.len(), 4096);
}
