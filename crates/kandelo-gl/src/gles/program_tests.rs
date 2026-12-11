//! Shader and program objects over `FakeDevice` (OpenGL ES 2.0.25 §2.10,
//! §6.1.8): their lifecycle, the shared name space, the source copy,
//! relinking and deferred deletion, attribute bindings, the reflection
//! queries, precision formats and validation. All of it is answered from
//! the model: no test here sees a kgpu call.

use super::tests::{Gl, ints};
use super::*;
use core::ffi::c_char;
use std::ffi::CString;
use std::string::String;
use std::vec::Vec;

const VS: &str = "attribute vec4 pos;\nattribute mat2 m;\nuniform mat4 mvp;\n\
                  void main() { gl_Position = mvp * pos + vec4(m[0], m[1]); }\n";
const FS: &str = "precision mediump float;\nuniform vec4 color;\nuniform sampler2D tex;\n\
                  void main() { gl_FragColor = color * texture2D(tex, vec2(0.0)); }\n";
const BROKEN: &str = "void main() { this is not glsl }\n";

fn error(g: &mut Gl) -> GLenum {
    get_error(g)
}

fn sources(g: &mut Gl, shader: GLuint, parts: &[&str]) {
    let owned: Vec<CString> = parts.iter().map(|p| CString::new(*p).unwrap()).collect();
    let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    unsafe { shader_source(g, shader, ptrs.len() as GLsizei, ptrs.as_ptr(), core::ptr::null()) }
}

fn shader(g: &mut Gl, kind: GLenum, text: &str) -> GLuint {
    let s = create_shader(g, kind);
    assert_ne!(s, 0);
    sources(g, s, &[text]);
    compile_shader(g, s);
    s
}

/// A program of `vs` and `fs`, linked, and its two shaders.
fn program_of(g: &mut Gl, vs: &str, fs: &str) -> (GLuint, GLuint, GLuint) {
    let v = shader(g, GL_VERTEX_SHADER, vs);
    let f = shader(g, GL_FRAGMENT_SHADER, fs);
    let p = create_program(g);
    assert_ne!(p, 0);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    link_program(g, p);
    (p, v, f)
}

fn siv(g: &mut Gl, s: GLuint, pname: GLenum) -> GLint {
    get_shader(g, s, pname).unwrap_or_else(|| panic!("glGetShaderiv {pname:#x}: {:#x}", error(g)))
}

fn piv(g: &mut Gl, p: GLuint, pname: GLenum) -> GLint {
    get_program(g, p, pname).unwrap_or_else(|| panic!("glGetProgramiv {pname:#x}: {:#x}", error(g)))
}

/// Calls a string query with a `size`-byte buffer prefilled with `x`:
/// the bytes, and the length it reported (-7 when it wrote none).
fn string_query(size: usize, f: impl FnOnce(GLsizei, *mut GLsizei, *mut GLchar)) -> (Vec<u8>, GLsizei) {
    let mut buf = vec![b'x'; size.max(1)];
    let mut len: GLsizei = -7;
    f(size as GLsizei, &mut len, buf.as_mut_ptr().cast());
    (buf, len)
}

/// The text a string query wrote, up to its terminator.
fn text(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).expect("a NUL terminator");
    String::from_utf8(buf[..end].to_vec()).unwrap()
}

fn shader_log(g: &mut Gl, s: GLuint) -> String {
    let (buf, _) = string_query(1 << 16, |n, l, b| unsafe { get_shader_info_log(g, s, n, l, b) });
    text(&buf)
}

fn program_log(g: &mut Gl, p: GLuint) -> String {
    let (buf, _) = string_query(1 << 16, |n, l, b| unsafe { get_program_info_log(g, p, n, l, b) });
    text(&buf)
}

fn shader_text(g: &mut Gl, s: GLuint) -> String {
    let (buf, _) = string_query(1 << 16, |n, l, b| unsafe { get_shader_source(g, s, n, l, b) });
    text(&buf)
}

/// `glGetActiveUniform` or `glGetActiveAttrib` with room for any name.
fn active(g: &mut Gl, uniform: bool, p: GLuint, i: GLuint) -> (String, GLint, GLenum) {
    let (mut size, mut ty) = (-7, 0);
    let (buf, len) = string_query(256, |n, l, b| unsafe {
        if uniform {
            get_active_uniform(g, p, i, n, l, &mut size, &mut ty, b)
        } else {
            get_active_attrib(g, p, i, n, l, &mut size, &mut ty, b)
        }
    });
    let name = text(&buf);
    assert_eq!(len as usize, name.len());
    (name, size, ty)
}

fn uniform_location(g: &mut Gl, p: GLuint, name: &str) -> GLint {
    let c = CString::new(name).unwrap();
    unsafe { get_uniform_location(g, p, c.as_ptr()) }
}

fn attrib_location(g: &mut Gl, p: GLuint, name: &str) -> GLint {
    let c = CString::new(name).unwrap();
    unsafe { get_attrib_location(g, p, c.as_ptr()) }
}

fn bind_attrib(g: &mut Gl, p: GLuint, index: GLuint, name: &str) {
    let c = CString::new(name).unwrap();
    unsafe { bind_attrib_location(g, p, index, c.as_ptr()) }
}

fn attached(g: &mut Gl, p: GLuint) -> Vec<GLuint> {
    let mut names = [0; 4];
    let mut count = -7;
    unsafe { get_attached_shaders(g, p, 4, &mut count, names.as_mut_ptr()) };
    names[..count as usize].to_vec()
}

/// The uniform names of the program the context uses, as its executable
/// reports them.
fn executable_uniforms(g: &mut Gl) -> Option<Vec<String>> {
    state(g, |s| s.executable().map(|e| e.uniforms.iter().map(|u| u.name.clone()).collect())).unwrap()
}

