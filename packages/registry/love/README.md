# Native LÖVE 11.5 port

The port from `emdash/love-target-resolution-upscale` builds with the current
Kandelo SDK and links the upstream LÖVE OpenGL renderer and Box2D physics.
The filesystem backend uses POSIX files. SDL2 owns the EGL window and input
on both standalone KMSDRM and Wayland displays. Inside a Wayland session,
SDL receives keyboard, text, pointer, wheel, focus and close events from the
compositor, leaving physical input and DRM master to the desktop.
SDL2 supplies the actual drawable size, including output scale, to LÖVE.
GL and EGL come from the Rust driver, the SDK sysroot's `libEGL.a` and
`libGLESv2.a` (`crates/kandelo-gl`); the build fails unless
`love.wasm` reaches the GPU only through `kandelo.kgpu.v2`. The shell
image runs the grouped output (`love-shared`) on a kgpu display computer.
Outside a memory group the ordinary `love.wasm` has no GPU and says so at
`eglInitialize`.
Lua 5.2 is a separate registry library; FreeType and zlib use main's recipes.
Audio uses SDL2's OSS driver on `/dev/dsp`, with a checksum-pinned stb_vorbis
source dependency for Ogg decoding. No browser audio API is called by the game.

The browser gallery's **LÖVE games** computer starts Pong. Its **Games** menu
launches Pong, Snake, Breakout, Asteroids, BYTEPATH or SNKRX.
The executable and game archive are lazy package files: other shell profiles
do not download them at boot. The game archive mounts at `/usr/` and supplies
`/usr/share/love/examples`.

On the **Omarchy-style desktop**, press Ctrl+Space and select a game by name
in the application launcher. The six entries use the same executable and
lazy game archive. The runtime detects `WAYLAND_DISPLAY` or a compositor
socket in `XDG_RUNTIME_DIR` (default `/tmp`); `SDL_VIDEODRIVER=wayland`
explicitly requests this backend and initialization failures are reported.
Outside a desktop session, SDL2 selects its KMSDRM backend. SDL finds the
kernel's keyboard and pointer through udev (`libudev.so.1`, see the `sdl2`
README); `love.wasm` exports the libc functions `libudev.so` imports.
LÖVE's upstream SDL mouse module is compiled unchanged;
SDL reads `EVIOCGABS` bounds and maps absolute device units to window pixels.
The launcher no longer reads evdev coordinates or owns a separate KMS surface.
Ctrl+W closes the focused game through Wayland's ordinary window-close event.

The core examples scale a stable playfield and convert pointer coordinates
through the same letterboxed transform. BYTEPATH and SNKRX receive small
upstream portability patches adding resize callbacks: their existing logical
canvas and pointer scales follow a compositor's tiled configure, including
when it changes a window that the game requested as fixed-size.

Run a game from a Kandelo shell with, for example:

```sh
love /usr/share/love/examples/pong
love /usr/share/love/examples/bytepath
love /usr/share/love/examples/snkrx
```

The four core games share `game-demos/main.lua`, with small entry points that
select their initial game. Esc returns to the in-game core gallery; choose
BYTEPATH or SNKRX through the dock menu. BYTEPATH starts with its console;
type `help` or `start`. SNKRX uses mouse clicks in its menu/shop and keyboard
steering in the arena.

## Audio

The source now implements mono/stereo static Ogg Vorbis and WAV sources,
file-backed Ogg streams, independent clones, overlapping voices, volume,
pitch, looping, pause/resume, stop, and seek/tell in seconds or sample frames.
Static clones share decoded 16-bit PCM; stream clones have independent decoders.
Streams retain a 2048-frame decode window rather than a full decoded track.
The backend retains up to 256 active or paused voices. The SDL callback mixes
playing voices to 48 kHz stereo, with linear interpolation for pitch/sample-rate
conversion and final clipping.
Playing sources remain alive when Lua drops its last reference; device close
joins the callback before source data and SDL are released.

BYTEPATH and SNKRX use their original Ogg assets and game audio calls.
Pong, Snake, Breakout, and Asteroids have generated PCM effects for collisions,
scores, pickups, shots, and explosions. Press **M** to mute these core games.
The browser still requires a user gesture to enable its audio sink. Node uses
Kandelo's existing paced headless sink, which does not output to Mac speakers.
Each OSS `open()` is its own kernel-mixed stream, so LÖVE's audio plays
alongside other programs' audio in the same computer, such as Freeciv's music
or `ffplay`. The KMS console has one display owner, though: while Freeciv owns
it, a second full-screen LÖVE game stops with
`SDL2 video initialization failed: kmsdrm not available`. The backend reports
device/decode failures as Lua errors.

The wasm32 package and shell demo image have been rebuilt with this backend.
Browser tests observe actual Web Audio samples from all six games. Older
binaries may still use the silent backend. Run
`love /usr/share/love/examples/audio-check` to exercise source controls,
cloning, garbage collection, streaming/loop boundaries, and failure reporting.
The repeated browser-memory switching test also includes LÖVE as an audio
consumer. These automated checks use headless Chromium, Firefox, and
Playwright WebKit; they do not require desktop-control permission. Playwright
WebKit coverage does not establish native Safari support. The full native
Safari repeated-switch follow-up remains incomplete. The same source API
fixture also runs through Node's paced headless audio sink, which does not
output to physical speakers.

