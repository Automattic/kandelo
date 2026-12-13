//! Reader for dEQP's shader-library `.test` files, and the source
//! specialization dEQP applies before compiling a case.
//!
//! Written from the format as dEQP's own parser reads it
//! (VK-GL-CTS `framework/opengl/gluShaderLibrary.cpp`, `ShaderParser`) and
//! the specialization in `modules/glshared/glsShaderLibraryCase.cpp` and
//! `framework/common/tcuStringTemplate.cpp`, at the pinned revision in
//! `packages/registry/graphics-cts/package.toml`. Only what the GLES 2 and
//! GLES 3 corpora (`data/gles{2,3}/shaders/*.test`, GLSL ES 1.00 and 3.00)
//! use is supported; anything else is reported as a parse error rather
//! than guessed at.
//!
//! The format:
//!
//! - `#` starts a comment to the end of the line (outside shader sources).
//! - `group <name> "<description>" ... end` nests; `case <name> ... end`.
//! - In a case: `desc "<text>"`, `expect <result>`, `version <n> [es]`,
//!   `require <capability>`, `values { ... }`, and shader sources in
//!   `""`-delimited blocks: `vertex ""..""`, `fragment ""..""`, or
//!   `both ""..""`, which becomes two cases, `<name>_vertex` and
//!   `<name>_fragment`, each with a generated partner shader.
//! - Sources drop the indentation of their first line from every line, and
//!   hold `${NAME}` placeholders (`${NAME:single-line}` replaces the value's
//!   new-lines with spaces) that the specialization fills in.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fmt::Write;

use kandelo_glsl::Stage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expect {
    Pass,
    CompileFail,
    LinkFail,
    CompileOrLinkFail,
    ValidationFail,
    BuildSuccessful,
}

impl Expect {
    pub fn name(self) -> &'static str {
        match self {
            Expect::Pass => "pass",
            Expect::CompileFail => "compile_fail",
            Expect::LinkFail => "link_fail",
            Expect::CompileOrLinkFail => "compile_or_link_fail",
            Expect::ValidationFail => "validation_fail",
            Expect::BuildSuccessful => "build_successful",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Requirement {
    /// `limit "<GL enum>" > N`.
    Limit(String, i64),
    /// A build failure means the implementation lacks optional GLSL ES
    /// 1.00 features; dEQP then reports "not supported", not a failure.
    FullGlslEs100Support,
    /// The case runs only on a context without GLSL ES 3.00.
    OnlyGlslEs100Support,
    ExactlyOneDrawBuffer,
}

/// The GLSL ES version a case targets (`version <n> es`), which decides
/// the declarations dEQP generates (`glslVersionUsesInOutQualifiers`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    Es100,
    Es300,
}

impl Version {
    /// `glu::getGLSLVersionDeclaration`.
    fn declaration(self) -> &'static str {
        match self {
            Version::Es100 => "#version 100",
            Version::Es300 => "#version 300 es",
        }
    }

    fn in_out(self) -> bool {
        self == Version::Es300
    }

    /// `in`/`attribute` for vertex inputs.
    fn vertex_in(self) -> &'static str {
        if self.in_out() { "in" } else { "attribute" }
    }

    /// `out`/`varying` for vertex outputs.
    fn vertex_out(self) -> &'static str {
        if self.in_out() { "out" } else { "varying" }
    }

    /// `in`/`varying` for fragment inputs.
    fn fragment_in(self) -> &'static str {
        if self.in_out() { "in" } else { "varying" }
    }

    /// The fragment colour: GLSL ES 3.00 declares its own output.
    fn frag_color(self) -> &'static str {
        if self.in_out() { "dEQP_FragColor" } else { "gl_FragColor" }
    }

    /// The output declaration `frag_color` needs, if any.
    fn frag_color_declaration(self) -> &'static str {
        if self.in_out() { "layout(location = 0) out mediump vec4 dEQP_FragColor;\n" } else { "" }
    }
}

