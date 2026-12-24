# LXDE desktop port: decision log

One entry per decision, newest last. "Revisit if" says what would change it.
See [the plan](2026-12-23-lxde-desktop-plan.md).

## D1. Start from scratch, on `develop`
The old branch predates the resolver contract and works around graphics,
input and stack limits that no longer exist. Its version pins and recorded
symptoms are used as reference; none of its code is merged.

## D2. A real Xorg server, not Xfbdev or Xwayland
Upstream removed Xfbdev. Xwayland would add a Wayland compositor that owns
the windows Openbox is supposed to manage. Kandelo now has what Xorg's
modesetting driver needs: KMS, GBM, EGL, GLES, evdev, sysfs and libudev.
**Revisit if** Xorg cannot be made responsive.

## D3. xorg-server 26.1.0
The current upstream release. A host system it does not know selects its own
stub OS layer, so no source patch or `__linux__` is needed. 21.1 is the
fallback if a required driver interface is missing.

## D4. GTK 3, not GTK 2
Every current LXDE release has an upstream GTK 3 option. GTK 3 is already in
the registry and GTK 2 is unmaintained.
**Revisit if** a component's GTK 3 build is visibly worse than its GTK 2 one.

## D5. One `gtk3` package with both backends
This is how distributions build it, and GDK selects the backend at run time.
A separate X11-only package would fork the recipe. Cost: existing Wayland
GTK programs grow and must be tested again.
**Revisit if** the measured growth of SFWBar is unreasonable.

## D6. Fix callback casts in the SDK, not in each program
GLib code casts callbacks to types with more arguments (`(GFunc) g_free`,
`G_CALLBACK (gtk_main_quit)`). WebAssembly traps on those calls; macOS, Linux
and the BSDs ignore the extra arguments. The old branch used Binaryen's
`--fpcast-emu` and the registry patches call sites by hand. Instead, an
opt-in SDK flag extends the existing `unprototyped-call` dispatch to
prototyped pointers. It is opt-in because each such call gains a type test.
It is set on the libraries that make the calls, so programs need no patches.
**Revisit if** the size or speed cost in GTK is significant.

## D7. The activity is a profile of the shell image
Desktop files are lazy, so other activities pay little for them, and this is
how the Sway activities work.
**Revisit if** the lazy metadata noticeably grows the shell image.

## D8. Text editor: L3afpad
LXDE has no editor of its own. L3afpad is the GTK 3 port of Leafpad, which
LXDE distributions shipped.

## D9. X.Org packages share `scripts/upstream-package.sh`
Forty small autoconf packages differ in name, options and dependencies. One
helper configures them for the guest prefix (`/usr`), so compiled-in paths are
the ones the image has, and stages the result for the resolver.
**Revisit if** a package needs so many options that the helper hides them.

## D10. libepoxy keeps a patch for a statically linked EGL
libepoxy opens `libEGL` and `libGLESv2` with `dlopen`. In Kandelo the driver is
a static library linked into the program, so the patch looks symbols up there.
Shipping the driver as a shared library would remove the patch, but changes
how every GL program is built.
**Revisit if** the platform gains shared GL libraries.

## D11. Xorg keeps its loadable modules
Upstream loads its drivers as modules, and Kandelo's `dlopen` supports that.
Modules use the libraries linked into the server, so there is one copy of the
GL driver and of its state. The libinput driver is built inside the
`xorg-server` package, because the grouped server can only load modules that
were translated with it. Its source is its own package.

## D12. Only Xorg runs in a memory group
GPU buffers serve processes in the GPU memory group. Clients draw through X11
and need no GPU, so they stay ordinary processes with ordinary fork and exec.
The group is started from `/etc/X11/xinit/xserverrc`, upstream's place to say
how the server is run.

## D13. No GLX, DRI2 or DRI3
GLX needs a desktop GL library and DRI3 clients need the GPU group. LXDE uses
neither. **Revisit if** X11 GL clients become a goal.

## D14. No `udev_kms`
It finds display devices by bus and follows hotplug. Kandelo's devices are
fixed at boot, so it would add patches and no behavior.
**Revisit if** the platform reports display hotplug or resizing.

## D15. glamor asks for OpenGL ES 3
glamor's ES path asks for ES 2 and expects a newer context plus extensions, as
Mesa returns. Kandelo returns the version asked for. Two patches cover this:
one asks for ES 3 first, one uses glamor's own shader path for border clamping
when the extension is missing (WebGL 2 has no border clamp).

