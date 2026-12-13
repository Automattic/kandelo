//! Programs reaching the executor over `FakeDevice` (slice 4b Task 2): a
//! successful link sends the emitted GLSL ES 3.00 program, never waiting;
//! `glUseProgram` reaches the executor only at the next draw
//! (`Context::sync_program`); and an executable is destroyed there once
//! neither its program nor the context uses it (§2.10.3).

use super::tests::{Gl, diags};
use super::*;
use crate::kgpu::{Call, FakeOp, KGPU_ACCESS_READ};
use core::ffi::c_char;
use kgpu_stream::{ProgramCreate, prog, uni};
use std::ffi::CString;
use std::string::String;
use std::vec::Vec;

const VS: &str = "attribute vec4 pos;\nattribute mat2 m;\nuniform mat4 mvp;\nuniform vec4 tint[2];\n\
                  void main() { gl_Position = mvp * pos + vec4(m[0], m[1]) + tint[1]; }\n";
const FS: &str = "precision mediump float;\nuniform vec4 color;\nuniform sampler2D tex;\n\
                  void main() { gl_FragColor = color * texture2D(tex, vec2(0.0)); }\n";
/// Links in the model, with a different varying set: a relink that fails.
const UNDECLARED: &str = "precision mediump float;\nvarying vec4 never;\nvoid main() { gl_FragColor = never; }\n";

fn shader(g: &mut Gl, kind: GLenum, text: &str) -> GLuint {
    let s = create_shader(g, kind);
    let text = CString::new(text).unwrap();
    let ptr: *const c_char = text.as_ptr();
    unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
    compile_shader(g, s);
    s
}

/// A linked program of `VS` and `fs`, and its fragment shader.
fn program(g: &mut Gl, fs: &str) -> (GLuint, GLuint) {
    let v = shader(g, GL_VERTEX_SHADER, VS);
    let f = shader(g, GL_FRAGMENT_SHADER, fs);
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    link_program(g, p);
    (p, f)
}

/// The commands submitted since `from` log entries, flushing first.
fn sent_since(g: &mut Gl, from: usize) -> Vec<Command> {
    flush(g);
    g.dev.log()[from..]
        .iter()
        .flat_map(|c| match c {
            Call::Submit { commands, .. } => commands.clone(),
            _ => Vec::new(),
        })
        .collect()
}

/// What a draw sends for the program before its draw record, submitted.
fn draw(g: &mut Gl) {
    with_context(g, |c, dev| c.sync_program(dev, "glDrawArrays")).unwrap();
    flush(g);
}

fn created(commands: &[Command]) -> Vec<ProgramCreate> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::ProgramCreate(p) => Some(*p),
            _ => None,
        })
        .collect()
}

