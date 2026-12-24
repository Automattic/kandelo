# LXDE desktop setup

What a distribution adds to upstream LXDE to make it a running system. The
programs are separate packages, built from upstream releases: `lxsession`,
`lxpanel`, `pcmanfm`, `openbox`, `lxterminal`, `l3afpad`, `gpicview`,
`lxtask`, `lxappearance`, `lxinput` and `lxrandr`.

| File | Purpose |
|---|---|
| `/etc/X11/xinit/xinitrc` | What `startx` runs: `startlxde` with its own D-Bus session bus, scaled to the display's density |
| `/etc/X11/xinit/xserverrc` | Starts the X server in a memory group that has the GPU |
| `/etc/fonts/fonts.conf` | Font directories, and DejaVu as the default font |
| `/usr/share/mime`, `mimeinfo.cache` | Which file is of what kind, and which programs open it |
| `/usr/share/glib-2.0/schemas` | Settings of GTK's own dialogs |

The databases are generated in the build from the packages listed in
`depends_on`. A package that adds a desktop entry or a MIME type belongs in
that list.

## Using it

Run `startx` in a computer that has the display, or choose the LXDE activity.
Use **Logout** in the menu to end the session.

`~/.xinitrc` replaces the system's `xinitrc`, as on other systems.

## Display density

`xinitrc` reads the monitor's size and pixels from RandR and sets `Xft.dpi`,
`GDK_SCALE`, `GDK_DPI_SCALE` and `XCURSOR_SIZE` from them. In a browser the
size is the pane's CSS size at 96 pixels per inch, so a display with two
device pixels per CSS pixel gets scale 2.

- GTK 3 scales by whole numbers. In between, such as at 1.5, text has the
  right size, and icons and the panel keep the size of the scale below.
- Openbox draws its title-bar buttons from bitmaps of a fixed size, so the
  symbols on them stay small.
- The scale is chosen when the session starts. Log out and run `startx` again
  after moving the window to a screen of another density.

To choose it yourself, set `Xft.dpi` in `~/.Xresources`, or `GDK_SCALE` and
`XCURSOR_SIZE` in the environment of `startx`.