## D16. Driver gaps found by glamor are fixed in the driver
- `EGL_KHR_image_pixmap`: `eglCreateImage` accepts a `gbm_bo` on a GBM display.
- `GL_IMPLEMENTATION_COLOR_READ_FORMAT` reports BGRA for a BGRA image.
- libgbm gives a `SCANOUT | RENDERING` buffer GPU storage through every entry
  point. Before, only the modifier entry points did, so a renderer that draws
  into its own scanout buffer got one that could not be an EGL image.
- A process that opens `/dev/dri/card0` through its in-thread kernel becomes
  DRM master. Before, the open succeeded and the host was never told.

## D17. The toolkit's signature patches are gone
glib, atk, pango, gdk-pixbuf, gtk3 and glibmm build with
`--kandelo-callback-casts` instead of about 9,800 lines of patches that only
changed callback signatures. One GLib patch remains there: closures that
return a 64-bit integer need a marshaller case that upstream leaves to libffi.

## D18. Keyboard rules come from a configuration file
Upstream's default XKB rules outside Linux are `base`. Kandelo's keyboard is
an evdev device, so `20-evdev-kbd.conf` selects `evdev` for it, as FreeBSD's
packages do. No server patch.

## D19. at-spi2 is built as libraries only
GTK's X11 backend links `atk-bridge`. The bus launcher and registry are not
shipped: no assistive program reads them here. GTK runs with
`NO_AT_BRIDGE=1` in the session.
**Revisit if** Kandelo gets a screen reader or exposes the browser's.

## D20. Libraries needed twice are split by consumer
`menu-cache` needs `libfm-extra`, and `libfm` needs `menu-cache`; upstream
solves this by building libfm twice. The registry has one package per build:
`libfm-extra`, `libmenu-cache`, `libfm`, then `menu-cache` (its two daemons)
and `libfm-tools` (its programs and data).

## D21. No polkit
First packaged for `lxpolkit`, then removed. There is no system bus and no
polkit daemon, so the agent could only show an error window at each login.
lxsession's other programs do not need the library. See D37.

## D22. Program data ships in one archive per package
`make install` output goes unchanged into `<package>-data.zip`, installed at
`/`, by the new `xtask pack-tree`. Icons, menus, translations and manual pages
stay as upstream installs them, and nothing is downloaded until it is read.

## D23. `lxde-desktop` holds what a distribution adds
The X session scripts, `fonts.conf`, and the MIME and GSettings databases that
a distribution's install triggers would compile. They are generated on the
build machine from the packages' own files. Kandelo's defaults for the panel,
theme and wallpaper replace files in `lxde-common`, which upstream documents
as the place for them.

## D24. The session bus comes from `dbus-run-session`
It is D-Bus's own way to start a bus for one session, and it ends the bus with
the session. `startlxde` keeps a bus it finds.

## D25. Left out for now
- `lxappearance-obconf` and `lxhotkey`: both need Openbox's private
  libraries; `obconf` itself is GTK 2 only.
- LXPanel plugins for hardware Kandelo does not have (battery, thermal, ALSA
  volume, wireless, removable volumes) and weather.
**Revisit if** the platform gains the device behind one.

## D26. Fonts: DejaVu
LXDE does not choose a font. DejaVu is what GTK 3 and X desktops of this
period assumed for `Sans` and `Monospace`, and it is a free, complete set.

## D27. The activity runs `startx`
The profile's command is what a person types. The session starts it in the
machine's display group; `xinit` has no grouped build, so it and the desktop
run as ordinary processes, and `xserverrc` puts Xorg back in the group by
name. `startx` therefore also works from any terminal, without the activity.

## D28. JPEG in gdk-pixbuf
Wallpapers, thumbnails and the image viewer need it. It uses the registry's
libjpeg-turbo.

## D29. Static builds through upstream's own option
VTE, libwnck and libxcvt call Meson's `shared_library()` by name, so
they ignore `default_library=static`. Each carries a one-word patch to
`library()`, marked for upstream. Archiving the objects by hand, as the
libxcvt recipe first did, left dangling `.so` links that the image build
rejects.

## D30. LXDE's own Automake projects build in their source tree
libfm, lxsession, lxinput and lxpanel are source archives whose Makefiles
write into directories only the source tree has. The recipes build a fresh
copy of the source in place instead of patching the Makefiles.

## D31. GTK's command-line tools are not built
They would each be a 37 MB program, and nothing in the image runs them. (D45
makes an exception for `gtk-update-icon-cache`.)

## D32. shared-mime-info from Debian's snapshot archive
Upstream publishes only archives that its GitLab makes on request, whose
compression changes from time to time, so a checksum would stop matching.
Debian keeps one with the same files, which I compared.

