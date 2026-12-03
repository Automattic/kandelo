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
