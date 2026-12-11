//! Sampler objects over `FakeDevice` (ES 3.0.6 §3.8.2): their names,
//! parameters and queries with the errors of each call, the bindings of
//! units and `GL_SAMPLER_BINDING`, what reaches the executor at a bind
//! and at a draw, a bound sampler deciding a texture's completeness and
//! the kind of value it returns, and an ES 2.0 context's answers.

use super::draw::draw_arrays;
use super::draw_tests::{GL_TRIANGLES_MODE, sent_since};
use super::es3::*;
use super::es3_texture_tests::{DEPTH16, RGBA8, RGBA8I, draws, link, sampler_unit, sampling_program_300, unit_image};
use super::sampler::*;
use super::state::TEXTURE_UNITS;
use super::tests::{Gl, diags, ints};
use super::*;
use kgpu_stream::{tex, uni};
use std::sync::Mutex;
use std::vec::Vec;

/// Each sampler parameter with its Table 6.10 initial value as
/// `glGetSamplerParameterfv` answers it.
const PARAMS: [(GLenum, f32); 9] = [
    (GL_TEXTURE_MIN_FILTER, GL_NEAREST_MIPMAP_LINEAR as f32),
    (GL_TEXTURE_MAG_FILTER, GL_LINEAR as f32),
    (GL_TEXTURE_WRAP_S, GL_REPEAT as f32),
    (GL_TEXTURE_WRAP_T, GL_REPEAT as f32),
    (GL_TEXTURE_WRAP_R, GL_REPEAT as f32),
    (GL_TEXTURE_MIN_LOD, -1000.0),
    (GL_TEXTURE_MAX_LOD, 1000.0),
    (GL_TEXTURE_COMPARE_MODE, GL_NONE as f32),
    (GL_TEXTURE_COMPARE_FUNC, GL_LEQUAL as f32),
];

fn make(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_samplers(g, 1, &mut name) };
    assert_eq!(get_error(g), GL_NO_ERROR);
    name
}

fn delete(g: &mut Gl, name: GLuint) {
    unsafe { delete_samplers(g, 1, &name) };
}

fn param_i(g: &mut Gl, sampler: GLuint, pname: GLenum) -> Option<i32> {
    get_sampler_parameter(g, sampler, pname).map(|v| v.integers().0[0])
}

fn param_f(g: &mut Gl, sampler: GLuint, pname: GLenum) -> Option<f32> {
    get_sampler_parameter(g, sampler, pname).map(|v| v.floats().0[0])
}

fn binding(g: &mut Gl, unit: u32) -> i32 {
    state(g, |s| s.active_texture(GL_TEXTURE0 + unit)).unwrap();
    let v = ints(g, GL_SAMPLER_BINDING)[0];
    state(g, |s| s.active_texture(GL_TEXTURE0)).unwrap();
    v
}

/// The `SamplerCreate`, `SamplerParam`, `SamplerBind` and `SamplerDestroy`
/// records sent since log entry `from`.
fn sampler_records(g: &mut Gl, from: usize) -> Vec<Command> {
    sent_since(g, from)
        .into_iter()
        .filter(|c| {
            matches!(
                c,
                Command::SamplerCreate { .. }
                    | Command::SamplerParam { .. }
                    | Command::SamplerBind { .. }
                    | Command::SamplerDestroy { .. }
            )
        })
        .collect()
}

fn exec_of(g: &mut Gl, sampler: GLuint) -> u32 {
    state(g, |s| s.sampler(sampler).and_then(Sampler::exec)).unwrap().expect("an executor sampler")
}