## D33. The fork instrumenter stays as it is
It takes about six minutes of one CPU for each GTK program, which is most of
the time LXDE takes to build. A 64 times larger SQLite cache made no
difference, so the cost is the analysis itself. Recipes with several programs
now instrument them at the same time. A faster analysis is separate work.

## D34. Three small upstream patches found by running the session
- **xinit**: `startx` runs the cookie command in `$mk_cookie` without `eval`,
  so a command with a pipe never works. The image has no `openssl`; the
  cookie comes from `od` and `tr`.
- **xorg-server**: glamor's text shader declares two outputs under
  OpenGL ES 3 even where `GL_EXT_blend_func_extended` is missing, and the
  server stops. The patch declares the second output only with the extension.
- **lxde-common**: Openbox's configuration names its menu without a
  directory, which finds the system's menu, not LXDE's.

## D35. Packet mode (TIOCPKT) waits for the next program baseline
VTE turns on packet mode for its pseudo-terminals. I implemented it in the
kernel, with a test, and then took it out: the request would be a new entry in
the ABI-56 program surface, which is frozen, and changing the baseline is the
maintainer's decision. The finished change is kept in
`.context/tiocpkt/pty-packet-mode.patch`. VTE has its own code for systems
without packet mode, and the recipe selects it by undefining the macro. What
is lost: VTE does not show that ^S stopped the output. **To revisit.**

## D36. GnuTLS for VTE
Without GnuTLS, VTE prints a red warning at the top of every terminal: the
scrollback goes to temporary files unencrypted. Hiding the warning would need
a patch, so gmp, nettle, libtasn1 and gnutls are new packages. TLS clients
can use them too.

## D37. No polkit agent and no ssh-agent in the session
lxsession starts both unless its configuration says otherwise, and also ships
an autostart entry for `lxpolkit`. The recipe leaves `lxpolkit` out, and
`desktop.conf` turns both off. OpenSSH is not packaged.

## D38. GTK reads no SVG files
gdk-pixbuf's SVG loader is librsvg, which needs gdk-pixbuf itself, and
programs are linked statically. GTK's own SVG images have PNG copies that its
style sheet names as the second choice, so the check marks are drawn. GTK
prints a warning for the first choice, and the image viewer opens no SVG.

## D39. The terminal's descriptor limit
VTE's child gave up before starting the shell because it did not know how to
learn the descriptor limit on this system. The patch adds Kandelo to the list
of systems whose `sysconf()` it uses. `closefrom()` or `close_range()` in
libc would help every such program and is a good follow-up; it changes the
sysroot, so it re-keys every package.

## D40. Terminal control characters: one delivery for every writer
Ctrl+C typed in LXTerminal was echoed but never interrupted anything. The
kernel raised the signal only for input the host wrote to a pseudo-terminal;
input a guest terminal emulator wrote lost it. Both now queue the signal, and
the kernel raises it at the end of its outermost scope. Tested by `pty-master-signals.test.ts`
and three process-table tests.

I first applied the terminating default action at the sender, as `kill` does.
The host then has to scan for processes that another one ended, which it does
only after `kill`-type calls, so I went back to the behavior host terminals
already had: the target ends itself. **Known gap, older than this port:** a
process that Ctrl+C ends while it sleeps in an in-thread `nanosleep` reports
no CPU time to its parent, and the kernel logs that `host_task_cpu_time` was
not reachable.

## D41. Two more patches in the LXDE packages
Both were found by using the desktop, and both are upstream problems on any
system: lxpanel gave GTK the panel's place on the screen as its allocation,
so tooltips appeared at the top of the screen; libwnck, linked statically,
lost its default icon and ended the panel when the first window opened.

## D42. A gallery profile may require 64 files
The `lxde` profile lists more programs and data archives than the old limit
of 32 (`MAX_PROFILE_REQUIRES` in `web-libs/kandelo-session`). The list stays
bounded, because boot descriptors are untrusted input.

## D43. The kernel reports CPU time, sizes and owners through procfs
lxpanel's CPU graph and lxtask were empty. The kernel already had the numbers,
so it now provides `/proc/stat`, `/proc/<pid>/statm` and the CPU fields of
`/proc/<pid>/stat`, and `/proc/<pid>` belongs to the user the process runs as.
lxtask hides other users' processes, and all entries used to be root's.

There is still no `/proc/meminfo`. A browser does not say how much memory the
machine has or how much is free, and I did not want to invent figures, so
lxtask shows "0 MB of 0 MB used". lxtask counts the processors only after it
read that file; a small patch, useful upstream, counts them first.