#[test]
fn shader_program_lifecycle() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let v = create_shader(g, GL_VERTEX_SHADER);
    let f = create_shader(g, GL_FRAGMENT_SHADER);
    assert!(v != 0 && f != 0 && v != f);
    assert_eq!((is_shader(g, v), is_shader(g, f), is_program(g, v)), (GL_TRUE, GL_TRUE, GL_FALSE));
    // A new shader: its type, nothing flagged, not compiled, no log and
    // no source (§2.10.6).
    assert_eq!(siv(g, v, GL_SHADER_TYPE), GL_VERTEX_SHADER as GLint);
    assert_eq!(siv(g, f, GL_SHADER_TYPE), GL_FRAGMENT_SHADER as GLint);
    for pname in [GL_DELETE_STATUS, GL_COMPILE_STATUS, GL_INFO_LOG_LENGTH, GL_SHADER_SOURCE_LENGTH] {
        assert_eq!(siv(g, v, pname), 0, "{pname:#x}");
    }
    // Compiling: status and log.
    sources(g, v, &[VS]);
    compile_shader(g, v);
    assert_eq!(siv(g, v, GL_COMPILE_STATUS), GL_TRUE as GLint);
    sources(g, f, &[BROKEN]);
    compile_shader(g, f);
    assert_eq!(siv(g, f, GL_COMPILE_STATUS), GL_FALSE as GLint);
    let log = shader_log(g, f);
    assert!(log.starts_with("ERROR: 0:1: "), "{log}");
    assert_eq!(siv(g, f, GL_INFO_LOG_LENGTH), log.len() as GLint + 1);
    // A failed compile loses the earlier one (§2.10.1); a good one wins it
    // back. Changing the source changes neither status nor code.
    sources(g, f, &[FS]);
    assert_eq!(siv(g, f, GL_COMPILE_STATUS), GL_FALSE as GLint);
    compile_shader(g, f);
    assert_eq!(siv(g, f, GL_COMPILE_STATUS), GL_TRUE as GLint);
    sources(g, v, &[BROKEN]);
    assert_eq!(siv(g, v, GL_COMPILE_STATUS), GL_TRUE as GLint);
    sources(g, v, &[VS]);

    let p = create_program(g);
    assert!(p != 0 && p != v && p != f);
    assert_eq!((is_program(g, p), is_shader(g, p)), (GL_TRUE, GL_FALSE));
    for pname in [
        GL_DELETE_STATUS,
        GL_LINK_STATUS,
        GL_VALIDATE_STATUS,
        GL_INFO_LOG_LENGTH,
        GL_ATTACHED_SHADERS,
        GL_ACTIVE_ATTRIBUTES,
        GL_ACTIVE_ATTRIBUTE_MAX_LENGTH,
        GL_ACTIVE_UNIFORMS,
        GL_ACTIVE_UNIFORM_MAX_LENGTH,
    ] {
        assert_eq!(piv(g, p, pname), 0, "{pname:#x}");
    }
    // One shader: the link fails and says why.
    attach_shader(g, p, v);
    assert_eq!((piv(g, p, GL_ATTACHED_SHADERS), attached(g, p)), (1, vec![v]));
    link_program(g, p);
    assert_eq!(error(g), GL_NO_ERROR);
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_FALSE as GLint);
    let log = program_log(g, p);
    assert!(log.starts_with("ERROR: 0:0: ") && log.contains("fragment shader"), "{log}");
    assert_eq!(piv(g, p, GL_INFO_LOG_LENGTH), log.len() as GLint + 1);
    use_program(g, p);
    assert_eq!(error(g), GL_INVALID_OPERATION);
    assert_eq!(ints(g, GL_CURRENT_PROGRAM), [0]);
    // Both: it links and can be used.
    attach_shader(g, p, f);
    assert_eq!(attached(g, p), [v, f]);
    link_program(g, p);
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_TRUE as GLint, "{}", program_log(g, p));
    use_program(g, p);
    assert_eq!(error(g), GL_NO_ERROR);
    assert_eq!(ints(g, GL_CURRENT_PROGRAM), [p as i32]);
    assert_eq!(executable_uniforms(g).unwrap(), ["mvp", "color", "tex"]);
    // Detaching does not change the program's executable (§2.10.3).
    detach_shader(g, p, v);
    assert_eq!((attached(g, p), piv(g, p, GL_LINK_STATUS)), (vec![f], GL_TRUE as GLint));
    use_program(g, 0);
    assert_eq!((ints(g, GL_CURRENT_PROGRAM), executable_uniforms(g)), (vec![0], None));
    delete_program(g, p);
    delete_shader(g, v);
    // The fragment shader was attached to p, so deleting p detached it.
    assert_eq!((is_program(g, p), is_shader(g, v), is_shader(g, f)), (GL_FALSE, GL_FALSE, GL_TRUE));
    delete_shader(g, f);
    assert_eq!(is_shader(g, f), GL_FALSE);
    assert_eq!(error(g), GL_NO_ERROR);
    // Release is a hint; compiling still works afterwards (§2.10.1).
    release_shader_compiler(g);
    let s = shader(g, GL_VERTEX_SHADER, VS);
    assert_eq!((siv(g, s, GL_COMPILE_STATUS), error(g)), (GL_TRUE as GLint, GL_NO_ERROR));
}