/// A case after `both` splitting and specialization: what dEQP compiles.
#[derive(Clone, Debug)]
pub struct Case {
    /// `<file stem>.<group>...<case>` (dEQP's name below
    /// `dEQP-GLES2.functional.shaders.`).
    pub name: String,
    pub expect: Expect,
    pub version: Version,
    pub requirements: Vec<Requirement>,
    /// The shader objects of the program, one source string each.
    pub shaders: Vec<(Stage, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValueStorage {
    Uniform,
    Input,
    Output,
}

#[derive(Clone, Debug)]
struct Value {
    storage: ValueStorage,
    ty: String,
    name: String,
}

#[derive(Default)]
struct ValueBlock {
    uniforms: Vec<Value>,
    inputs: Vec<Value>,
    outputs: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Eof,
    /// An identifier-like word: `[A-Za-z][A-Za-z0-9_.-]*`.
    Word(String),
    Int(String),
    Float(String),
    /// A `""`-delimited shader source, already unescaped and unindented.
    Source(String),
    /// A `"` or `'` string, unescaped.
    Str(String),
    Punct(char),
}

struct Parser<'a> {
    file: &'a str,
    text: &'a [u8],
    pos: usize,
    tok: Tok,
    /// The raw spelling of `tok`, for case and group names, which may be
    /// any token.
    raw: String,
}

fn is_name_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b'.'
}

impl<'a> Parser<'a> {
    fn new(file: &'a str, text: &'a str) -> Result<Self, String> {
        let mut p = Parser {
            file,
            text: text.as_bytes(),
            pos: 0,
            tok: Tok::Eof,
            raw: String::new(),
        };
        p.advance()?;
        Ok(p)
    }

    fn line(&self) -> usize {
        1 + self.text[..self.pos.min(self.text.len())]
            .iter()
            .filter(|&&c| c == b'\n')
            .count()
    }

    fn error(&self, msg: &str) -> String {
        format!("{}:{}: {msg} (at {:?})", self.file, self.line(), self.raw)
    }

    fn at(&self, i: usize) -> u8 {
        self.text.get(i).copied().unwrap_or(0)
    }