Audio-only programs can disable the window and graphics modules in `conf.lua`:

```lua
function love.conf(t)
  t.window = false
  t.modules.graphics = false
  t.modules.window = false
end
```

This uses the same audio, timer, filesystem and data paths on both hosts.
Graphical games require an active OpenGL ES context, which Node does not
provide. The port supports the window and graphics modules together or both
disabled; other windowless graphics configurations fail explicitly.

## Compatibility boundaries

SDL2's KMSDRM backend does not provide system cursor themes. LÖVE reports
`getSystemCursor` as unsupported on that backend; SNKRX's optional Steam-button
hand cursor falls back to the default pointer so hovering still works.
Cursor sizing on high-density displays remains deferred to compositor work.

This is a partial LÖVE port. Audio capture, queueable sources, spatial audio,
effects, and codecs other than Vorbis and WAV are not implemented. WAV is
supported for static sources only. Effect setters return false, and spatial
calls fail explicitly. Video decoding, Steam integration, LÖVE thread channels
and general LuaJIT native FFI loading are not supported.
The FFI compatibility module handles the byte buffers used by these games;
`ffi.load` fails explicitly. This is not a promise that arbitrary LÖVE games
run without further porting work.

BYTEPATH and SNKRX sources are immutable, checksum-verified source packages.
Their upstream assets, licenses and credits are retained; bundled desktop
runtimes, builds and BYTEPATH's tutorial are excluded. BYTEPATH's Steam module
is disabled; SNKRX's Steam calls use an explicitly disabled adapter. The
runtime uses BYTEPATH's declared LÖVE 0.10 color convention and shader defaults
at the GLES/WebGL compatibility boundary. It does not replace the games'
rendering code or strip their visual effects.
An upstream BYTEPATH intro defect is patched: delayed glitch callbacks ignore
character arrays replaced by animated status text, avoiding an invalid index.
SNKRX carries two more upstream-style patches that name no platform:
`0003-bound-fixed-step-catch-up.patch` runs at most four fixed updates per
drawn frame, so a computer that cannot keep up plays in slow motion instead of
drawing almost nothing; `0004-stream-music.patch` loads the six music tracks
as `stream` sources, decoded while they play, instead of decoding 1911 s of
audio before the first frame. Each patch's header gives its measurements and
exit condition.

## Startup

On a kgpu display computer LÖVE runs grouped (memory-group translated code).
Measured in December 2026 (round 13c; Apple M-series, browsers under
Playwright), from SNKRX's exec to its first present:

| Phase | Chromium | Firefox | WebKit |
|---|---:|---:|---:|
| Dock click to `exec love` | 0.33-0.36 s | 0.55-0.60 s | 0.35 s (1.4 s replacing a running game) |
| Exec to the process Worker (lazy reads, digest, variant, compile, Worker) | 0.3 s | 0.45 s | 0.33 s |
| Worker to `love.run` (LÖVE init, `conf.lua`, 55 Lua modules in 0.12-0.29 s) | 0.4 s | 0.6 s | 0.5 s |
| `love.run` to the first present: `newSource` | 18.6-18.7 s | 21.4-21.8 s | 17.9-18.1 s |
| of which the six music tracks | 16.0-16.2 s | 18.0-18.3 s | 15.3-15.6 s |
| Exec to first present, total | 19.6-19.8 s | 23.1-23.4 s | 19.0-19.3 s |

The lazy files were already fetched by the computer's first LÖVE game (love.wasm
9.7 MB, the 2.3 MB grouped archive inflating to 11.1 MB, the 112.6 MB game
archive), each in under 0.25 s from the local server. BYTEPATH, the control,
reaches its first present 1.5 s (Chromium), 2.3 s (Firefox) and 1.7 s (WebKit)
after exec.

Decoding is translated CPU work, but it also issued 54,460 reads of 1 KiB and
6,497 seeks, one syscall each (about 37 µs per round trip in Chromium; 1.7 s of
kernel handler time in Chromium and WebKit, 3.7 s in Firefox). The guest audio
module opened Ogg files with `stb_vorbis_open_filename`, which reads a byte at
a time through stdio; stdio's buffer is musl's 1 KiB `BUFSIZ`, and every `fseek`
discards it. The module now decodes a static source from the whole file read in
one block. Streaming sources keep stdio's default buffer, because a larger one
made each of a stream's seeks re-read more of the file.

After both SNKRX patches and the audio fix, exec to first present takes 3.1 s
(Chromium), 3.9 s (Firefox) and 3.1 s (WebKit), and a dock click reaches steady
frames in 3.6, 4.8 and 3.6 s. Of the gain, 16-18 s comes from the game's own
patch (streaming music) and 0.6-1.4 s from this port's audio module. No
platform layer changed this start in that round.

## Building

```sh
./run.sh build love
./run.sh build shell-vfs
./run.sh browser
```

The recipe stages and patches verified sources inside its resolver work root,
compiles through the worktree SDK with a private libc++ sysroot, and installs
`love.wasm` plus `share/love-examples.zip` into the resolver output directory.
It never writes generated artifacts into the registry checkout.