## D44. Event handlers that return nothing are fixed in the source
GTK reads a result from handlers of signals such as "focus-in-event" and
"draw". Several programs connect `void` handlers. On a native machine GTK then
reads whatever a register holds, so the handler may or may not stop the event;
in WebAssembly the call has no result to read and traps. The callback flag of
phase 1 does not hide this, because any value it returned would be made up.

The editor crashed at start and the panel crashed when the pointer entered a
task button. I then searched all LXDE and GTK sources for the same mistake and
patched each place that ships: l3afpad, lxpanel, libfm (a clean-up function
with a missing argument) and gtk3 (five handlers, two of them for drag icons).
All of them are errors on every system, so the patches are marked for
upstream. lxhotkey and the volume plugins have it too, but are not shipped.

## D45. The icon theme ships its index
Program starts took seconds. A system-call trace of the editor showed GTK
reading every directory of the icon theme, twice, because the theme had no
`icon-theme.cache`. Distributions run `gtk-update-icon-cache` when they
install a theme, so `lxde-icon-theme` now does the same: the tool is GTK's
own, compiled as a small package without the rest of GTK's tools, and it runs
inside Kandelo during the package build.

GTK ignored that index at first. It is only used when it is not older than
its directory, and every file of the shell image was dated 1970, because the
shell's build script set `SOURCE_DATE_EPOCH=0`. The architecture notes give
images Kandelo's reference date, so the script no longer overrides it.

## D46. Manual pages
The LXDE programs' own archives carry their pages. The X.Org programs,
`dbus-send`, `dbus-monitor` and `dbus-run-session` got `-docs` packages from
their upstream sources, and L3afpad, which has no page, one from its `--help`.
`proc(5)`, Kandelo's own page, now describes what D43 added.

## D47. Games
The maintainer asked for good games on the desktop. LXDE ships none. Chosen:
Simon Tatham's puzzle collection (40 logic games, GTK 3) and a menu entry for
the NetHack that Kandelo already has. Later, if wanted: AisleRiot (needs
Guile), GNOME Mines and Quadrapassel, and an X11 driver for SDL 2, without
which Doom, Quake and Freeciv take over the display instead of using a window.

Upstream's Unix build makes a program per puzzle. GTK is linked in on Kandelo,
so that would be 40 programs of 35 MB. Upstream already builds one combined
program on Windows and macOS; a patch gives its Unix build the same option,
and each game is a link that the program recognizes by name. Upstream serves
only its newest release, so the recipe pins the Internet Archive's copy, which
has the same SHA-256 as the file upstream served that day.

NetHack's data files are made inside Kandelo, with its C compiler. The SDK
change of D6 gives that compiler a new cache key, and building it takes hours,
so partial images leave NetHack out and the full build covers it. Its menu
entry has `TryExec`, so it only shows where the game is installed.

## D48. HiDPI: the session reads the monitor's size
On a 2x screen the desktop was sharp but half the size it should be. The
maintainer asked for a fix that is not a hack, at the platform level if
needed. The platform already does its part: the page reports the pane in
pixels and in CSS millimeters, and the kernel puts both on the DRM connector
and in its EDID. Xorg hands them to clients through RandR.

What was missing is the session. Xorg itself always says 96 dpi, and desktops
such as GNOME and MATE compute a scale in their settings daemons; LXDE has no
such code. So `xinitrc`, the distribution's file, computes the density from
`xrandr` and sets `Xft.dpi`, `GDK_SCALE`, `GDK_DPI_SCALE` and `XCURSOR_SIZE`,
the settings X11 users set by hand elsewhere. No program is patched.

Rejected: `displayScale` in the image's profile. It gives the guest a display
of CSS pixels and lets the browser enlarge it, which is the right size but
blurred. Also rejected: a scale setting for lxsession's daemon, which would
be a feature patch; it could follow the display while the session runs, and
is worth proposing upstream.

Known limits: whole-number scaling in GTK 3, Openbox's bitmap button symbols,
and a scale that is fixed when the session starts. Playwright's
`deviceScaleFactor` does not change `devicePixelContentBoxSize`, so tests need
Chromium's `--force-device-scale-factor` to see a HiDPI pane.

## D49. GLib's launch helper is a package
The browser test showed that "Run" in the menu could not start anything:
`Failed to execute child process "gio-launch-desktop"`. GIO starts every
command line through this small upstream program, and the `glib` recipe, which
builds only libraries, never made it. It affects everything that launches
through GIO, such as "Open with" in PCManFM, not only LXPanel.