#[test]
fn shared_namespace_errors() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    // An unknown type is GL_INVALID_ENUM, and makes nothing.
    assert_eq!(create_shader(g, GL_TEXTURE_2D), 0);
    assert_eq!(error(g), GL_INVALID_ENUM);
    let s = create_shader(g, GL_VERTEX_SHADER);
    let p = create_program(g);
    let s2 = create_shader(g, GL_FRAGMENT_SHADER);
    // One name space: every name is distinct.
    assert!(s != p && p != s2 && s != s2);
    let unknown = s.max(p).max(s2) + 100;
    let expect = |g: &mut Gl, what: &str, want: GLenum| assert_eq!(error(g), want, "{what}");
    // Shader functions: an unknown name is GL_INVALID_VALUE (0 too), a
    // program's name GL_INVALID_OPERATION.
    for (name, want) in [(unknown, GL_INVALID_VALUE), (0, GL_INVALID_VALUE), (p, GL_INVALID_OPERATION)] {
        sources(g, name, &[VS]);
        expect(g, "glShaderSource", want);
        compile_shader(g, name);
        expect(g, "glCompileShader", want);
        assert_eq!(get_shader(g, name, GL_SHADER_TYPE), None);
        expect(g, "glGetShaderiv", want);
        let (buf, len) = string_query(8, |n, l, b| unsafe { get_shader_info_log(g, name, n, l, b) });
        assert_eq!((buf, len), (vec![b'x'; 8], -7), "an error writes nothing");
        expect(g, "glGetShaderInfoLog", want);
        let _ = string_query(8, |n, l, b| unsafe { get_shader_source(g, name, n, l, b) });
        expect(g, "glGetShaderSource", want);
        if name != 0 {
            delete_shader(g, name);
            expect(g, "glDeleteShader", want);
        }
        attach_shader(g, p, name);
        expect(g, "glAttachShader shader", want);
        detach_shader(g, p, name);
        expect(g, "glDetachShader shader", want);
    }
    // Program functions: the same with a shader's name.
    for (name, want) in [(unknown, GL_INVALID_VALUE), (s, GL_INVALID_OPERATION)] {
        attach_shader(g, name, s2);
        expect(g, "glAttachShader program", want);
        detach_shader(g, name, s2);
        expect(g, "glDetachShader program", want);
        link_program(g, name);
        expect(g, "glLinkProgram", want);
        validate_program(g, name);
        expect(g, "glValidateProgram", want);
        use_program(g, name);
        expect(g, "glUseProgram", want);
        delete_program(g, name);
        expect(g, "glDeleteProgram", want);
        assert_eq!(get_program(g, name, GL_LINK_STATUS), None);
        expect(g, "glGetProgramiv", want);
        let _ = string_query(8, |n, l, b| unsafe { get_program_info_log(g, name, n, l, b) });
        expect(g, "glGetProgramInfoLog", want);
        let mut count = -7;
        unsafe { get_attached_shaders(g, name, 1, &mut count, &mut 0) };
        assert_eq!(count, -7);
        expect(g, "glGetAttachedShaders", want);
        bind_attrib(g, name, 0, "a");
        expect(g, "glBindAttribLocation", want);
        assert_eq!(uniform_location(g, name, "u"), -1);
        expect(g, "glGetUniformLocation", want);
        assert_eq!(attrib_location(g, name, "a"), -1);
        expect(g, "glGetAttribLocation", want);
        let (mut size, mut ty) = (-7, 7);
        unsafe { get_active_uniform(g, name, 0, 0, core::ptr::null_mut(), &mut size, &mut ty, core::ptr::null_mut()) };
        expect(g, "glGetActiveUniform", want);
        unsafe { get_active_attrib(g, name, 0, 0, core::ptr::null_mut(), &mut size, &mut ty, core::ptr::null_mut()) };
        expect(g, "glGetActiveAttrib", want);
        assert_eq!((size, ty), (-7, 7));
    }
    // Zero is silently ignored by the deletes and is "no program" to
    // UseProgram (§2.10.1, §2.10.3); no object is named zero.
    delete_shader(g, 0);
    delete_program(g, 0);
    use_program(g, 0);
    assert_eq!(error(g), GL_NO_ERROR);
    assert_eq!((is_shader(g, 0), is_program(g, 0)), (GL_FALSE, GL_FALSE));
    assert_eq!((is_shader(g, unknown), is_program(g, unknown)), (GL_FALSE, GL_FALSE));
    assert_eq!(error(g), GL_NO_ERROR);
    // Attaching twice, or a second shader of a type (§2.10.3).
    attach_shader(g, p, s);
    assert_eq!(error(g), GL_NO_ERROR);
    attach_shader(g, p, s);
    assert_eq!(error(g), GL_INVALID_OPERATION);
    let s3 = create_shader(g, GL_VERTEX_SHADER);
    attach_shader(g, p, s3);
    assert_eq!(error(g), GL_INVALID_OPERATION);
    detach_shader(g, p, s3);
    assert_eq!(error(g), GL_INVALID_OPERATION, "not attached");
    assert_eq!(attached(g, p), [s]);
    // Bad enums and values.
    assert_eq!(get_shader(g, s, GL_LINK_STATUS), None);
    assert_eq!(error(g), GL_INVALID_ENUM);
    assert_eq!(get_program(g, p, GL_COMPILE_STATUS), None);
    assert_eq!(error(g), GL_INVALID_ENUM);
    let mut count = -7;
    unsafe { get_attached_shaders(g, p, -1, &mut count, &mut 0) };
    assert_eq!((error(g), count), (GL_INVALID_VALUE, -7));
    let _ = string_query(8, |_, l, b| unsafe { get_shader_info_log(g, s, -1, l, b) });
    assert_eq!(error(g), GL_INVALID_VALUE);
    let _ = string_query(8, |_, l, b| unsafe { get_shader_source(g, s, -1, l, b) });
    assert_eq!(error(g), GL_INVALID_VALUE);
    let _ = string_query(8, |_, l, b| unsafe { get_program_info_log(g, p, -1, l, b) });
    assert_eq!(error(g), GL_INVALID_VALUE);
    // No binary formats: any format is GL_INVALID_ENUM (§2.10.2).
    shader_binary(g, 1, &s, 0x1234, core::ptr::null(), 0);
    assert_eq!(error(g), GL_INVALID_ENUM);
    release_shader_compiler(g);
    assert_eq!(error(g), GL_NO_ERROR);
}

