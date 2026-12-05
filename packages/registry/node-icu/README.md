# node-icu

The full ICU 78.3 that Node.js 26.13.0 bundles in `deps/icu-small` (with its
full data), built for [`spidermonkey-node`](../spidermonkey-node/README.md)
as a separately cached library. It is unrelated to the
[`icu`](../icu/README.md) package.

SpiderMonkey embeds its own ICU 78.3 in `libmozjs-153.a`, with the same
symbol names. `spidermonkey-node` links this package ahead of the engine, as
Node's bundled build did, so this copy's code and full data serve both Node
and SpiderMonkey's `Intl`. Linking it after the engine would silently select
SpiderMonkey's copy, whose data lacks the legacy converters behind
`TextDecoder` and has a different tz database release.

## Why a separate package

Node's own build compiles about 460 ICU target units, plus about 480 for its
host data tools, every time the Node package rebuilds, and every engine or bridge change
rebuilds it. This package builds the same objects once, keyed only on
Node's source and the build-system patches that shape them.

## How it is built

`build.sh` stages `node-core-source`, applies the Node build-system patches
listed in [`node-provider-build.sh`](../spidermonkey-node/node-provider-build.sh),
runs Node's `configure.py --with-intl=full-icu`, and builds Node's
`icui18n`, `icuucx` and `icudata` GYP targets. The compile commands match
those of the complete Node build, except for engine and OpenSSL macros and
include paths that ICU never reads. Node's `icuucx` archive is installed as
`libicuuc.a`.

Node compiles ICU, and its own ICU consumers, with five configuration
switches such as `UCONFIG_NO_SERVICE=1`. `spidermonkey-node` links this
package with `--with-intl=system-icu`, which takes only include paths from
pkg-config, so `patches/0001-record-node-icu-configuration.patch` records
the same switches as defaults in the installed `unicode/uconfig.h`.

`build.sh` fails if Node's bundled ICU version differs from this package's
version.
