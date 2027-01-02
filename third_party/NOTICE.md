# Third-party vendored assets

Upstream files vendored once and shared by every in-tree consumer. Both
ship under permissive licenses compatible with this repo. Neither file is
modified from upstream.

Keep one copy here. A consumer that needs one of these references this
directory rather than vendoring its own — two byte-identical copies can
drift apart silently, and each one doubles the checkout.

## `stb_truetype.h`

- Upstream: <https://github.com/nothings/stb/blob/master/stb_truetype.h>
- Version: v1.26 (header self-reports the version at line 1).
- License: dual-licensed under MIT and public-domain Unlicense — see the
  trailing `ALTERNATIVE A` / `ALTERNATIVE B` license block in the file
  itself. We use the public-domain leg.
- Author: Sean Barrett / RAD Game Tools, 2009-2021.

`stb_truetype` is header-only. Each consumer defines
`STB_TRUETYPE_IMPLEMENTATION` in exactly one translation unit before
including it, so the implementation lands once per binary.

## `Inconsolata-Regular.ttf`

- Upstream: <https://github.com/google/fonts/tree/main/ofl/inconsolata>
- License: SIL Open Font License v1.1
  (<https://openfontlicense.org/open-font-license-official-text/>).
- Authors: Raph Levien with The Inconsolata Project Authors.

Inconsolata is a monospace face. Each consumer converts the TTF to a C byte
array at build time; the generated header is git-ignored, and this `.ttf`
is the source of truth.

We do not modify the font binary, so the SIL OFL reserved-name clause does
not apply. The OFL requires each copy of the Font Software to carry its
copyright notice and license, and allows them "in the appropriate
machine-readable metadata fields within text or binary files". Consumers
embed the unmodified `.ttf` bytes, so every shipped binary (and every VFS
image carrying one) includes the font's own `name` table: the copyright
notice (name ID 0, "Copyright 2006 The Inconsolata Project Authors") and
the license statement and URL (name IDs 13 and 14, SIL OFL 1.1). This
NOTICE records the same attribution for the source tree.

## Consumers

**SDL2 GLSL playground** (`programs/sdl2/`). `renderer.c` defines
`STB_TRUETYPE_IMPLEMENTATION` and includes `stb_truetype.h` from this
directory. The package build (`packages/registry/sdl2-demo`) generates
`inconsolata_ttf.h` into its work directory; `scripts/build-programs.sh`
generates it into `programs/sdl2/third_party/` for the local fixture.

**kandelodraw** (`examples/libs/kandelodraw/`), the font engine behind `libkwl` and
the Wayland desktop's `wlterm`. `build.sh` generates `kandelo_stb_impl.c`, the
one translation unit that defines `STB_TRUETYPE_IMPLEMENTATION`, and
`gen/kandelo_font_ttf.h` in its build directory (`BUILD_DIR`: the package
build's work dir, or the git-ignored `examples/libs/kandelodraw/build/` for a
local build) whenever this `.ttf` is newer.


## Node.js core JavaScript library

`nodejs/upstream/` contains unchanged Node.js 26.13.0 library and bundled
JavaScript dependency sources, plus original licensing and selected build/
embedding provenance. See `nodejs/README.md`, `nodejs/sources.json` and the
original `nodejs/upstream/LICENSE` for exact file identities and notices.
This inactive source import does not establish runtime compatibility.