#[test]
fn source_copied_at_call() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let s = create_shader(g, GL_VERTEX_SHADER);
    // Three strings: one with an explicit length short of its padding,
    // one NUL-terminated by a negative length, one by a NULL-free length
    // array entry of -1. The caller frees them right after the call.
    let head = b"void main() {PADDING".to_vec();
    let mid = CString::new(" gl_Position = ").unwrap();
    let tail = b"vec4(0.0); }\nXX".to_vec();
    let mut owned = [head, mid.into_bytes_with_nul(), tail];
    let ptrs: Vec<*const c_char> = owned.iter().map(|b| b.as_ptr().cast()).collect();
    let lengths = [13, -5, 13];
    unsafe { shader_source(g, s, 3, ptrs.as_ptr(), lengths.as_ptr()) };
    assert_eq!(error(g), GL_NO_ERROR);
    for b in owned.iter_mut() {
        b.fill(b'#');
    }
    drop(owned);
    let expected = "void main() { gl_Position = vec4(0.0); }\n";
    assert_eq!(siv(g, s, GL_SHADER_SOURCE_LENGTH), expected.len() as GLint + 1);
    assert_eq!(shader_text(g, s), expected);
    compile_shader(g, s);
    assert_eq!(siv(g, s, GL_COMPILE_STATUS), GL_TRUE as GLint, "{}", shader_log(g, s));
    // Sizes: room for all, all but the terminator, one byte, none.
    let (buf, len) = string_query(expected.len() + 1, |n, l, b| unsafe { get_shader_source(g, s, n, l, b) });
    assert_eq!((text(&buf), len), (expected.to_string(), expected.len() as GLsizei));
    let (buf, len) = string_query(expected.len(), |n, l, b| unsafe { get_shader_source(g, s, n, l, b) });
    assert_eq!((text(&buf), len), (expected[..expected.len() - 1].to_string(), expected.len() as GLsizei - 1));
    let (buf, len) = string_query(1, |n, l, b| unsafe { get_shader_source(g, s, n, l, b) });
    assert_eq!((buf, len), (vec![0], 0));
    let (buf, len) = string_query(0, |n, l, b| unsafe { get_shader_source(g, s, n, l, b) });
    assert_eq!((buf, len), (vec![b'x'], 0), "bufSize 0 writes no byte");
    // A NULL length writes no length.
    let mut buf = [b'x'; 4];
    unsafe { get_shader_source(g, s, 4, core::ptr::null_mut(), buf.as_mut_ptr().cast()) };
    assert_eq!(&buf, b"voi\0");
    // A NULL lengths array: every string is NUL-terminated. Replacing the
    // source keeps the compiled code and its status (§2.10.1).
    sources(g, s, &["a", "", "bc"]);
    assert_eq!((shader_text(g, s), siv(g, s, GL_SHADER_SOURCE_LENGTH)), ("abc".to_string(), 4));
    assert_eq!(siv(g, s, GL_COMPILE_STATUS), GL_TRUE as GLint);
    // No strings at all is an empty source, still a source.
    unsafe { shader_source(g, s, 0, core::ptr::null(), core::ptr::null()) };
    assert_eq!((error(g), siv(g, s, GL_SHADER_SOURCE_LENGTH), shader_text(g, s)), (GL_NO_ERROR, 1, String::new()));
    // Errors leave the source as it was.
    sources(g, s, &["kept"]);
    unsafe { shader_source(g, s, -1, core::ptr::null(), core::ptr::null()) };
    assert_eq!(error(g), GL_INVALID_VALUE);
    // A NULL array, or a NULL string in it, is GL_INVALID_VALUE (GLES
    // leaves it undefined; the driver never reads through NULL).
    unsafe { shader_source(g, s, 1, core::ptr::null(), core::ptr::null()) };
    assert_eq!(error(g), GL_INVALID_VALUE);
    let one = CString::new("x").unwrap();
    let with_null = [one.as_ptr(), core::ptr::null()];
    unsafe { shader_source(g, s, 2, with_null.as_ptr(), core::ptr::null()) };
    assert_eq!(error(g), GL_INVALID_VALUE);
    assert_eq!(shader_text(g, s), "kept");
    // Each string is its own source string number in the log (§3.2).
    sources(g, s, &["void main() {\n", "  float x = undeclared;\n", "}\n"]);
    compile_shader(g, s);
    let log = shader_log(g, s);
    assert!(log.starts_with("ERROR: 1:1: "), "{log}");
}