    fn advance(&mut self) -> Result<(), String> {
        // White space and `#` comments.
        loop {
            while matches!(self.at(self.pos), b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            }
            if self.at(self.pos) == b'#' {
                while !matches!(self.at(self.pos), 0 | b'\r' | b'\n') {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
        let start = self.pos;
        let c = self.at(start);
        let tok = if c == 0 {
            Tok::Eof
        } else if c.is_ascii_alphabetic() {
            let mut end = start + 1;
            while is_name_char(self.at(end)) {
                end += 1;
            }
            self.pos = end;
            Tok::Word(self.slice(start, end))
        } else if c.is_ascii_digit() {
            let mut end = start;
            while self.at(end).is_ascii_digit() {
                end += 1;
            }
            if self.at(end) == b'.' {
                end += 1;
                while self.at(end).is_ascii_digit() {
                    end += 1;
                }
                if matches!(self.at(end), b'e' | b'E') {
                    end += 1;
                    if matches!(self.at(end), b'+' | b'-') {
                        end += 1;
                    }
                    while self.at(end).is_ascii_digit() {
                        end += 1;
                    }
                }
                self.pos = end;
                Tok::Float(self.slice(start, end))
            } else {
                self.pos = end;
                Tok::Int(self.slice(start, end))
            }
        } else if c == b'"' && self.at(start + 1) == b'"' {
            let mut end = start + 2;
            while !(self.at(end) == b'"' && self.at(end + 1) == b'"') {
                match self.at(end) {
                    0 => return Err(self.error("unterminated shader source")),
                    b'\\' => end += 2,
                    _ => end += 1,
                }
            }
            end += 2;
            self.pos = end;
            Tok::Source(parse_shader_source(&self.text[start..end]))
        } else if c == b'"' || c == b'\'' {
            let mut end = start + 1;
            while self.at(end) != c {
                match self.at(end) {
                    0 => return Err(self.error("unterminated string")),
                    b'\\' => end += 2,
                    _ => end += 1,
                }
            }
            end += 1;
            self.pos = end;
            Tok::Str(unescape(&self.text[start + 1..end - 1]))
        } else if b"=+-,|;()[]{}>".contains(&c) {
            self.pos = start + 1;
            Tok::Punct(c as char)
        } else {
            return Err(self.error(&format!("invalid character {:?}", c as char)));
        };
        self.raw = self.slice(start, self.pos);
        self.tok = tok;
        Ok(())
    }

    fn slice(&self, start: usize, end: usize) -> String {
        String::from_utf8_lossy(&self.text[start..end]).into_owned()
    }

    fn is_word(&self, w: &str) -> bool {
        matches!(&self.tok, Tok::Word(s) if s == w)
    }

    fn expect_word(&mut self, w: &str) -> Result<(), String> {
        if !self.is_word(w) {
            return Err(self.error(&format!("expected '{w}'")));
        }
        self.advance()
    }

    fn expect_punct(&mut self, c: char) -> Result<(), String> {
        if self.tok != Tok::Punct(c) {
            return Err(self.error(&format!("expected '{c}'")));
        }
        self.advance()
    }

    fn expect_str(&mut self) -> Result<String, String> {
        let Tok::Str(s) = self.tok.clone() else {
            return Err(self.error("expected a string"));
        };
        self.advance()?;
        Ok(s)
    }

    /// The name after `group` or `case`: any single token (dEQP takes the
    /// token's spelling unchecked).
    fn take_name(&mut self) -> Result<String, String> {
        let name = self.raw.clone();
        self.advance()?;
        Ok(name)
    }
}

fn unescape(s: &[u8]) -> String {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\\' && i + 1 < s.len() {
            out.push(match s[i + 1] {
                b'n' => b'\n',
                b't' => b'\t',
                other => other,
            });
            i += 2;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `ShaderParser::parseShaderSource`: drop spaces and one new-line after the
/// opening `""`, unescape, then remove the first line's indentation.
fn parse_shader_source(token: &[u8]) -> String {
    let body = &token[2..token.len() - 2];
    let mut i = 0;
    while body.get(i) == Some(&b' ') {
        i += 1;
    }
    if body.get(i) == Some(&b'\r') {
        i += 1;
    }
    if body.get(i) == Some(&b'\n') {
        i += 1;
    }
    remove_extra_indentation(&unescape(&body[i..]))
}

/// `removeExtraIndentation`: the first line's leading white space (a tab
/// counts 4) is removed from the start of every line, as far as each line
/// has spaces and tabs; `\r\n` becomes `\n`.
fn remove_extra_indentation(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut indent = 0;
    for &c in bytes {
        match c {
            b' ' => indent += 1,
            b'\t' => indent += 4,
            b'\r' | b'\n' => {}
            _ => break,
        }
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut at_line_start = true;
    let mut omitted = 0;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if at_line_start && omitted < indent && (c == b' ' || c == b'\t') {
            omitted += if c == b'\t' { 4 } else { 1 };
        } else if c == b'\r' || c == b'\n' {
            if c == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
                out.push(b'\n');
            } else {
                out.push(c);
            }
            at_line_start = true;
            omitted = 0;
        } else {
            out.push(c);
            at_line_start = false;
        }
        i += 1;
    }
    String::from_utf8(out).expect("indentation removal keeps UTF-8")
}

const DATA_TYPES: &[&str] = &[
    "float", "vec2", "vec3", "vec4", "mat2", "mat2x3", "mat2x4", "mat3x2", "mat3", "mat3x4",
    "mat4x2", "mat4x3", "mat4", "int", "ivec2", "ivec3", "ivec4", "uint", "uvec2", "uvec3",
    "uvec4", "bool", "bvec2", "bvec3", "bvec4",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scalar {
    Float,
    Int,
    Uint,
    Bool,
}

fn scalar_type(ty: &str) -> Scalar {
    match ty.as_bytes()[0] {
        b'i' => Scalar::Int,
        b'u' => Scalar::Uint,
        b'b' => Scalar::Bool,
        _ => Scalar::Float,
    }
}

/// `getDataTypeFloatScalars`: the float type of the same shape.
fn float_type(ty: &str) -> String {
    match ty {
        "int" | "uint" | "bool" => "float".to_string(),
        _ if scalar_type(ty) != Scalar::Float => ty[1..].to_string(),
        _ => ty.to_string(),
    }
}

fn is_int_or_ivec(ty: &str) -> bool {
    scalar_type(ty) == Scalar::Int
}

/// A case before specialization.
struct RawCase {
    name: String,
    expect: Expect,
    version: Version,
    requirements: Vec<Requirement>,
    values: ValueBlock,
    both: Option<String>,
    vertex: Vec<String>,
    fragment: Vec<String>,
}

/// Parses one `.test` file into its specialized cases.
pub fn parse_file(stem: &str, text: &str) -> Result<Vec<Case>, String> {
    let mut parser = Parser::new(stem, text)?;
    let mut cases = Vec::new();
    let mut path = vec![stem.to_string()];
    parse_nodes(&mut parser, &mut path, &mut cases, true)?;
    Ok(cases)
}

fn parse_nodes(
    p: &mut Parser,
    path: &mut Vec<String>,
    out: &mut Vec<Case>,
    top: bool,
) -> Result<(), String> {
    loop {
        if p.is_word("case") {
            p.advance()?;
            let name = p.take_name()?;
            let raw = parse_case_body(p, name)?;
            specialize(path, raw, out).map_err(|e| p.error(&e))?;
        } else if p.is_word("group") {
            p.advance()?;
            let name = p.take_name()?;
            p.expect_str()?;
            path.push(name);
            parse_nodes(p, path, out, false)?;
            path.pop();
            p.expect_word("end")?;
        } else if p.is_word("import") {
            return Err(p.error("import is not supported (unused by the GLES 2 corpus)"));
        } else if top && p.tok == Tok::Eof {
            return Ok(());
        } else if !top && p.is_word("end") {
            return Ok(());
        } else {
            return Err(p.error("unexpected token"));
        }
    }
}

fn parse_case_body(p: &mut Parser, name: String) -> Result<RawCase, String> {
    let mut case = RawCase {
        name,
        expect: Expect::Pass,
        // gluShaderLibrary.cpp: DEFAULT_GLSL_VERSION.
        version: Version::Es100,
        requirements: Vec::new(),
        values: ValueBlock::default(),
        both: None,
        vertex: Vec::new(),
        fragment: Vec::new(),
    };
    let mut values_seen = false;
    loop {
        let Tok::Word(word) = p.tok.clone() else {
            return Err(p.error("unexpected token in case"));
        };
        match word.as_str() {
            "end" => {
                p.advance()?;
                return Ok(case);
            }
            "desc" => {
                p.advance()?;
                p.expect_str()?;
            }
            "expect" => {
                p.advance()?;
                let Tok::Word(result) = p.tok.clone() else {
                    return Err(p.error("expected a result"));
                };
                case.expect = match result.as_str() {
                    "pass" => Expect::Pass,
                    "compile_fail" => Expect::CompileFail,
                    "link_fail" => Expect::LinkFail,
                    "compile_or_link_fail" => Expect::CompileOrLinkFail,
                    "validation_fail" => Expect::ValidationFail,
                    "build_successful" => Expect::BuildSuccessful,
                    _ => return Err(p.error("invalid expected result")),
                };
                p.advance()?;
            }
            "version" => {
                p.advance()?;
                let Tok::Int(n) = p.tok.clone() else {
                    return Err(p.error("expected a version number"));
                };
                p.advance()?;
                let es = p.is_word("es");
                if es {
                    p.advance()?;
                }
                case.version = match (n.as_str(), es) {
                    ("100", true) => Version::Es100,
                    ("300", true) => Version::Es300,
                    _ => return Err(p.error("only versions 100 es and 300 es are supported")),
                };
            }
            "require" => {
                p.advance()?;
                case.requirements.push(parse_requirement(p)?);
            }
            "values" => {
                if values_seen {
                    return Err(p.error("multiple value blocks"));
                }
                values_seen = true;
                p.advance()?;
                parse_values(p, &mut case.values)?;
            }
            "output_color" => {
                p.advance()?;
                p.advance()?; // the format's data type
            }
            "both" | "vertex" | "fragment" => {
                p.advance()?;
                let Tok::Source(src) = p.tok.clone() else {
                    return Err(p.error("expected a shader source"));
                };
                p.advance()?;
                match word.as_str() {
                    "both" => {
                        if case.both.is_some() {
                            return Err(p.error("multiple 'both' blocks"));
                        }
                        case.both = Some(src);
                    }
                    "vertex" => case.vertex.push(src),
                    _ => case.fragment.push(src),
                }
            }
            _ => return Err(p.error("unexpected token in case")),
        }
    }
}

fn parse_requirement(p: &mut Parser) -> Result<Requirement, String> {
    let Tok::Word(what) = p.tok.clone() else {
        return Err(p.error("expected a requirement"));
    };
    p.advance()?;
    Ok(match what.as_str() {
        // No GLES2 shader corpus case requires an extension at the pinned
        // revision, and the driver exposes none (plan: global
        // constraints). Reading one is an error until the harness has to
        // decide what such a case means (Task 1 review).
        "extension" => {
            return Err(p.error(
                "'require extension' is not supported by this harness; decide how such a case \
                 is judged before accepting it",
            ));
        }
        "limit" => {
            let name = p.expect_str()?;
            p.expect_punct('>')?;
            let Tok::Int(n) = p.tok.clone() else {
                return Err(p.error("expected a limit value"));
            };
            p.advance()?;
            Requirement::Limit(name, n.parse().map_err(|_| p.error("bad limit value"))?)
        }
        "full_glsl_es_100_support" => Requirement::FullGlslEs100Support,
        "only_glsl_es_100_support" => Requirement::OnlyGlslEs100Support,
        "exactly_one_draw_buffer" => Requirement::ExactlyOneDrawBuffer,
        _ => return Err(p.error("invalid requirement")),
    })
}

/// `values { <storage> <type> <name> = <value or [list]>; ... }`. Only the
/// declarations matter here; the values themselves are skipped.
fn parse_values(p: &mut Parser, block: &mut ValueBlock) -> Result<(), String> {
    p.expect_punct('{')?;
    loop {
        if p.tok == Tok::Punct('}') {
            p.advance()?;
            return Ok(());
        }
        let storage = if p.is_word("uniform") {
            ValueStorage::Uniform
        } else if p.is_word("input") {
            ValueStorage::Input
        } else if p.is_word("output") {
            ValueStorage::Output
        } else {
            return Err(p.error("expected uniform, input or output"));
        };
        p.advance()?;
        let Tok::Word(ty) = p.tok.clone() else {
            return Err(p.error("expected a value type"));
        };
        if !DATA_TYPES.contains(&ty.as_str()) {
            return Err(p.error("unknown value type"));
        }
        p.advance()?;
        let name = match p.tok.clone() {
            Tok::Word(n) | Tok::Str(n) => n,
            _ => return Err(p.error("expected a value name")),
        };
        p.advance()?;
        p.expect_punct('=')?;
        while p.tok != Tok::Punct(';') {
            if p.tok == Tok::Eof {
                return Err(p.error("unterminated value"));
            }
            p.advance()?;
        }
        p.advance()?;
        let value = Value { storage, ty, name };
        match storage {
            ValueStorage::Uniform => block.uniforms.push(value),
            ValueStorage::Input => block.inputs.push(value),
            ValueStorage::Output => block.outputs.push(value),
        }
    }
}

/// `tcu::StringTemplate::specialize`.
fn fill_template(template: &str, params: &BTreeMap<&str, String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let end = rest[start..]
            .find('}')
            .map(|e| start + e)
            .ok_or("no '}' in template parameter")?;
        let param = &rest[start + 2..end];
        let (name, flag) = match param.split_once(':') {
            Some((n, f)) => (n, Some(f)),
            None => (param, None),
        };
        match (params.get(name), flag) {
            (Some(v), Some("single-line")) => out.push_str(&v.replace('\n', " ")),
            (Some(v), None | Some("opt")) => out.push_str(v),
            (None, Some("opt")) => {}
            (None, Some(f)) if f.starts_with("default=") => out.push_str(&f["default=".len()..]),
            (Some(v), Some(f)) if f.starts_with("default=") => out.push_str(v),
            (None, _) => return Err(format!("no value for template parameter '{name}'")),
            (Some(_), Some(f)) => return Err(format!("unrecognized template flag '{f}'")),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// `glu::sl::genCompareFunctions`.
fn gen_compare_functions(out: &mut String, values: &ValueBlock, use_float_types: bool) {
    let found = |ty: &str| values.outputs.iter().any(|v| v.ty == ty);
    if use_float_types {
        let table = [
            (
                "bool",
                "bool isOk (float a, bool b) { return ((a > 0.5) == b); }\n",
            ),
            (
                "bvec2",
                "bool isOk (vec2 a, bvec2 b) { return (greaterThan(a, vec2(0.5)) == b); }\n",
            ),
            (
                "bvec3",
                "bool isOk (vec3 a, bvec3 b) { return (greaterThan(a, vec3(0.5)) == b); }\n",
            ),
            (
                "bvec4",
                "bool isOk (vec4 a, bvec4 b) { return (greaterThan(a, vec4(0.5)) == b); }\n",
            ),
            (
                "int",
                "bool isOk (float a, int b)  { float atemp = a+0.5; return (float(b) <= atemp && atemp <= float(b+1)); }\n",
            ),
            (
                "ivec2",
                "bool isOk (vec2 a, ivec2 b) { return (ivec2(floor(a + 0.5)) == b); }\n",
            ),
            (
                "ivec3",
                "bool isOk (vec3 a, ivec3 b) { return (ivec3(floor(a + 0.5)) == b); }\n",
            ),
            (
                "ivec4",
                "bool isOk (vec4 a, ivec4 b) { return (ivec4(floor(a + 0.5)) == b); }\n",
            ),
            (
                "uint",
                "bool isOk (float a, uint b) { float atemp = a+0.5; return (float(b) <= atemp && atemp <= float(b+1u)); }\n",
            ),
            (
                "uvec2",
                "bool isOk (vec2 a, uvec2 b) { return (uvec2(floor(a + 0.5)) == b); }\n",
            ),
            (
                "uvec3",
                "bool isOk (vec3 a, uvec3 b) { return (uvec3(floor(a + 0.5)) == b); }\n",
            ),
            (
                "uvec4",
                "bool isOk (vec4 a, uvec4 b) { return (uvec4(floor(a + 0.5)) == b); }\n",
            ),
        ];
        for (ty, f) in table {
            if found(ty) {
                out.push_str(f);
            }
        }
    } else {
        for ty in [
            "bool", "bvec2", "bvec3", "bvec4", "int", "ivec2", "ivec3", "ivec4", "uint", "uvec2",
            "uvec3", "uvec4",
        ] {
            if found(ty) {
                let pad = match ty.len() {
                    3 => "     ",
                    4 => "   ",
                    _ => " ",
                };
                let _ = writeln!(out, "bool isOk ({ty} a, {ty} b){pad}{{ return (a == b); }}");
            }
        }
    }
    let vec_cmp = |n: &str| {
        format!(
            "bool isOk ({n} a, {n} b, float eps) {{ return all(lessThanEqual(abs(a-b), (eps*abs(b) + eps))); }}\n"
        )
    };
    if found("float") {
        out.push_str("bool isOk (float a, float b, float eps) { return (abs(a-b) <= (eps*abs(b) + eps)); }\n");
    }
    for ty in ["vec2", "vec3", "vec4"] {
        if found(ty) {
            out.push_str(&vec_cmp(ty));
        }
    }
    let mats = [
        ("mat2", 2, "vec2"),
        ("mat2x3", 2, "vec3"),
        ("mat2x4", 2, "vec4"),
        ("mat3x2", 3, "vec2"),
        ("mat3", 3, "vec3"),
        ("mat3x4", 3, "vec4"),
        ("mat4x2", 4, "vec2"),
        ("mat4x3", 4, "vec3"),
        ("mat4", 4, "vec4"),
    ];
    for (ty, cols, col) in mats {
        if found(ty) {
            let diff = match cols {
                2 => "max(abs(a[0]-b[0]), abs(a[1]-b[1]))".to_string(),
                3 => "max(max(abs(a[0]-b[0]), abs(a[1]-b[1])), abs(a[2]-b[2]))".to_string(),
                _ => {
                    "max(max(abs(a[0]-b[0]), abs(a[1]-b[1])), max(abs(a[2]-b[2]), abs(a[3]-b[3])))"
                        .to_string()
                }
            };
            let _ = writeln!(
                out,
                "bool isOk ({ty} a, {ty} b, float eps) {{ {col} diff = {diff}; return all(lessThanEqual(diff, {col}(eps))); }}"
            );
        }
    }
}

/// `genCompareOp`.
fn gen_compare_op(out: &mut String, dst: &str, values: &ValueBlock, non_float_prefix: &str) {
    let mut first = true;
    for v in &values.outputs {
        out.push_str(if first {
            "bool RES = "
        } else {
            "RES = RES && "
        });
        first = false;
        if scalar_type(&v.ty) == Scalar::Float {
            let _ = writeln!(out, "isOk({}, ref_{}, 0.05);", v.name, v.name);
        } else {
            let _ = writeln!(out, "isOk({non_float_prefix}{}, ref_{});", v.name, v.name);
        }
    }
    if first {
        let _ = writeln!(out, "{dst} = vec4(1.0);");
    } else {
        let _ = writeln!(out, "{dst} = vec4(RES, RES, RES, 1.0);");
    }
}

/// `genVertexShader`: the partner vertex shader of a fragment-only case.
fn gen_vertex_shader(version: Version, values: &ValueBlock) -> String {
    let (vin, vout) = (version.vertex_in(), version.vertex_out());
    let mut s = String::new();
    let _ = writeln!(s, "{}", version.declaration());
    s.push_str("precision highp float;\nprecision highp int;\n\n");
    let _ = writeln!(s, "{vin} highp vec4 dEQP_Position;");
    for v in &values.inputs {
        let ft = float_type(&v.ty);
        let _ = writeln!(s, "{vin} {ft} a_{};", v.name);
        if scalar_type(&v.ty) == Scalar::Float {
            let _ = writeln!(s, "{vout} {ft} {};", v.name);
        } else {
            let _ = writeln!(s, "{vout} {ft} v_{};", v.name);
        }
    }
    s.push_str("\nvoid main()\n{\n    gl_Position = dEQP_Position;\n");
    for v in &values.inputs {
        if scalar_type(&v.ty) == Scalar::Float {
            let _ = writeln!(s, "    {} = a_{};", v.name, v.name);
        } else {
            let _ = writeln!(s, "    v_{} = a_{};", v.name, v.name);
        }
    }
    s.push_str("}\n");
    s
}

/// `genFragmentShader`: the partner fragment shader of a vertex-only case
/// (`mediump` in GLSL ES 1.00, `highp` in 3.00).
fn gen_fragment_shader(version: Version, values: &ValueBlock) -> String {
    let fin = version.fragment_in();
    let prec = if version == Version::Es100 { "mediump" } else { "highp" };
    let mut s = String::new();
    let _ = writeln!(s, "{}", version.declaration());
    let _ = write!(s, "precision {prec} float;\nprecision {prec} int;\n\n");
    if version.in_out() {
        s.push_str(version.frag_color_declaration());
        s.push('\n');
    }
    gen_compare_functions(&mut s, values, true);
    s.push('\n');
    for v in &values.outputs {
        let ft = float_type(&v.ty);
        if scalar_type(&v.ty) == Scalar::Float {
            let _ = writeln!(s, "{fin} {ft} {};", v.name);
        } else {
            let _ = writeln!(s, "{fin} {ft} v_{};", v.name);
        }
        let _ = writeln!(s, "uniform {} ref_{};", v.ty, v.name);
    }
    s.push_str("\nvoid main()\n{\n    ");
    gen_compare_op(&mut s, version.frag_color(), values, "v_");
    s.push_str("}\n");
    s
}

/// `specializeVertexShader` (a `both` case's vertex half).
fn specialize_vertex(version: Version, src: &str, values: &ValueBlock) -> Result<String, String> {
    let (vin, vout) = (version.vertex_in(), version.vertex_out());
    let mut decl = format!("{vin} highp vec4 dEQP_Position;\n");
    let mut setup = String::new();
    let mut output = String::from("gl_Position = dEQP_Position;\n");
    for v in &values.inputs {
        let ft = float_type(&v.ty);
        if scalar_type(&v.ty) == Scalar::Float {
            let _ = writeln!(decl, "{vin} {ft} {};", v.name);
        } else {
            let _ = writeln!(decl, "{vin} {ft} a_{};", v.name);
            let _ = writeln!(setup, "{} {} = {}(a_{});", v.ty, v.name, v.ty, v.name);
        }
    }
    for v in &values.outputs {
        let ft = float_type(&v.ty);
        if scalar_type(&v.ty) == Scalar::Float {
            let _ = writeln!(decl, "{vout} {ft} {};", v.name);
        } else {
            let _ = writeln!(decl, "{vout} {ft} v_{};", v.name);
            let _ = writeln!(decl, "{} {};", v.ty, v.name);
            let _ = writeln!(output, "v_{} = {ft}({});", v.name, v.name);
        }
    }
    let params = BTreeMap::from([
        ("DECLARATIONS", decl),
        ("SETUP", setup),
        ("OUTPUT", output),
        ("POSITION_FRAG_COLOR", "gl_Position".to_string()),
    ]);
    fill_template(src, &params)
}

/// `specializeFragmentShader` (a `both` case's fragment half).
fn specialize_fragment(version: Version, src: &str, values: &ValueBlock) -> Result<String, String> {
    let fin = version.fragment_in();
    let mut decl = String::new();
    let mut setup = String::new();
    let mut output = String::new();
    gen_compare_functions(&mut decl, values, false);
    gen_compare_op(&mut output, version.frag_color(), values, "");
    decl.push_str(version.frag_color_declaration());
    for v in &values.inputs {
        let ft = float_type(&v.ty);
        if scalar_type(&v.ty) == Scalar::Float {
            let _ = writeln!(decl, "{fin} {ft} {};", v.name);
        } else {
            let _ = writeln!(decl, "{fin} {ft} v_{};", v.name);
            let offset = if is_int_or_ivec(&v.ty) {
                " * 1.0025"
            } else {
                ""
            };
            let _ = writeln!(
                setup,
                "{} {} = {}(v_{}{offset});",
                v.ty, v.name, v.ty, v.name
            );
        }
    }
    for v in &values.outputs {
        let _ = writeln!(decl, "uniform {} ref_{};", v.ty, v.name);
        let _ = writeln!(decl, "{} {};", v.ty, v.name);
    }
    let params = BTreeMap::from([
        ("DECLARATIONS", decl),
        ("SETUP", setup),
        ("OUTPUT", output),
        ("POSITION_FRAG_COLOR", version.frag_color().to_string()),
    ]);
    fill_template(src, &params)
}

/// `generateUniformDeclarations`.
fn uniform_declarations(out: &mut String, values: &ValueBlock) {
    for v in &values.uniforms {
        if !v.name.contains('.') {
            let _ = writeln!(out, "uniform {} {};", v.ty, v.name);
        }
    }
}

/// `generateVertexSpecialization` (a complete case's vertex shader).
fn complete_vertex(version: Version, src: &str, values: &ValueBlock) -> Result<String, String> {
    let vin = version.vertex_in();
    let mut decl = format!("{vin} highp vec4 dEQP_Position;\n");
    let mut setup = String::new();
    for v in &values.inputs {
        if scalar_type(&v.ty) == Scalar::Float {
            let _ = writeln!(decl, "{vin} {} {};", v.ty, v.name);
        } else {
            let _ = writeln!(decl, "{vin} {} a_{};", float_type(&v.ty), v.name);
            let _ = writeln!(setup, "{} {} = {}(a_{});", v.ty, v.name, v.ty, v.name);
        }
    }
    uniform_declarations(&mut decl, values);
    let params = BTreeMap::from([
        ("VERTEX_DECLARATIONS", decl),
        ("VERTEX_SETUP", setup),
        (
            "VERTEX_OUTPUT",
            "gl_Position = dEQP_Position;\n".to_string(),
        ),
    ]);
    fill_template(src, &params)
}

/// `generateFragmentSpecialization` (a complete case's fragment shader).
fn complete_fragment(version: Version, src: &str, values: &ValueBlock) -> Result<String, String> {
    let mut decl = String::new();
    let mut output = String::new();
    gen_compare_functions(&mut decl, values, false);
    gen_compare_op(&mut output, version.frag_color(), values, "");
    decl.push_str(version.frag_color_declaration());
    for v in &values.outputs {
        let _ = writeln!(decl, "uniform {} ref_{};", v.ty, v.name);
        let _ = writeln!(decl, "{} {};", v.ty, v.name);
    }
    uniform_declarations(&mut decl, values);
    let params = BTreeMap::from([
        ("FRAGMENT_DECLARATIONS", decl),
        ("FRAGMENT_OUTPUT", output),
        ("FRAG_COLOR", version.frag_color().to_string()),
    ]);
    fill_template(src, &params)
}

fn specialize(path: &[String], raw: RawCase, out: &mut Vec<Case>) -> Result<(), String> {
    let base = format!("{}.{}", path.join("."), raw.name);
    if let Some(both) = &raw.both {
        if !raw.vertex.is_empty() || !raw.fragment.is_empty() {
            return Err("'both' cannot be mixed with other shader stages".into());
        }
        out.push(Case {
            name: format!("{base}_vertex"),
            expect: raw.expect,
            version: raw.version,
            requirements: raw.requirements.clone(),
            shaders: vec![
                (Stage::Vertex, specialize_vertex(raw.version, both, &raw.values)?),
                (Stage::Fragment, gen_fragment_shader(raw.version, &raw.values)),
            ],
        });
        out.push(Case {
            name: format!("{base}_fragment"),
            expect: raw.expect,
            version: raw.version,
            requirements: raw.requirements,
            shaders: vec![
                (Stage::Vertex, gen_vertex_shader(raw.version, &raw.values)),
                (Stage::Fragment, specialize_fragment(raw.version, both, &raw.values)?),
            ],
        });
    } else {
        let mut shaders = Vec::new();
        for src in &raw.vertex {
            shaders.push((Stage::Vertex, complete_vertex(raw.version, src, &raw.values)?));
        }
        for src in &raw.fragment {
            shaders.push((Stage::Fragment, complete_fragment(raw.version, src, &raw.values)?));
        }
        out.push(Case {
            name: base,
            expect: raw.expect,
            version: raw.version,
            requirements: raw.requirements,
            shaders,
        });
    }
    Ok(())
}

#[cfg(test)]
mod format_tests {
    use super::*;

    #[test]
    fn both_cases_split_and_specialize() {
        let text = r#"
# comment
group g "desc"
    case c
        expect compile_fail
        values { output float out0 = 1.0; input int in0 = [ 1 | 2 ]; }
        both ""
            precision mediump float;
            ${DECLARATIONS:single-line}
            void main() { ${POSITION_FRAG_COLOR} = vec4(1.0); }
        ""
    end
end
"#;
        let cases = parse_file("f", text).unwrap();
        let names: Vec<_> = cases.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["f.g.c_vertex", "f.g.c_fragment"]);
        assert_eq!(cases[0].expect, Expect::CompileFail);
        let (stage, vs) = &cases[0].shaders[0];
        assert_eq!(*stage, Stage::Vertex);
        assert!(
            vs.starts_with("precision mediump float;\nattribute highp vec4 dEQP_Position; "),
            "{vs}"
        );
        assert!(vs.contains("gl_Position = vec4(1.0);"), "{vs}");
        let (_, fs) = &cases[1].shaders[1];
        assert!(fs.contains("gl_FragColor = vec4(1.0);"), "{fs}");
        assert!(!fs.contains("${"), "{fs}");
    }
}