#[test]
fn program_create_sent_at_link() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    flush(&mut g);
    let from = g.dev.log().len();
    let reads = g.dev.reads().len();
    let (p, _) = program(&mut g, FS);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // Linking makes no kgpu trip: the record is queued, and a flush
    // submits it without waiting.
    assert_eq!(g.dev.log().len(), from);
    let sent = sent_since(&mut g, from);
    let [create] = created(&sent)[..] else { panic!("one ProgramCreate: {sent:?}") };
    assert_eq!(sent, [Command::ProgramCreate(create)]);
    assert!(!g.dev.log()[from..].iter().any(|c| matches!(c, Call::Wait { .. })));
    assert_ne!(create.program, 0);
    assert_eq!((create.vertex, create.fragment, create.interface), (0, 1, 2));
    let Call::Submit { buffers, .. } = g.dev.log().last().unwrap() else { panic!() };
    assert!(buffers.iter().all(|b| b.access == KGPU_ACCESS_READ));
    // The entries are the emitted sources and the interface table: each
    // vertex input bound by location, each driver uniform location named
    // by its emitted path.
    let uploaded = g.dev.reads()[reads..].to_vec();
    let text = |b: &[u8]| String::from_utf8(b.to_vec()).unwrap();
    assert!(text(&uploaded[0]).starts_with("#version 300 es\n"));
    assert!(text(&uploaded[1]).starts_with("#version 300 es\n"));
    let table = prog::Interface::parse(&uploaded[2], create.attributes, create.uniforms, 0, 0).unwrap();
    assert_eq!((create.varyings, create.mode), (0, 0), "an ES 2.0 program captures nothing");
    let linked = with_context(&mut g, |c, _| kandelo_glsl::emit(c.gl.programs().program(p).unwrap().linked().unwrap())).unwrap();
    let pairs = |v: &[(u32, String)]| v.iter().map(|(l, n)| (*l, n.clone())).collect::<Vec<_>>();
    assert_eq!(table.attributes().map(|(l, n)| (l, n.to_string())).collect::<Vec<_>>(), pairs(&linked.attributes));
    let mut uniforms: Vec<(u32, String)> = linked.uniforms.iter().map(|(l, n)| (*l as u32, n.clone())).collect();
    // Then the driver's flip uniform (slice 5 ruling G9), blend uniform
    // (ruling F12) and depth uniform (ruling F11), at the last three
    // locations.
    uniforms.push((prog::MAX_UNIFORM_LOCATIONS - 3, String::from(kandelo_glsl::FLIP_UNIFORM)));
    uniforms.push((prog::MAX_UNIFORM_LOCATIONS - 2, String::from(kandelo_glsl::BLEND_UNIFORM)));
    uniforms.push((prog::MAX_UNIFORM_LOCATIONS - 1, String::from(kandelo_glsl::DEPTH_UNIFORM)));
    assert_eq!(table.uniforms().map(|(l, n, _)| (l, n.to_string())).collect::<Vec<_>>(), uniforms);
    // Each location carries its element's GL type (stream version 13).
    let types: Vec<u32> = table.uniforms().map(|(_, _, t)| t).collect();
    assert_eq!(
        types,
        [GL_FLOAT_MAT4, GL_FLOAT_VEC4, GL_FLOAT_VEC4, GL_FLOAT_VEC4, GL_SAMPLER_2D, GL_FLOAT_VEC4, GL_FLOAT_VEC4, GL_FLOAT_VEC4],
        "{uniforms:?}"
    );
    // mvp, tint[0], tint[1], color, tex: one per driver location;
    // _gFlip, _gBlendSrc and _gDepth.
    assert_eq!(create.uniforms, 8);
    assert_eq!(create.attributes, 2, "pos, and m, whose input takes two locations");
    // A failed link sends nothing.
    let from = g.dev.log().len();
    let bad = shader(&mut g, GL_FRAGMENT_SHADER, "void main() { not glsl }");
    let q = create_program(&mut g);
    attach_shader(&mut g, q, bad);
    link_program(&mut g, q);
    assert_eq!(sent_since(&mut g, from), []);
    assert!(diags().is_empty());
}

#[test]
fn use_program_reaches_the_executor_at_the_next_draw() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (p, _) = program(&mut g, FS);
    let exec = created(&sent_since(&mut g, 0))[0].program;
    let from = g.dev.log().len();
    use_program(&mut g, p);
    assert_eq!(sent_since(&mut g, from), [], "glUseProgram alone sends nothing");
    draw(&mut g);
    draw(&mut g);
    assert_eq!(sent_since(&mut g, from), [Command::ProgramUse { program: exec }], "once, at the draw");
    let from = g.dev.log().len();
    use_program(&mut g, 0);
    use_program(&mut g, p);
    draw(&mut g);
    assert_eq!(sent_since(&mut g, from), [], "back where the executor is");
    use_program(&mut g, 0);
    draw(&mut g);
    assert_eq!(sent_since(&mut g, from), [Command::ProgramUse { program: 0 }]);
    assert!(diags().is_empty());
}