#[test]
fn relink_failure_keeps_previous_executable() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, v, f) = program_of(g, VS, FS);
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_TRUE as GLint);
    use_program(g, p);
    let before = executable_uniforms(g).unwrap();
    // Relink with only the vertex shader: the link fails, and with it
    // every answer of the program's own (§2.10.3: information about a
    // previous link is lost), but the executable stays in use.
    detach_shader(g, p, f);
    link_program(g, p);
    assert_eq!(error(g), GL_NO_ERROR);
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_FALSE as GLint);
    assert_eq!((piv(g, p, GL_ACTIVE_UNIFORMS), piv(g, p, GL_ACTIVE_ATTRIBUTES)), (0, 0));
    assert_eq!((piv(g, p, GL_ACTIVE_UNIFORM_MAX_LENGTH), piv(g, p, GL_ACTIVE_ATTRIBUTE_MAX_LENGTH)), (0, 0));
    assert_eq!(uniform_location(g, p, "mvp"), -1);
    assert_eq!(error(g), GL_INVALID_OPERATION);
    assert_eq!(attrib_location(g, p, "pos"), -1);
    assert_eq!(error(g), GL_INVALID_OPERATION);
    assert_eq!(ints(g, GL_CURRENT_PROGRAM), [p as i32]);
    assert_eq!(executable_uniforms(g).unwrap(), before);
    // Using it again is refused and changes nothing.
    use_program(g, p);
    assert_eq!(error(g), GL_INVALID_OPERATION);
    assert_eq!((ints(g, GL_CURRENT_PROGRAM), executable_uniforms(g).unwrap()), (vec![p as i32], before.clone()));
    // A successful relink of the program in use installs the new
    // executable at once.
    let f2 = shader(g, GL_FRAGMENT_SHADER, "precision mediump float; uniform float other;\n\
                                            void main() { gl_FragColor = vec4(other); }");
    attach_shader(g, p, f2);
    link_program(g, p);
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_TRUE as GLint);
    assert_eq!(executable_uniforms(g).unwrap(), ["mvp", "other"]);
    // A relink the GLSL link rules fail (a varying the vertex shader does
    // not declare, §4.3.5) keeps it too.
    detach_shader(g, p, f2);
    let f3 = shader(g, GL_FRAGMENT_SHADER, "precision mediump float; varying vec4 nowhere;\n\
                                            void main() { gl_FragColor = nowhere; }");
    assert_eq!(siv(g, f3, GL_COMPILE_STATUS), GL_TRUE as GLint);
    attach_shader(g, p, f3);
    link_program(g, p);
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_FALSE as GLint);
    assert!(program_log(g, p).contains("nowhere"), "{}", program_log(g, p));
    assert_eq!(executable_uniforms(g).unwrap(), ["mvp", "other"]);
    // Once removed from use, a failed program cannot come back until it
    // links.
    detach_shader(g, p, v);
    link_program(g, p);
    use_program(g, 0);
    use_program(g, p);
    assert_eq!(error(g), GL_INVALID_OPERATION);
    assert_eq!((ints(g, GL_CURRENT_PROGRAM), executable_uniforms(g)), (vec![0], None));
}

#[test]
fn deferred_deletes() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, v, f) = program_of(g, VS, FS);
    // An attached shader is only flagged (§2.10.1): it still answers.
    delete_shader(g, v);
    assert_eq!(error(g), GL_NO_ERROR);
    assert_eq!((is_shader(g, v), siv(g, v, GL_DELETE_STATUS)), (GL_TRUE, GL_TRUE as GLint));
    assert_eq!(siv(g, v, GL_COMPILE_STATUS), GL_TRUE as GLint);
    // Flagging twice is harmless.
    delete_shader(g, v);
    assert_eq!(error(g), GL_NO_ERROR);
    // Attached to a second program, it lives until detached from both.
    let q = create_program(g);
    attach_shader(g, q, v);
    detach_shader(g, p, v);
    assert_eq!(is_shader(g, v), GL_TRUE);
    detach_shader(g, q, v);
    assert_eq!(is_shader(g, v), GL_FALSE);
    assert_eq!(get_shader(g, v, GL_DELETE_STATUS), None);
    assert_eq!(error(g), GL_INVALID_VALUE);
    // A program in use is only flagged; it stays usable and queryable.
    use_program(g, p);
    delete_shader(g, f);
    delete_program(g, p);
    assert_eq!(error(g), GL_NO_ERROR);
    assert_eq!((is_program(g, p), piv(g, p, GL_DELETE_STATUS)), (GL_TRUE, GL_TRUE as GLint));
    assert_eq!((is_shader(g, f), siv(g, f, GL_DELETE_STATUS)), (GL_TRUE, GL_TRUE as GLint));
    assert_eq!(ints(g, GL_CURRENT_PROGRAM), [p as i32]);
    assert!(executable_uniforms(g).is_some());
    // Using another program deletes it, and detaching its flagged
    // shader deletes that.
    let (r, rv, rf) = program_of(g, VS, FS);
    use_program(g, r);
    assert_eq!((is_program(g, p), is_shader(g, f)), (GL_FALSE, GL_FALSE));
    assert_eq!(ints(g, GL_CURRENT_PROGRAM), [r as i32]);
    // Deleting a program not in use detaches its shaders at once; the
    // unflagged ones live on.
    delete_program(g, q);
    assert_eq!(is_program(g, q), GL_FALSE);
    delete_shader(g, rv);
    delete_program(g, r);
    assert_eq!(is_program(g, r), GL_TRUE, "in use");
    use_program(g, 0);
    assert_eq!((is_program(g, r), is_shader(g, rv), is_shader(g, rf)), (GL_FALSE, GL_FALSE, GL_TRUE));
    assert_eq!(error(g), GL_NO_ERROR);
}