#[test]
fn gen_samplers_makes_sampler_objects() {
    // glIsSampler is true of a name at once: glGenSamplers makes the
    // object, unlike glGenTextures.
    let (mut g, _) = Gl::current_es3(4, 4);
    let mut names = [0; 3];
    unsafe { gen_samplers(&mut g, 3, names.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(names.iter().all(|&n| n != 0));
    assert!(names[0] != names[1] && names[1] != names[2] && names[0] != names[2]);
    for name in names {
        assert_eq!(is_sampler(&mut g, name), GL_TRUE);
    }
    assert_eq!(is_sampler(&mut g, 0), GL_FALSE);
    assert_eq!(is_sampler(&mut g, 1000), GL_FALSE);
    // 0 and names that are no sampler are ignored.
    let doomed = [names[1], 0, 1000];
    unsafe { delete_samplers(&mut g, 3, doomed.as_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(is_sampler(&mut g, names[1]), GL_FALSE);
    assert_eq!(is_sampler(&mut g, names[0]), GL_TRUE);
    // A deleted name is no sampler: its parameters are gone.
    assert_eq!(param_i(&mut g, names[1], GL_TEXTURE_MIN_FILTER), None);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // A new name is not one still in use.
    let next = make(&mut g);
    assert!(next != names[0] && next != names[2]);
    // Negative counts.
    unsafe { gen_samplers(&mut g, -1, names.as_mut_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    unsafe { delete_samplers(&mut g, -1, names.as_ptr()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(is_sampler(&mut g, names[0]), GL_TRUE);
    // No count, no names.
    unsafe { gen_samplers(&mut g, 0, core::ptr::null_mut()) };
    unsafe { delete_samplers(&mut g, 0, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn bind_sampler_binds_to_a_unit() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let s = make(&mut g);
    assert_eq!(ints(&mut g, GL_SAMPLER_BINDING), [0]);
    bind_sampler(&mut g, 3, s);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // GL_SAMPLER_BINDING is the active unit's.
    assert_eq!(binding(&mut g, 3), s as i32);
    assert_eq!(binding(&mut g, 0), 0);
    bind_sampler(&mut g, TEXTURE_UNITS as GLuint - 1, s);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // A unit past GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS.
    let units = ints(&mut g, GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS)[0];
    assert_eq!(units, TEXTURE_UNITS as i32);
    bind_sampler(&mut g, units as GLuint, s);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    bind_sampler(&mut g, units as GLuint, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // A name glGenSamplers did not return, and a deleted one.
    bind_sampler(&mut g, 0, s + 100);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    let gone = make(&mut g);
    delete(&mut g, gone);
    bind_sampler(&mut g, 0, gone);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(binding(&mut g, 0), 0);
    // 0 unbinds.
    bind_sampler(&mut g, 3, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(binding(&mut g, 3), 0);
    assert!(diags().is_empty());
}

#[test]
fn deleting_a_bound_sampler_unbinds_it_from_every_unit() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let (s, kept) = (make(&mut g), make(&mut g));
    bind_sampler(&mut g, 0, s);
    bind_sampler(&mut g, 5, s);
    bind_sampler(&mut g, 2, kept);
    let exec = exec_of(&mut g, s);
    flush(&mut g);
    let from = g.dev.log().len();
    delete(&mut g, s);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!((binding(&mut g, 0), binding(&mut g, 5), binding(&mut g, 2)), (0, 0, kept as i32));
    // The executor unbinds the sampler it destroys from its units.
    assert_eq!(sampler_records(&mut g, from), [Command::SamplerDestroy { sampler: exec }]);
    assert!(diags().is_empty());
}

#[test]
fn sampler_parameters_start_at_table_6_10s_values() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let s = make(&mut g);
    for (pname, initial) in PARAMS {
        assert_eq!(param_f(&mut g, s, pname), Some(initial), "{pname:#x}");
        assert_eq!(param_i(&mut g, s, pname), Some(initial as i32), "{pname:#x}");
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn sampler_parameters_take_table_3_16s_values() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let s = make(&mut g);
    let enums = [
        (GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_NEAREST),
        (GL_TEXTURE_MAG_FILTER, GL_NEAREST),
        (GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE),
        (GL_TEXTURE_WRAP_T, GL_MIRRORED_REPEAT),
        (GL_TEXTURE_WRAP_R, GL_CLAMP_TO_EDGE),
        (GL_TEXTURE_COMPARE_MODE, GL_COMPARE_REF_TO_TEXTURE),
        (GL_TEXTURE_COMPARE_FUNC, GL_NEVER),
    ];
    for (pname, value) in enums {
        sampler_parameter_i(&mut g, s, pname, Some(value as GLint));
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{pname:#x}");
        assert_eq!(param_i(&mut g, s, pname), Some(value as i32), "{pname:#x}");
        assert_eq!(param_f(&mut g, s, pname), Some(value as f32), "{pname:#x}");
    }
    // The float forms take enumerants as floats.
    sampler_parameter_f(&mut g, s, GL_TEXTURE_WRAP_S, Some(GL_MIRRORED_REPEAT as f32));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(param_i(&mut g, s, GL_TEXTURE_WRAP_S), Some(GL_MIRRORED_REPEAT as i32));
    // Levels of detail take any float, and answer integer queries rounded.
    sampler_parameter_f(&mut g, s, GL_TEXTURE_MIN_LOD, Some(-2.5));
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MAX_LOD, Some(7));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(param_f(&mut g, s, GL_TEXTURE_MIN_LOD), Some(-2.5));
    assert_eq!(param_f(&mut g, s, GL_TEXTURE_MAX_LOD), Some(7.0));
    // A filter given as a float.
    sampler_parameter_f(&mut g, s, GL_TEXTURE_MAG_FILTER, Some(GL_LINEAR as f32));
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(param_i(&mut g, s, GL_TEXTURE_MAG_FILTER), Some(GL_LINEAR as i32));
    assert!(diags().is_empty());
}

#[test]
fn sampler_parameter_errors() {
    // dEQP's negative cases: a name that is no sampler is
    // GL_INVALID_OPERATION before the parameter is looked at, then a
    // parameter a sampler does not have or a value outside its legal
    // ones is GL_INVALID_ENUM.
    let (mut g, _) = Gl::current_es3(4, 4);
    let s = make(&mut g);
    let bad = u32::MAX;
    sampler_parameter_i(&mut g, bad, GL_TEXTURE_WRAP_S, Some(GL_REPEAT as GLint));
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    sampler_parameter_f(&mut g, bad, 0xffff, Some(0.0));
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(param_i(&mut g, bad, 0xffff), None);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(param_f(&mut g, bad, GL_TEXTURE_MAG_FILTER), None);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    // Values outside each enum parameter's.
    for pname in [GL_TEXTURE_MIN_FILTER, GL_TEXTURE_MAG_FILTER, GL_TEXTURE_WRAP_S, GL_TEXTURE_COMPARE_FUNC] {
        sampler_parameter_i(&mut g, s, pname, Some(-1));
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
        sampler_parameter_f(&mut g, s, pname, Some(-1.0));
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
    }
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MAG_FILTER, Some(GL_LINEAR_MIPMAP_LINEAR as GLint));
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    sampler_parameter_i(&mut g, s, GL_TEXTURE_COMPARE_MODE, Some(GL_LEQUAL as GLint));
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    // A texture's own parameters that a sampler does not have: the
    // swizzle, the level range, immutability, and others.
    let texture_only = [
        GL_TEXTURE_SWIZZLE_R,
        GL_TEXTURE_SWIZZLE_A,
        GL_TEXTURE_BASE_LEVEL,
        GL_TEXTURE_MAX_LEVEL,
        GL_TEXTURE_IMMUTABLE_FORMAT,
        GL_TEXTURE_IMMUTABLE_LEVELS,
        GL_TEXTURE_2D,
        0xffff,
    ];
    for pname in texture_only {
        sampler_parameter_i(&mut g, s, pname, Some(0));
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
        sampler_parameter_f(&mut g, s, pname, Some(0.0));
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
        assert_eq!(param_i(&mut g, s, pname), None, "{pname:#x}");
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
        assert_eq!(param_f(&mut g, s, pname), None, "{pname:#x}");
        assert_eq!(get_error(&mut g), GL_INVALID_ENUM, "{pname:#x}");
    }
    // A NULL array (glSamplerParameteriv's) leaves the sampler as it was.
    sampler_parameter_i(&mut g, s, GL_TEXTURE_WRAP_S, None);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // None of it changed the sampler.
    for (pname, initial) in PARAMS {
        assert_eq!(param_f(&mut g, s, pname), Some(initial), "{pname:#x}");
    }
    assert!(diags().is_empty());
}

#[test]
fn es2_contexts_have_no_sampler_objects() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut name = 0;
    unsafe { gen_samplers(&mut g, 1, &mut name) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(name, 0);
    assert_eq!(is_sampler(&mut g, 1), GL_FALSE);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    bind_sampler(&mut g, 0, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    sampler_parameter_i(&mut g, 1, GL_TEXTURE_WRAP_S, Some(GL_REPEAT as GLint));
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(get_sampler_parameter(&mut g, 1, GL_TEXTURE_WRAP_S).is_none());
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    unsafe { delete_samplers(&mut g, 1, &name) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(get(&mut g, GL_SAMPLER_BINDING).is_none());
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
}

#[test]
fn samplers_reach_the_executor_when_bound_and_drawn() {
    let (mut g, _) = Gl::current_es3(4, 4);
    sampling_program_300(&mut g, "uniform lowp sampler2D s;", "texture(s, vec2(0.5))");
    unit_image(&mut g, 0, 3, RGBA8, GL_NEAREST);
    let s = make(&mut g);
    // Until a unit is bound to it, the model holds it alone.
    sampler_parameter_i(&mut g, s, GL_TEXTURE_WRAP_S, Some(GL_CLAMP_TO_EDGE as GLint));
    sampler_parameter_f(&mut g, s, GL_TEXTURE_MAX_LOD, Some(2.5));
    let from = g.dev.log().len();
    flush(&mut g);
    assert_eq!(sampler_records(&mut g, from), []);
    bind_sampler(&mut g, 0, s);
    let exec = exec_of(&mut g, s);
    let param = |pname, value| Command::SamplerParam { sampler: exec, pname, value };
    assert_eq!(
        sampler_records(&mut g, from),
        [
            Command::SamplerCreate { sampler: exec },
            param(tex::TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE),
            param(tex::TEXTURE_MAX_LOD, 2.5f32.to_bits()),
        ]
    );
    // Then each change, once; binding it again creates nothing.
    let from = g.dev.log().len();
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MIN_FILTER, Some(GL_NEAREST as GLint));
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MIN_FILTER, Some(GL_NEAREST as GLint));
    bind_sampler(&mut g, 1, s);
    assert_eq!(sampler_records(&mut g, from), [param(tex::TEXTURE_MIN_FILTER, GL_NEAREST)]);
    // A draw samples unit 0 with it, and says so once.
    let from = g.dev.log().len();
    assert!(draws(&mut g));
    assert!(draws(&mut g));
    assert_eq!(sampler_records(&mut g, from), [Command::SamplerBind { unit: 0, sampler: exec }]);
    // Unbound, the unit samples with the texture's own state again.
    bind_sampler(&mut g, 0, 0);
    let from = g.dev.log().len();
    assert!(draws(&mut g));
    assert_eq!(sampler_records(&mut g, from), [Command::SamplerBind { unit: 0, sampler: 0 }]);
    // A sampler deleted while the executor's unit has it: the executor
    // unbinds it there, so nothing more is sent for the unit.
    bind_sampler(&mut g, 0, s);
    assert!(draws(&mut g));
    let from = g.dev.log().len();
    delete(&mut g, s);
    assert!(draws(&mut g));
    assert_eq!(sampler_records(&mut g, from), [Command::SamplerDestroy { sampler: exec }]);
    assert!(diags().is_empty());
}

#[test]
fn a_bound_sampler_decides_completeness() {
    // ES 3.0.6 §3.8.13 judges a texture with the sampler state the unit
    // samples it with: the bound sampler's filters, not its own.
    let (mut g, _) = Gl::current_es3(4, 4);
    let p = sampling_program_300(&mut g, "uniform lowp isampler2D i;", "vec4(texture(i, vec2(0.5)))");
    sampler_unit(&mut g, p, "i", 1);
    // An integer texture filtered linearly by its own state: incomplete.
    unit_image(&mut g, 1, 5, RGBA8I, GL_LINEAR);
    let texture = state(&mut g, |s| s.unit_texture(1, GL_TEXTURE_2D).1.exec()).unwrap().unwrap();
    let black = Command::TextureBindBlack { unit: 1, target: GL_TEXTURE_2D, kind: uni::SampleKind::Int as u32 };
    let binds = |g: &mut Gl| -> Vec<Command> {
        let from = g.dev.log().len();
        assert!(draws(g));
        sent_since(g, from)
            .into_iter()
            .filter(|c| {
                matches!(
                    c,
                    Command::TextureBind { .. } | Command::TextureBindBlack { .. } | Command::SamplerBind { .. }
                )
            })
            .collect()
    };
    assert_eq!(binds(&mut g), [black.clone()]);
    // A sampler that does not filter makes it complete.
    let s = make(&mut g);
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MIN_FILTER, Some(GL_NEAREST as GLint));
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MAG_FILTER, Some(GL_NEAREST as GLint));
    bind_sampler(&mut g, 1, s);
    let exec = exec_of(&mut g, s);
    assert_eq!(
        binds(&mut g),
        [Command::SamplerBind { unit: 1, sampler: exec }, Command::TextureBind {
            unit: 1,
            target: GL_TEXTURE_2D,
            texture
        }]
    );
    // One that filters makes it incomplete again, whatever the texture's
    // own filters: black, whose own state the unit samples with.
    state(&mut g, |s| s.active_texture(GL_TEXTURE0 + 1)).unwrap();
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST as GLint);
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MAG_FILTER, Some(GL_LINEAR as GLint));
    assert_eq!(binds(&mut g), [Command::SamplerBind { unit: 1, sampler: 0 }, black]);
    // A mipmapping sampler needs the levels the texture lacks.
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MAG_FILTER, Some(GL_NEAREST as GLint));
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MIN_FILTER, Some(GL_NEAREST_MIPMAP_NEAREST as GLint));
    assert!(!binds(&mut g).iter().any(|c| matches!(c, Command::TextureBind { .. })));
    assert!(diags().is_empty());
}

#[test]
fn a_bound_sampler_decides_depth_comparison() {
    // A depth texture compares as the unit's sampler says: a shadow
    // sampler reads it when the sampler compares, and the draw is
    // skipped as a mismatch when it does not, whatever the texture's own
    // compare mode.
    let (mut g, _) = Gl::current_es3(4, 4);
    sampling_program_300(&mut g, "uniform lowp sampler2DShadow s;", "texture(s, vec3(0.5))");
    unit_image(&mut g, 0, 3, DEPTH16, GL_NEAREST);
    let s = make(&mut g);
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MIN_FILTER, Some(GL_NEAREST as GLint));
    sampler_parameter_i(&mut g, s, GL_TEXTURE_COMPARE_MODE, Some(GL_COMPARE_REF_TO_TEXTURE as GLint));
    bind_sampler(&mut g, 0, s);
    // The sampler's linear magnification filters the comparisons.
    assert!(draws(&mut g));
    assert!(diags().is_empty());
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_COMPARE_MODE, GL_COMPARE_REF_TO_TEXTURE as GLint);
    sampler_parameter_i(&mut g, s, GL_TEXTURE_COMPARE_MODE, Some(GL_NONE as GLint));
    sampler_parameter_i(&mut g, s, GL_TEXTURE_MAG_FILTER, Some(GL_NEAREST as GLint));
    assert!(!draws(&mut g));
    assert_eq!(diags().len(), 1);
}

#[test]
fn binds_past_the_executors_samplers_are_out_of_memory() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let (old, new) = (make(&mut g), make(&mut g));
    bind_sampler(&mut g, 0, old);
    state(&mut g, |s| s.exec_samplers_mut().set_live(tex::MAX_SAMPLERS)).unwrap();
    bind_sampler(&mut g, 1, new);
    assert_eq!(get_error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(binding(&mut g, 1), 0);
    // A sampler that has its executor sampler binds; deleting it frees one.
    bind_sampler(&mut g, 1, old);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    delete(&mut g, old);
    bind_sampler(&mut g, 1, new);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(binding(&mut g, 1), new as i32);
}

#[test]
fn sampling_an_external_texture_through_a_sampler_ends_the_process() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let vs = "attribute vec4 a_pos; void main() { gl_Position = a_pos; }";
    let fs = "#extension GL_OES_EGL_image_external : require\n\
              precision mediump float; uniform samplerExternalOES s;\n\
              void main() { gl_FragColor = texture2D(s, vec2(0.5)); }";
    let p = link(&mut g, vs, fs);
    assert_eq!(get_program(&mut g, p, GL_LINK_STATUS), Some(GL_TRUE as GLint));
    use_program(&mut g, p);
    super::draw_tests::array_buffer(&mut g, &super::draw_tests::floats(&[0.0; 12]));
    state(&mut g, |s| {
        s.vertex_attrib_pointer(0, 4, GL_FLOAT, false, 0, 0);
        s.enable_vertex_attrib_array(0, true);
        s.bind_texture(GL_TEXTURE_EXTERNAL_OES, 4)
    })
    .unwrap();
    assert!(draws(&mut g));
    let s = make(&mut g);
    bind_sampler(&mut g, 0, s);
    diags();
    let shared = Mutex::new(g);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        draw_arrays(&mut &shared, GL_TRIANGLES_MODE, 0, 3)
    }));
    assert!(r.is_err());
    assert_eq!(
        diags(),
        ["kandelo-gl: glDrawArrays: sampling external texture 4 (unit 0) through a sampler object not implemented\n"]
    );
}