#[test]
fn use_and_destroy_lifecycle() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (p, f) = program(&mut g, FS);
    let first = created(&sent_since(&mut g, 0))[0].program;
    // A relink that succeeds replaces the program's executable: the old
    // one is destroyed and the new one created, under a new name.
    let from = g.dev.log().len();
    link_program(&mut g, p);
    let sent = sent_since(&mut g, from);
    let second = created(&sent)[0].program;
    assert_ne!(second, first);
    assert_eq!(sent[0], Command::ProgramDestroy { program: first });
    // A relink that fails loses the program's executable, which nothing
    // uses: destroyed, with nothing created.
    detach_shader(&mut g, p, f);
    let undeclared = shader(&mut g, GL_FRAGMENT_SHADER, UNDECLARED);
    attach_shader(&mut g, p, undeclared);
    let from = g.dev.log().len();
    link_program(&mut g, p);
    assert_eq!(get_program(&mut g, p, GL_LINK_STATUS), Some(0));
    assert_eq!(sent_since(&mut g, from), [Command::ProgramDestroy { program: second }]);
    // Deleting a linked program not in use destroys its executable.
    let from = g.dev.log().len();
    let (q, _) = program(&mut g, FS);
    let third = created(&sent_since(&mut g, from))[0].program;
    let from = g.dev.log().len();
    delete_program(&mut g, q);
    assert_eq!(sent_since(&mut g, from), [Command::ProgramDestroy { program: third }]);
    assert!(diags().is_empty());
}

#[test]
fn deferred_destroy_after_use_ends() {
    // §2.10.3: the program in use is deleted only when it is no longer in
    // use, and a failed relink keeps the executable in use. The executor's
    // program goes when the last use ends, after a ProgramUse(0) if the
    // executor still uses it.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (p, f) = program(&mut g, FS);
    let exec = created(&sent_since(&mut g, 0))[0].program;
    use_program(&mut g, p);
    draw(&mut g);
    let from = g.dev.log().len();
    delete_program(&mut g, p);
    draw(&mut g);
    assert_eq!(sent_since(&mut g, from), [], "flagged, still in use");
    use_program(&mut g, 0);
    assert_eq!(
        sent_since(&mut g, from),
        [Command::ProgramUse { program: 0 }, Command::ProgramDestroy { program: exec }]
    );
    // A failed relink of the program in use keeps its executable in use
    // until another program is used.
    let (p, f2) = program(&mut g, FS);
    let _ = f;
    let exec = created(&sent_since(&mut g, from)).last().unwrap().program;
    use_program(&mut g, p);
    draw(&mut g);
    detach_shader(&mut g, p, f2);
    let undeclared = shader(&mut g, GL_FRAGMENT_SHADER, UNDECLARED);
    attach_shader(&mut g, p, undeclared);
    let from = g.dev.log().len();
    link_program(&mut g, p);
    draw(&mut g);
    assert_eq!(sent_since(&mut g, from), [], "the failed link's old executable stays in use");
    let (q, _) = program(&mut g, FS);
    use_program(&mut g, q);
    let sent = sent_since(&mut g, from);
    // q's creation, then p's old executable, which nothing uses now; the
    // executor still used it, so it stops first. q is used at the draw.
    let made = created(&sent)[0].program;
    assert_eq!(
        sent,
        [
            Command::ProgramCreate(created(&sent)[0]),
            Command::ProgramUse { program: 0 },
            Command::ProgramDestroy { program: exec },
        ]
    );
    let from = g.dev.log().len();
    draw(&mut g);
    assert_eq!(sent_since(&mut g, from), [Command::ProgramUse { program: made }]);
    assert!(diags().is_empty());
}