#[test]
fn bind_attrib_location_applies_at_next_link() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let p = create_program(g);
    // Before any shader is attached, and names no shader declares.
    bind_attrib(g, p, 5, "pos");
    bind_attrib(g, p, 9, "never_declared");
    assert_eq!(error(g), GL_NO_ERROR);
    let v = shader(g, GL_VERTEX_SHADER, VS);
    let f = shader(g, GL_FRAGMENT_SHADER, FS);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    link_program(g, p);
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_TRUE as GLint, "{}", program_log(g, p));
    assert_eq!(attrib_location(g, p, "pos"), 5);
    let m = attrib_location(g, p, "m");
    assert!(m >= 0 && m != 5 && m + 1 != 5, "a mat2 takes two free locations: {m}");
    assert_eq!(attrib_location(g, p, "never_declared"), -1);
    // A new binding changes nothing until the next link (§2.10.4).
    bind_attrib(g, p, 2, "pos");
    assert_eq!(attrib_location(g, p, "pos"), 5);
    link_program(g, p);
    assert_eq!(attrib_location(g, p, "pos"), 2);
    // The last binding of a name wins.
    bind_attrib(g, p, 7, "m");
    bind_attrib(g, p, 11, "m");
    link_program(g, p);
    assert_eq!(attrib_location(g, p, "m"), 11);
    // Errors: an index past the limit, a reserved name.
    bind_attrib(g, p, 16, "pos");
    assert_eq!(error(g), GL_INVALID_VALUE);
    bind_attrib(g, p, 3, "gl_Vertex");
    assert_eq!(error(g), GL_INVALID_OPERATION);
    unsafe { bind_attrib_location(g, p, 3, core::ptr::null()) };
    assert_eq!(error(g), GL_INVALID_VALUE);
    link_program(g, p);
    assert_eq!((attrib_location(g, p, "pos"), attrib_location(g, p, "m")), (2, 11));
    // A binding that leaves no room for a matrix fails the link.
    bind_attrib(g, p, 15, "m");
    link_program(g, p);
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_FALSE as GLint);
    assert!(program_log(g, p).starts_with("ERROR: "));
}

#[test]
fn get_active_and_location_queries() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let vs = "attribute highp vec2 longInputAttributeName;\nattribute highp vec2 shortName;\n\
              attribute vec4 unused;\nuniform highp float uniformNameWithLength23;\n\
              uniform vec2 arr[3];\nstruct S { mat3 m; bool b[2]; };\nuniform S s;\n\
              void main() { gl_Position = longInputAttributeName.yxxy + shortName.xyxy\n\
              + vec4(uniformNameWithLength23 + arr[2].x + s.m[0][0] + float(s.b[1])); }";
    let fs = "precision mediump float;\nuniform samplerCube cube;\nuniform ivec3 iv;\n\
              void main() { gl_FragColor = textureCube(cube, vec3(iv)); }";
    let (p, _, _) = program_of(g, vs, fs);
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_TRUE as GLint, "{}", program_log(g, p));
    // Attributes: the active ones only.
    assert_eq!(piv(g, p, GL_ACTIVE_ATTRIBUTES), 2);
    assert_eq!(piv(g, p, GL_ACTIVE_ATTRIBUTE_MAX_LENGTH), "longInputAttributeName".len() as GLint + 1);
    let mut attribs: Vec<_> = (0..2).map(|i| active(g, false, p, i)).collect();
    attribs.sort();
    assert_eq!(
        attribs,
        [("longInputAttributeName".into(), 1, GL_FLOAT_VEC2), ("shortName".into(), 1, GL_FLOAT_VEC2)]
    );
    // Uniforms, broken into leaves (§2.10.4).
    let expected: [(&str, GLint, GLenum); 6] = [
        ("uniformNameWithLength23", 1, GL_FLOAT),
        ("arr[0]", 3, GL_FLOAT_VEC2),
        ("s.m", 1, GL_FLOAT_MAT3),
        ("s.b[0]", 2, GL_BOOL),
        ("cube", 1, GL_SAMPLER_CUBE),
        ("iv", 1, GL_INT_VEC3),
    ];
    assert_eq!(piv(g, p, GL_ACTIVE_UNIFORMS), 6);
    assert_eq!(piv(g, p, GL_ACTIVE_UNIFORM_MAX_LENGTH), 24);
    for (i, (name, size, ty)) in expected.iter().enumerate() {
        assert_eq!(active(g, true, p, i as GLuint), (name.to_string(), *size, *ty));
    }
    // Truncation: the name is cut to fit with its terminator, the length
    // excludes it, and size and type are still written.
    let (mut size, mut ty) = (-7, 0);
    let (buf, len) = string_query(4, |n, l, b| unsafe { get_active_uniform(g, p, 0, n, l, &mut size, &mut ty, b) });
    assert_eq!((text(&buf).as_str(), len, size, ty), ("uni", 3, 1, GL_FLOAT));
    let (buf, len) = string_query(1, |n, l, b| unsafe { get_active_attrib(g, p, 0, n, l, &mut size, &mut ty, b) });
    assert_eq!((buf, len), (vec![0], 0));
    // bufSize 0 writes no name, and a NULL name is fine with it.
    let mut len = -7;
    unsafe { get_active_uniform(g, p, 1, 0, &mut len, &mut size, &mut ty, core::ptr::null_mut()) };
    assert_eq!((error(g), len, size, ty), (GL_NO_ERROR, 0, 3, GL_FLOAT_VEC2));
    // Index past the end, negative bufSize, a NULL name with room.
    for (index, buf_size) in [(6, 8), (0, -1)] {
        unsafe { get_active_uniform(g, p, index, buf_size, &mut len, &mut size, &mut ty, [0 as GLchar; 8].as_mut_ptr()) };
        assert_eq!(error(g), GL_INVALID_VALUE, "uniform {index} {buf_size}");
    }
    for (index, buf_size) in [(2, 8), (0, -1)] {
        unsafe { get_active_attrib(g, p, index, buf_size, &mut len, &mut size, &mut ty, [0 as GLchar; 8].as_mut_ptr()) };
        assert_eq!(error(g), GL_INVALID_VALUE, "attrib {index} {buf_size}");
    }
    unsafe { get_active_uniform(g, p, 0, 8, &mut len, &mut size, &mut ty, core::ptr::null_mut()) };
    assert_eq!(error(g), GL_INVALID_VALUE);
    // Locations: distinct, in each form §2.10.4 allows.
    let l = |g: &mut Gl, n: &str| uniform_location(g, p, n);
    let arr = l(g, "arr");
    assert!(arr >= 0);
    assert_eq!((l(g, "arr[0]"), l(g, "arr[2]"), l(g, "arr[3]")), (arr, arr + 2, -1));
    assert!(l(g, "s.m") >= 0 && l(g, "s.b[1]") >= 0 && l(g, "cube") >= 0);
    assert_eq!((l(g, "s"), l(g, "s.m[0]"), l(g, "gl_DepthRange.near"), l(g, "nope")), (-1, -1, -1, -1));
    assert_eq!(attrib_location(g, p, "unused"), -1);
    assert_eq!(attrib_location(g, p, "gl_Position"), -1);
    assert_eq!(unsafe { get_uniform_location(g, p, core::ptr::null()) }, -1);
    assert_eq!(error(g), GL_NO_ERROR);
    // A program never linked: no information, and locations are refused.
    let q = create_program(g);
    assert_eq!(uniform_location(g, q, "arr"), -1);
    assert_eq!(error(g), GL_INVALID_OPERATION);
    unsafe { get_active_uniform(g, q, 0, 8, &mut len, &mut size, &mut ty, [0 as GLchar; 8].as_mut_ptr()) };
    assert_eq!(error(g), GL_INVALID_VALUE);
}

