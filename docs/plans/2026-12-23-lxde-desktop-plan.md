# LXDE desktop port: plan

Status: on hold since 2026-12-23, with the open items below. The packages may
move to a Kandelo Homebrew tap instead of this registry (D54). Decisions are in
[the decision log](2026-12-23-lxde-desktop-decisions.md). This is a campaign
record, not reference documentation.

## Goal

A person opens an **LXDE** activity in the Kandelo web app and gets the real
desktop: Openbox-managed windows, the LXPanel menu, task bar and clock, a
PCManFM desktop and file manager, a terminal and a text editor. It responds
promptly to the pointer and keyboard. The packages are upstream releases
built through the normal registry.

"Done" means:

1. Upstream `startlxde` starts the session through `lxsession`.
2. The menu, task bar, file manager, terminal, editor and settings dialogs
   work with mouse and keyboard, in Node and in Chromium, Firefox and WebKit.
3. Measured: time to a usable desktop, key-to-pixel and drag latency, and
   idle CPU use, compared with the Sway activity on the same machine.
4. Every carried patch has the documented header, and there are no patches
   that only adapt callback signatures.
5. Tests, reference docs, package READMEs and a changelog entry are in place.

## Architecture

```
lxsession ─ openbox, lxpanel, pcmanfm --desktop, lxterminal, l3afpad, ...
                 │  X11 over AF_UNIX (/tmp/.X11-unix/X0)
              Xorg 26.1 (memory group with the GPU)
     modesetting + glamor │ xf86-input-libinput
       GBM/EGL/GLES (kandelo-gl), atomic KMS │ evdev, libudev-zero
                 Kandelo kernel devices
```

The old `emdash/port-lxde-ek62c` branch used Xfbdev, GTK 2, hand-staged files
and `wasm-opt --fpcast-emu`. It is a reference for pins and symptoms only.

## Phases

Each phase ends with a commit and evidence. Slices within a phase that do not
depend on each other build in parallel.

### 1. SDK: callback casts
- [x] Opt-in SDK flag that extends `unprototyped-call` dispatch to calls
      through prototyped pointers (drop extra arguments, ignore results).
- [x] Node tests on wasm32 and wasm64; `docs/sdk-workarounds.md`; the list
      test in `crates/kandelo-cc`. Evidence: `callback-casts.test.ts` and
      `unprototyped-calls.test.ts` (47 tests), `sdk/test` honest-link and
      signature casts (18), `cargo test -p kandelo-cc`.
- [x] Host build tools the campaign needs in `flake.nix`, in one edit:
      `vala`, `intltool`, `gtk-doc`.

This goes first because plugin and toolchain edits re-key every package.

### 2. X11 client libraries
- [x] xorgproto, xtrans, xcb-proto, libxau, libxdmcp, libxcb, libx11
- [x] libxext, libxrender, libxfixes, libxdamage, libxcomposite, libxcursor,
      libxi, libxrandr, libxinerama, libxtst, libxres, libxft, libice, libsm,
      libxt, libxmu, libxkbfile, xcb-util, startup-notification

Evidence for phases 2 to 5: every package builds, and the partial shell
image with them runs the desktop in Chromium (commits `8a0c0c5e97` and the
three that add the X server, the toolkit and LXDE).

### 3. X server
- [x] libfontenc, libxfont2, libxcvt. (libxshmfence is only for DRI3, which
      is off, and the server uses its built-in fonts, so neither it nor
      font-util was added.)
- [x] xkbcomp, xauth, xinit, xrdb, setxkbmap, xprop, xrandr
- [x] xorg-server 26.1.0 with loadable modesetting and glamor modules
- [x] xf86-input-libinput 1.5.0
- [ ] Gate: Xorg starts on Node, a client maps a window, receives a key and a
      button, and the scanout has its pixels.

### 4. Toolkit
- [x] cairo with the xlib and xcb surfaces; pango with Xft
- [x] at-spi2-core and at-spi2-atk (GTK's X11 backend requires atk-bridge)
- [x] libepoxy with X11; gtk3 with both the X11 and Wayland backends
- [x] glib, gtk3 and the rest use the phase 1 flag; delete the signature
      patches it makes redundant
- [ ] Gate: a GTK 3 window under Xorg, and the existing Wayland GTK tests

### 5. LXDE
- [x] menu-cache 1.1.1 (with libfm-extra), libfm 1.4.1, pcmanfm 1.4.0
- [x] openbox 3.6.1; libwnck 3; keybinder 3; lxpanel 0.11.1
- [x] lxsession 0.5.7, lxde-common 0.99.4, lxmenu-data 0.1.7,
      lxde-icon-theme 0.5.2, shared-mime-info data
- [x] vte 0.84.3, lxterminal 0.4.1, l3afpad, lxappearance 0.6.4,
      lxinput, lxrandr, lxtask, gpicview

### 6. Activity
- [x] Shell manifest entries (lazy files and archives), `lxde` profile,
      gallery entry
- [x] Playwright spec with real input: menu launch, typing, dragging,
      resizing, file manager navigation, logout

Evidence: `apps/browser-demos/test/kandelo-lxde.spec.ts` passes against the
partial shell image in Chromium, Firefox and WebKit (commits `d434eb1289`
and `942f069024`).

### 7. Responsiveness
- [x] Measure first. Compare glamor with shadow framebuffer rendering,
      `MIT-SHM` with socket images, and grouped with ordinary clients
- [x] Fix what the measurements show, in the platform layer that owns it

Evidence: D50 (the idle desktop's core, fixed) and D51 (latency, frame rate and
start-up against Sway in three browsers). LXDE is within two frames of Sway on
the same GPU path, so the shadow-framebuffer, `MIT-SHM` and grouping variants
were not measured.

### 8. Finish
- [ ] Three browsers, `./run.sh test browser-memory`, conformance suites for
      any kernel change, canonical shell build
- [ ] READMEs, reference docs, man-page packages, changelog
- [x] Review of the full diff against `develop`; PR description

## Risks

| Risk | Early test |
|---|---|
| Grouped programs load only translated modules | Phase 3: load `modesetting_drv.so` before anything else |
| glamor falls back to CPU readback on GLES | Phase 7 comparison; shadow framebuffer is upstream's alternative |
| SysV shared memory is refused in memory groups, so `MIT-SHM` fails | Clients fall back to socket images; measure, then add it to the kernel if it matters |
| Static GTK programs are large | Record module sizes and compile times per program |
| WebKit is experimental for grouped desktops | Report separately, never infer from Chromium |