#[test]
fn the_executor_program_limit_is_out_of_memory() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    with_context(&mut g, |c, _| c.gl.programs().exec_programs_mut().set_live(prog::MAX_PROGRAMS)).unwrap();
    flush(&mut g);
    let from = g.dev.log().len();
    let (p, _) = program(&mut g, FS);
    assert_eq!(get_error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(get_program(&mut g, p, GL_LINK_STATUS), Some(0));
    assert_eq!(sent_since(&mut g, from), []);
    with_context(&mut g, |c, _| c.gl.programs().exec_programs_mut().set_live(0)).unwrap();
    link_program(&mut g, p);
    assert_eq!((get_error(&mut g), get_program(&mut g, p, GL_LINK_STATUS)), (GL_NO_ERROR, Some(1)));
    assert!(diags().is_empty());
}

#[test]
fn a_refused_program_names_itself_in_the_loss_diagnostic() {
    // The executor faults the context with EPROTO when WebGL refuses a
    // program; the driver's diagnostic names the GL program and its kgpu
    // name, which the GPU worker's console log names too.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (p, _) = program(&mut g, FS);
    let exec = created(&sent_since(&mut g, 0))[0].program;
    // The kernel reports every loss as EIO.
    g.dev.fail_next(FakeOp::Wait, -5);
    finish(&mut g);
    let lines = diags();
    assert!(lines.iter().any(|l| l.contains(&format!("GL program {p} (kgpu program {exec})"))), "{lines:?}");
    // Once a wait has seen the GPU take the program, a later loss is not
    // blamed on it.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g, FS);
    finish(&mut g);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    g.dev.fail_next(FakeOp::Wait, -5);
    finish(&mut g);
    let lines = diags();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("GPU context lost"), "{lines:?}");
}

