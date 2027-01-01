# raylib 6.2 on OpenGL ES 3.0

[raylib](https://www.raylib.com/) is a C library for games and graphics
programs. This package builds the upstream 6.2 release with its SDL
platform (`PLATFORM=SDL`, `PLATFORM_DESKTOP_SDL`) and the OpenGL ES 3.0
graphics API (`OPENGL_VERSION="ES 3.0"`, `GRAPHICS_API_OPENGL_ES3`). rlgl
asks SDL for an OpenGL ES 3.0 context, calls the ES 3.0 entry points
directly through `GLES3/gl3.h` (vertex array objects, instancing, sized
float and depth textures) and compiles its own shaders as GLSL ES 3.00.

SDL2 is the `sdl2` package: KMSDRM when the program owns a computer's
display, Wayland inside a compositor. EGL and GLES are the SDK sysroot's
Rust GL driver (`crates/kandelo-gl`); the build fails unless every program
reaches the GPU only through `kandelo.kgpu.v2`. Each program also has a
grouped output, which is what runs on a kgpu display computer; outside a
memory group the ordinary output fails at `eglInitialize` with the
driver's diagnostic. GL programs on one computer share its memory group
and must trust one another
([security model](../../../docs/architecture.md#security-model)).

The examples are not patched. raylib carries one patch, a backport of
an upstream fix that is not yet in a release:
[`0001-reset-frame-timer-on-window-reinit.patch`](patches/0001-reset-frame-timer-on-window-reinit.patch)
resets the frame timer when the SDL platform opens a window. Without it a
program that closes its window and opens another, as `raylib-gallery`
does around each example, freezes on its first frame for as long as the
earlier window was open.

## What is installed

- `/usr/bin/raylib-gallery`: a launcher written with raylib (source:
  `raylib-gallery.c`). It lists the examples installed in
  `/usr/libexec/raylib/examples`, runs the selected one as its own
  process, and shows its exit status when it returns.
- `/usr/libexec/raylib/examples/<name>`: 23 upstream examples, each its
  own program as upstream builds them.
- `/usr/share/raylib/examples/<category>/resources`: the files those
  examples open (models, textures and GLSL ES 1.00 shaders), a
  lazy archive mounted at `/usr`. Only the files the packaged examples
  read are included.

All of them are lazy files: a computer downloads an example when it runs.

The examples are `core_2d_camera_platformer`,
`core_3d_camera_first_person`, `core_3d_picking`, `shapes_basic_shapes`,
`shapes_bouncing_ball`, `shapes_logo_raylib_anim`, `textures_bunnymark`,
`textures_particles_blending`, `text_rectangle_bounds`,
`models_animation_gpu_skinning`, `models_first_person_maze`,
`models_heightmap_rendering`, `models_loading`, `models_loading_gltf`,
`models_mesh_generation`, `models_skybox_rendering`,
`models_waving_cubes`, `shaders_basic_lighting`, `shaders_fog_rendering`,
`shaders_mesh_instancing`, `shaders_rounded_rectangle`,
`shaders_shadowmap_rendering` and `shaders_vertex_displacement`.
`shapes_bouncing_ball` and the lighting, fog and shadow-map examples ask
for 4x multisampling (`FLAG_MSAA_4X_HINT`), which SDL requests as an EGL
config with `EGL_SAMPLES` 4.

Upstream's examples pick their shader files by platform: GLSL 330 for
`PLATFORM_DESKTOP` (desktop OpenGL 3.3) and GLSL ES 1.00 otherwise. They
therefore load `resources/shaders/glsl100/...`, which an OpenGL ES 3.0
context runs (ES 3.0.6 §2.11.1); raylib's own shaders are GLSL ES 3.00.
The shader examples kept here load both a vertex and a fragment shader
of their own, so each program has one language version.

Examples left out:

- Examples that load only a fragment shader (`LoadShader(0, ...)`),
  among them `text_font_sdf`, `shaders_custom_uniform`,
  `shaders_julia_set`, `shaders_palette_switch`, `shaders_postprocessing`,
  `shaders_raymarching_rendering`, `shaders_simple_mask`,
  `shaders_spotlight_rendering` and `shaders_texture_waves`. rlgl pairs such a fragment shader with its
  default vertex shader, which is GLSL ES 3.00 in an OpenGL ES 3.0
  build, while upstream ships the examples' fragment shaders only as
  GLSL ES 1.00 (and desktop GLSL). OpenGL ES 3.0 requires a program's
  shaders to share one language version, so the link fails, raylib logs
  `Failed to load custom shader code, using default shader` and the
  example runs without its effect. This holds for any OpenGL ES 3.0
  build of raylib, not only Kandelo's; GLSL ES 3.00 versions of those
  shaders upstream would let them join.
- `shaders_deferred_rendering`: its GLSL ES 1.00 G-buffer shader is an
  upstream placeholder that writes no G-buffer (multiple render targets
  need GLSL ES 3.00 or `GL_EXT_draw_buffers`), so it cannot show the
  technique.
- `audio_*`: raylib's audio module is built, but its miniaudio enables
  the OSS backend only on FreeBSD and DragonFly BSD. On Kandelo it finds
  only PulseAudio and JACK, which the image does not have, and its null
  device, so the audio examples would play nothing on `/dev/dsp`.
- Examples whose data is large (the 6 MB HDR environment of the skybox
  example's HDR mode, the PBR car model) or that need network access.

## Running it

The browser app's **raylib examples** computer starts the gallery. Use
the arrow keys, Page Up/Down, Home/End, the mouse wheel or the pointer to
choose an example, and Enter or a click to run it. Esc ends an example
and returns to the list; Q quits the gallery.

From a terminal on a kgpu display computer, or in Foot inside the Sway
computer (where SDL uses its Wayland backend):

```sh
raylib-gallery                      # the list
raylib-gallery --list               # the installed example names
raylib-gallery shaders_mesh_instancing  # one example, then exit
```

`raylib-gallery NAME` runs the example in
`/usr/share/raylib/examples/<category>`, because upstream's examples open
their data by the relative path `resources/...`. Running an example's
program directly works the same way after `cd` into that directory.

On a computer's own display the gallery closes its window before an
example starts: there is one DRM master, and the example needs it. The
gallery opens its window again when the example exits.

## Build notes

- raylib's top-level `project()` enables C and C++, CMake's default
  languages, so CMake checks that the C++ compiler links a program.
  raylib is C, but that check needs libc++, which the SDK sysroot does not
  carry: the build overlays the `libcxx` package on a private copy of the
  sysroot, as `espeak-ng` does.
- The `sdl2` package installs `sdl2.pc` and no CMake package file, so the
  build writes an `SDL2Config.cmake` that describes the resolved `sdl2`
  prefix as the `SDL2::SDL2` target `find_package(SDL2)` expects.
- The programs export the libc functions `libudev.so` imports, because
  SDL opens `libudev.so.1` at run time to find input devices (see the
  `sdl2` README).

## Man pages

raylib ships no man pages, and `raylib-gallery` is this package's own
launcher. `man raylib-gallery` therefore reports no entry; its usage is
above and in `raylib-gallery --help`.