#[test]
fn precision_format_values() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    // The GLSL ES 3.00 minimums WebGL 2 guarantees on every engine
    // (highp float as IEEE single precision), but low ints at the 16 bits
    // of the smallest engine, for both stages.
    let expected = [
        (GL_LOW_FLOAT, [1, 1], 8),
        (GL_MEDIUM_FLOAT, [14, 14], 10),
        (GL_HIGH_FLOAT, [127, 127], 23),
        (GL_LOW_INT, [15, 14], 0),
        (GL_MEDIUM_INT, [15, 14], 0),
        (GL_HIGH_INT, [31, 30], 0),
    ];
    for stage in [GL_VERTEX_SHADER, GL_FRAGMENT_SHADER] {
        for (kind, range, precision) in expected {
            assert_eq!(shader_precision_format(g, stage, kind), Some((range, precision)), "{stage:#x} {kind:#x}");
        }
    }
    // They meet ES 2.0's minimums (GLSL ES 1.00 §4.5.2), which dEQP checks.
    let minimums = [([0, 0], 8), ([13, 13], 10), ([61, 61], 16), ([7, 7], 0), ([9, 9], 0), ([15, 15], 0)];
    for ((_, range, precision), (min_range, min_precision)) in expected.iter().zip(minimums) {
        assert!(range[0] >= min_range[0] && range[1] >= min_range[1] && *precision >= min_precision);
    }
    assert_eq!(error(g), GL_NO_ERROR);
    for (stage, kind) in [(0, GL_LOW_FLOAT), (GL_VERTEX_SHADER, 0), (GL_FLOAT, GL_FLOAT)] {
        assert_eq!(shader_precision_format(g, stage, kind), None);
        assert_eq!(error(g), GL_INVALID_ENUM);
    }
}

#[test]
fn validate_program_checks_sampler_units() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    // Never linked: always fails, with a log.
    let empty = create_program(g);
    validate_program(g, empty);
    assert_eq!(piv(g, empty, GL_VALIDATE_STATUS), GL_FALSE as GLint);
    assert!(program_log(g, empty).starts_with("ERROR: "));
    let (p, _, _) = program_of(g, VS, FS);
    validate_program(g, p);
    assert_eq!((error(g), piv(g, p, GL_VALIDATE_STATUS)), (GL_NO_ERROR, GL_TRUE as GLint));
    // §2.10.5: two active samplers of different types on one unit. Every
    // sampler is on unit 0 after a link (uniforms start at zero, §2.10.4).
    let fs = "precision mediump float; uniform sampler2D a; uniform samplerCube b;\n\
              void main() { gl_FragColor = texture2D(a, vec2(0.0)) + textureCube(b, vec3(0.0)); }";
    let (q, _, _) = program_of(g, VS, fs);
    assert_eq!(piv(g, q, GL_LINK_STATUS), GL_TRUE as GLint);
    validate_program(g, q);
    assert_eq!(piv(g, q, GL_VALIDATE_STATUS), GL_FALSE as GLint);
    let log = program_log(g, q);
    assert!(log.starts_with("ERROR: 0:0: ") && log.contains("unit 0"), "{log}");
    // Validation does not change the link.
    assert_eq!(piv(g, q, GL_LINK_STATUS), GL_TRUE as GLint);
}

#[test]
fn program_queries_make_no_device_calls() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    flush(&mut g);
    let calls = g.dev.calls();
    let g = &mut g;
    // Every shader and program call answers from the model: compiling,
    // linking, validating and using included.
    let (p, v, f) = program_of(g, VS, FS);
    use_program(g, p);
    validate_program(g, p);
    for pname in [GL_LINK_STATUS, GL_ACTIVE_UNIFORMS, GL_ACTIVE_ATTRIBUTES, GL_INFO_LOG_LENGTH] {
        let _ = piv(g, p, pname);
    }
    let _ = (siv(g, v, GL_COMPILE_STATUS), shader_log(g, f), shader_text(g, v), program_log(g, p));
    let _ = (active(g, true, p, 0), active(g, false, p, 0), attached(g, p));
    let _ = (uniform_location(g, p, "mvp"), attrib_location(g, p, "pos"));
    bind_attrib(g, p, 3, "pos");
    let _ = shader_precision_format(g, GL_FRAGMENT_SHADER, GL_HIGH_FLOAT);
    let _ = ints(g, GL_CURRENT_PROGRAM);
    // Errors too.
    compile_shader(g, p);
    link_program(g, v);
    let _ = error(g);
    use_program(g, 0);
    delete_program(g, p);
    delete_shader(g, v);
    delete_shader(g, f);
    assert_eq!(g.dev.calls(), calls);
}