#[test]
fn program_interfaces_are_bounded_per_stream() {
    // The executor keeps each interface table of a stream until the
    // stream has run, so it refuses a stream whose tables together pass
    // MAX_STREAM_INTERFACE_BYTES; the driver submits what is queued before
    // a ProgramCreate that would.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    flush(&mut g);
    let from = g.dev.log().len();
    let table = prog::MAX_STREAM_INTERFACE_BYTES / 2 + 1;
    with_context(&mut g, |c, dev| {
        for program in 1..=3 {
            let create = |[vertex, fragment, interface]: [u32; 3]| {
                Command::ProgramCreate(ProgramCreate {
                    program,
                    vertex,
                    fragment,
                    interface,
                    attributes: 0,
                    uniforms: 0,
                    varyings: 0,
                    mode: 0,
                    blocks: 0,
                })
            };
            c.push_program(dev, "glLinkProgram", create, [vec![b'v'], vec![b'f'], vec![0; table]]);
        }
    })
    .unwrap();
    flush(&mut g);
    let streams: Vec<usize> = g.dev.log()[from..]
        .iter()
        .filter_map(|c| match c {
            Call::Submit { commands, buffers, .. } => Some(
                commands
                    .iter()
                    .filter_map(|c| match c {
                        Command::ProgramCreate(p) => Some(buffers[p.interface as usize].len as usize),
                        _ => None,
                    })
                    .sum(),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(streams, [table, table, table], "one table per stream");
    // Small tables share a stream.
    let from = g.dev.log().len();
    for _ in 0..3 {
        program(&mut g, FS);
    }
    flush(&mut g);
    let submits = g.dev.log()[from..].iter().filter(|c| matches!(c, Call::Submit { .. })).count();
    assert_eq!(submits, 1);
    assert!(diags().is_empty());
}

#[test]
fn a_relink_at_the_program_limit_reuses_its_own_name() {
    // At the executor's limit, a relink of a program not in use frees the
    // program's old executable, so it fits; one of the program in use
    // does not free it (§2.10.3 keeps it in use), so it fails.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (p, _) = program(&mut g, FS);
    let old = created(&sent_since(&mut g, 0))[0].program;
    with_context(&mut g, |c, _| c.gl.programs().exec_programs_mut().set_live(prog::MAX_PROGRAMS)).unwrap();
    let from = g.dev.log().len();
    link_program(&mut g, p);
    assert_eq!((get_error(&mut g), get_program(&mut g, p, GL_LINK_STATUS)), (GL_NO_ERROR, Some(1)));
    let sent = sent_since(&mut g, from);
    let new = created(&sent)[0].program;
    assert_eq!(sent, [Command::ProgramDestroy { program: old }, Command::ProgramCreate(created(&sent)[0])]);
    use_program(&mut g, p);
    let from = g.dev.log().len();
    link_program(&mut g, p);
    assert_eq!(get_error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(sent_since(&mut g, from), []);
    // The failed relink lost the program's link, not the executable in
    // use, which the executor still knows by its name.
    assert_eq!(get_program(&mut g, p, GL_LINK_STATUS), Some(0));
    draw(&mut g);
    assert_eq!(sent_since(&mut g, from), [Command::ProgramUse { program: new }]);
    assert!(diags().is_empty());
}

#[test]
fn es2_rendering_sends_the_same_stream_on_an_es3_context() {
    // An ES 3.0 context runs every ES 2.0 call as an ES 2.0 context does:
    // the executor receives the same records. The one difference is the
    // texture swizzle, which only ES 3.0 has: there, a program making
    // texture lookups also declares the fragment swizzle uniform, whose
    // two elements the interface table names and each draw keeps current
    // (the identity here), and its emitted text applies it.
    const PLAIN: &str = "precision mediump float;\nuniform vec4 color;\nvoid main() { gl_FragColor = color; }\n";
    let scene = |es3: bool, fs: &str| {
        let (mut g, _) = if es3 { Gl::current_es3(4, 4) } else { Gl::current_pbuffer(4, 4) };
        clear_color(&mut g, 0.25, 0.5, 0.75, 1.0);
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        let (p, _) = program(&mut g, fs);
        use_program(&mut g, p);
        draw::draw_arrays(&mut g, 4 /* GL_TRIANGLES */, 0, 3);
        let mut pixels = [0u8; 4 * 4 * 4];
        unsafe { read_pixels(&mut g, 0, 0, 4, 4, GL_RGBA, GL_UNSIGNED_BYTE, pixels.as_mut_ptr().cast()) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        assert!(diags().is_empty());
        // The buffer table's guest addresses are the test's own heap's.
        let submits: Vec<(Vec<Command>, Vec<(u32, u32)>)> = g
            .submits()
            .into_iter()
            .map(|(commands, buffers)| (commands, buffers.iter().map(|b| (b.len, b.access)).collect()))
            .collect();
        submits
    };
    let es2 = scene(false, PLAIN);
    assert!(es2.iter().any(|(c, _)| c.iter().any(|c| matches!(c, Command::ProgramCreate(_)))));
    assert_eq!(scene(true, PLAIN), es2);

    let swizzle_location = prog::MAX_UNIFORM_LOCATIONS - 5;
    let es2: Vec<Vec<Command>> = scene(false, FS).into_iter().map(|(c, _)| c).collect();
    let mut swizzles = Vec::new();
    let es3: Vec<Vec<Command>> = scene(true, FS)
        .into_iter()
        .map(|(commands, _)| {
            commands
                .into_iter()
                .filter_map(|c| match c {
                    Command::UniformData(u) if u.location == swizzle_location => {
                        swizzles.push((u.count, u.type_, u.data));
                        None
                    }
                    Command::ProgramCreate(p) => Some(Command::ProgramCreate(ProgramCreate { uniforms: p.uniforms - 2, ..p })),
                    c => Some(c),
                })
                .collect()
        })
        .collect();
    assert_eq!(es3, es2);
    let mut identity = [0u32; uni::MAX_INLINE as usize];
    identity[..8].copy_from_slice(&kandelo_glsl::pack_swizzles([kandelo_glsl::SWIZZLE_IDENTITY]));
    assert_eq!(swizzles, [(2, uni::UNSIGNED_INT_VEC4, identity)]);
}
