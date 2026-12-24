# X.Org X server

The X server for programs and desktops that use X11, such as LXDE. It is
built from the upstream release with its usual modules:

- `modesetting` sets the display mode through `/dev/dri/card0` (DRM/KMS).
- `glamor` draws with OpenGL ES through EGL on a GBM device.
- `libinput` reads the keyboard and pointer from `/dev/input`.

## Running it

`startx` starts the server through `xinit`. The server needs the GPU, which
serves only programs in its memory group, so `/etc/X11/xinit/xserverrc` from
the `lxde-desktop` package starts it with `kandelo-memgroup --gpu`. X11
clients are ordinary processes in any group or none.

The server is the only program that opens the display. A Wayland compositor
cannot run at the same time.

## Differences from other systems

- **No GPU for X11 clients.** GLX and DRI3 are off. They need a Mesa driver
  or shared fences, which Kandelo does not have. Clients draw through the
  server, which uses the GPU. Wayland programs can use EGL directly.
- **One copy of each library.** Kandelo's libraries are static. The server
  links the libraries its modules use and exports their functions, so that
  the server and its modules share one copy. `link-server.sh` has the rules.
- **Keyboard rules.** The server picks evdev key codes by itself only on
  Linux. `20-evdev-kbd.conf` selects them here, as FreeBSD's port does.

The recipe gives the reason for each feature that is off. Each file in
`patches/` says why it is needed and when it can go.

## Tests

`host/test/xorg-smoke.test.ts` starts the server in Node, maps a window,
and sends it key and pointer events. The test GPU does not draw, so pixels
are checked in the browser tests of the LXDE desktop.