#[test]
fn shader_calls_without_a_context_do_nothing() {
    // As every GL call with no current context: zero, and no error.
    std::thread::spawn(|| {
        assert_eq!(super::glCreateShader(GL_VERTEX_SHADER), 0);
        assert_eq!(super::glCreateProgram(), 0);
        assert_eq!(super::glIsProgram(1), GL_FALSE);
        assert_eq!(super::glGetError(), GL_NO_ERROR);
        let mut v = -7;
        unsafe { super::glGetShaderiv(1, GL_SHADER_TYPE, &mut v) };
        assert_eq!(v, -7);
        super::glCompileShader(1);
        super::glLinkProgram(1);
    })
    .join()
    .unwrap();
}

#[test]
fn failed_relink_of_a_flagged_current_program_then_use_zero() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let (p, _v, f) = program_of(g, VS, FS);
    use_program(g, p);
    let before = executable_uniforms(g).unwrap();
    // Flagged while in use, then relinked without a fragment shader: the
    // link fails, the program stays current and flagged, and the
    // executable in use is the previous one (§2.10.3).
    delete_program(g, p);
    detach_shader(g, p, f);
    link_program(g, p);
    assert_eq!(error(g), GL_NO_ERROR);
    assert_eq!((is_program(g, p), piv(g, p, GL_DELETE_STATUS)), (GL_TRUE, GL_TRUE as GLint));
    assert_eq!(piv(g, p, GL_LINK_STATUS), GL_FALSE as GLint);
    assert_eq!(ints(g, GL_CURRENT_PROGRAM), [p as i32]);
    assert_eq!(executable_uniforms(g).unwrap(), before);
    // Leaving it deletes it, and with it the executable.
    use_program(g, 0);
    assert_eq!(error(g), GL_NO_ERROR);
    assert_eq!(is_program(g, p), GL_FALSE);
    assert_eq!((ints(g, GL_CURRENT_PROGRAM), executable_uniforms(g)), (vec![0], None));
    // The detached fragment shader was not flagged, so it lives on.
    assert_eq!(is_shader(g, f), GL_TRUE);
}

#[test]
fn shader_source_of_a_shader_without_one_is_empty() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let s = create_shader(g, GL_FRAGMENT_SHADER);
    assert_eq!(siv(g, s, GL_SHADER_SOURCE_LENGTH), 0);
    // bufSize > 0 writes the empty string's terminator and length 0.
    let (buf, len) = string_query(8, |n, l, b| unsafe { get_shader_source(g, s, n, l, b) });
    assert_eq!((buf[0], len), (0, 0));
    assert!(buf[1..].iter().all(|&b| b == b'x'), "only the terminator is written: {buf:?}");
    assert_eq!(error(g), GL_NO_ERROR);
}

#[test]
fn explicit_length_source_keeps_an_embedded_nul() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let s = create_shader(g, GL_VERTEX_SHADER);
    // An explicit length counts bytes, NULs included (§2.10.1): the
    // string is copied as given, not cut at its first NUL.
    let first = b"ab\0cd";
    let second = b"ef";
    let ptrs: [*const c_char; 2] = [first.as_ptr().cast(), second.as_ptr().cast()];
    let lengths = [first.len() as GLint, second.len() as GLint];
    unsafe { shader_source(g, s, 2, ptrs.as_ptr(), lengths.as_ptr()) };
    assert_eq!(error(g), GL_NO_ERROR);
    assert_eq!(siv(g, s, GL_SHADER_SOURCE_LENGTH), 8, "7 bytes and the terminator");
    let (buf, len) = string_query(16, |n, l, b| unsafe { get_shader_source(g, s, n, l, b) });
    assert_eq!((&buf[..8], len), (&b"ab\0cdef\0"[..], 7));
}

#[test]
fn glsl_es_300_compiles_only_in_an_es3_context() {
    const VS300: &str = "#version 300 es\nvoid main() { gl_Position = vec4(0.0); }\n";
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let g = &mut g;
    let s = shader(g, GL_VERTEX_SHADER, VS300);
    assert_eq!(siv(g, s, GL_COMPILE_STATUS), GL_FALSE as GLint);
    let log = shader_log(g, s);
    assert!(log.contains("need an OpenGL ES 3.0 context"), "{log}");
    // GLSL ES 1.00 compiles in both.
    let s = shader(g, GL_VERTEX_SHADER, VS);
    assert_eq!(siv(g, s, GL_COMPILE_STATUS), GL_TRUE as GLint);
    let (mut g, _) = Gl::current_es3(4, 4);
    let g = &mut g;
    let s = shader(g, GL_VERTEX_SHADER, VS);
    assert_eq!(siv(g, s, GL_COMPILE_STATUS), GL_TRUE as GLint);
    let s = shader(g, GL_VERTEX_SHADER, VS300);
    let log = shader_log(g, s);
    assert!(!log.contains("need an OpenGL ES 3.0 context"), "{log}");
    assert_eq!(error(g), GL_NO_ERROR);
}
