# SDL2 on Kandelo

SDL2 programs use OSS playback through `/dev/dsp`. Closing an SDL audio
device allows a running sink to empty its queued samples for the
negotiated buffer duration. If the browser's audio clock stays suspended,
the SDL port cancels the unplayed tail so the application can exit.

The playback loop preserves short writes and waits for space while the
device is open. [SDL2 OSS shutdown patch](patches/0013-interrupt-oss-playback-at-shutdown.patch)

A Wayland window whose GL renderer cannot start (for example, kandelo-gl's
`eglInitialize` failing on a display machine with no WebGL 2) makes SDL
2.32.10 destroy a window that has no data. The port carries upstream's
fix, which SDL2 has not released yet, so the program reports the failure
instead of aborting in libwayland. [SDL2 Wayland window patch](patches/0014-wayland-destroy-window-without-window-data.patch)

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
With udev, SDL does not read `SDL_EVDEV_DEVICES`; launchers that still set
it (ScummVM, Freeciv, LOVE, the SDL2 playground) get their devices through
udev. If `libudev.so.1` cannot be loaded, SDL's evdev input does not start
and the program gets no keys: that is the real boundary, not a fallback.
