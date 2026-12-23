# LXDE desktop setup

What a distribution adds to upstream LXDE to make it a running system. The
programs are separate packages, built from upstream releases: `lxsession`,
`lxpanel`, `pcmanfm`, `openbox`, `lxterminal`, `l3afpad`, `gpicview`,
`lxtask`, `lxappearance`, `lxinput` and `lxrandr`.

| File | Purpose |
|---|---|
| `/etc/X11/xinit/xinitrc` | What `startx` runs: `startlxde` with its own D-Bus session bus |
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
