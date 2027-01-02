# SDL2 on Kandelo

SDL2 programs use OSS playback through `/dev/dsp`. Closing an SDL audio
device allows a running sink to empty its queued samples for the
negotiated buffer duration. If the browser's audio clock stays suspended,
the SDL port cancels the unplayed tail so the application can exit.

The playback loop preserves short writes and waits for space while the
device is open. [SDL2 OSS shutdown patch](patches/0013-interrupt-oss-playback-at-shutdown.patch)

A Wayland window whose GL renderer cannot start (for example, kandelo-gl's
`eglInitialize` failing on a display computer with no WebGL 2) makes SDL
2.32.10 destroy a window that has no data. The port carries upstream's
fix, which SDL2 has not released yet, so the program reports the failure
instead of aborting in libwayland. [SDL2 Wayland window patch](patches/0014-wayland-destroy-window-without-window-data.patch)

The joystick and game-controller subsystems are built with SDL's dummy
joystick driver, so `SDL_Init(SDL_INIT_GAMECONTROLLER)` succeeds and
reports no joysticks: Kandelo has no joystick devices yet. Without the
subsystem, SDL fails the whole `SDL_Init` call, which stopped raylib's
window from opening.

SDL finds its keyboard and pointer through libudev, as on a Linux desktop:
the package is built with `--enable-libudev` against
[libudev-zero](../libudev-zero/package.toml), which reads the kernel's
`/sys/class/input` devices and watches the uevent netlink socket. SDL has
no static udev binding; it opens `libudev.so.1` with `SDL_LoadObject`
(dlopen) when its evdev input starts. sdl2 lists libudev-zero in
`runtime_libraries`, so every image with an SDL program installs
`/usr/lib/libudev.so.1` and its grouped variant ("Run-time side modules"
in docs/package-management.md), and `dlopen` finds it on the default
library search path. A program started on a KMS display without a
launcher (ffplay, for example) reads the kernel's keyboard and pointer.
With udev, SDL does not read `SDL_EVDEV_DEVICES`, and the launchers no
longer set it. If `libudev.so.1` cannot be loaded, SDL's evdev input does
not start and the program gets no keys: that is the real boundary, not a
fallback.

SDL 2.32.10 calls libudev's four unref functions through pointers
declared as returning `void`, while libudev returns the object. Native
code ignores the mismatch; a WebAssembly indirect call checks the whole
signature and trapped in SDL's first device scan. The port declares
libudev's types, as SDL's main branch does since commit 9b230dfb36d2 (no
SDL release has it yet). [SDL2 udev types patch](patches/0015-udev-unref-return-types.patch)

`libudev.so` takes its libc from the program that loads it, so every SDL
program exports every libc function it imports (the list is
`lib/libudev-imports.txt`). `sdl2.pc`'s `Libs` carry
`-Wl,-u,<f> -Wl,--export=<f>` for each, from the list libudev-zero
installs (`lib/libudev-imports.txt`, derived from the built module), and
the build fails if one is missing. Programs that link `libSDL2.a` without
`sdl2.pc` (LÖVE, the SDL2 playground, ScummVM) take the same flags from
the resolver's `WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS`. The package
resolver fails a program build that can `dlopen` and misses one ("Run-time
side modules" in docs/package-management.md).
