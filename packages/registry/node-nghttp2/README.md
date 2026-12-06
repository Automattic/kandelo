# node-nghttp2

The nghttp2 1.70.0 that Node.js 26.13.0 bundles in `deps/nghttp2`, built for
[`spidermonkey-node`](../spidermonkey-node/README.md) as a separately cached
library. It is not a general-purpose build.

`build.sh` stages `node-core-source`, applies the Node build-system patches
listed in [`node-provider-build.sh`](../spidermonkey-node/node-provider-build.sh),
runs Node's `configure.py` without OpenSSL or ICU, and builds Node's own GYP
target (26 compile units). The compile commands match those of the complete Node
build, except for two OpenSSL-only macros the library never reads, so a
change to the engine or the bridge no longer recompiles it.

The archive includes nghttp2's bundled `sfparse`, as Node's target does. Node passes `NGHTTP2_STATICLIB` to its own sources, which `--shared-nghttp2` does not; on this target the define leaves `nghttp2.h` unchanged after preprocessing, so nothing depends on it.

`build.sh` fails if Node's bundled version differs from this package's
version.