It is now its own package, from the same source archive, at the path GLib was
already configured with. Adding a program to `glib` would have rebuilt every
package that uses GLib for a file that none of them links to.

## D50. The idle desktop used a whole core: a defect in the GPU transport
Measuring the idle desktop showed 109% of a core in Chromium while its
programs made about 60 system calls a second. The kernel worker and the GPU
worker each ended every pass by asking whether the other was idle, and rang
if so, even with nothing to hand over. Two idle ends therefore woke each
other about 28,000 times a second, from the first frame until the machine
stopped. This is `develop`'s code and affects every machine that uses the
GPU, not only LXDE.

`ByteRing.wakeConsumer` now rings only when the ring holds a record. Measured
with the same image in two browsers side by side, one with the fix: 109%
before, 6.3% after.

On an otherwise quiet machine a key takes about a frame longer to show with
the fix (43 ms against 28). The loop kept the processor at full speed; with
another process keeping one core busy the fixed version takes 33 ms.

The loop also hid a gap in recovery. The kernel announces queued records
once, and the host ignores that while the GPU worker is down, so a restarted
worker received them only through a needless wake-up. The host now drains the
kernel's queue itself after a restart. The existing recovery tests found this.

What is left is mostly the kernel worker's 10 ms re-check timers for parked
calls, a known item that the maintainer has put off, so it stays as it is.

## D51. Responsiveness: as measured, and what stays
One launch per row, headless, 1440x886, on the partial image, on an otherwise
quiet Apple silicon Mac. A script sampled the display on every browser frame.

| | Key to pixel, median / 90% | One drag step, median / 90% | New frames/s while dragging | First desktop picture after opening the page |
|---|---|---|---|---|
| LXDE, Chromium | 43-46 / 46-55 ms | 32-33 / 35-50 ms | 47-60 | 12.8 s |
| Sway, Chromium | 27-33 / 46-47 ms | 17 / 32-34 ms | 58 | 16.4 s (cold server) |
| LXDE, Firefox | 75 / 97 ms | 66 / 98 ms | 25 | 13.1 s |
| Sway, Firefox | 43 / 52 ms | 54 / 79 ms | 28 | 6.2 s |
| LXDE, WebKit | 34 / 41 ms | 30 / 37 ms | 53 | 9.0 s |
| Sway, WebKit | 34 / 44 ms | 30 / 37 ms | 56 | 4.6 s |

LXDE's terminal is LXTerminal and Sway's is Foot. LXDE is at most about two
frames behind Sway. Dragging in Firefox is limited to about 25 frames a second
for both, so that limit is not the X server's. No change to glamor, `MIT-SHM`
or the memory group is justified by these numbers, so none was made.

Starting takes longer than for Sway. Of the 9 seconds the guest takes, about
1.4 are `startx`, a shell script that starts 14 small programs; 1.7 are the X
server, which runs `xkbcomp` twice; and about 2.5 are loading four programs of
26 to 39 MB. They are that large because each contains GTK and the code that
fork support adds; Waybar, at 44 MB, is the same. Sharing one copy of GTK
between programs would help every GTK desktop and is a project of its own.

## D52. GLib ignored the MIME database
PCManFM called every file "Unknown" and offered no program to open it. The
`glib` recipe compiles upstream's files without Meson and left out
`-DHAVE_CONFIG_H`, which upstream passes for the MIME code only. Without it
that code does not know that the system has `mmap()`, and skips the compiled
database `mime.cache`. The recipe now passes the flag. It rebuilds every
package that uses GLib. The browser test opens a picture by double-clicking.

## D53. Three lost clicks were the test's
The browser test lost a click on the panel and double-clicks on a file. All
are how the upstream programs behave, so the test changed. LXPanel looks up
its launchers' programs after it has painted the bar, and until a launcher has
its icon a click on it does nothing; the test now waits for the icon. libinput
drops a button change within 25 ms of the last one as a bouncing switch, and
Playwright's double-click leaves no time between the clicks; the test now
clicks at a hand's pace. PCManFM's icon view lays a file out again when its
thumbnail arrives, and until then a click there finds no file; the test now
waits until the folder is still. Clicking all the time, the viewer started
0.75 s after the first icon in Chromium and 1.2 s in Firefox.

## D54. This may become a Homebrew tap
The port adds 91 packages to the registry: 47 libraries, 33 programs and data
packages, 10 of manual pages and one of sources. The maintainer may move them
to a Kandelo Homebrew tap rather than merge them here. The commits are ordered
for that: the SDK, graphics, GPU transport and kernel changes come first and
need none of the packages, and the image, activity and browser test come last.
