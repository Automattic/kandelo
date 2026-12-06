# node-simdjson

The simdjson 5.0.3 that Node.js 26.13.0 bundles in `deps/simdjson`, built for
[`spidermonkey-node`](../spidermonkey-node/README.md) as a separately cached
library. It is not a general-purpose build.

`build.sh` stages `node-core-source`, applies the Node build-system patches
listed in [`node-provider-build.sh`](../spidermonkey-node/node-provider-build.sh),
runs Node's `configure.py` without OpenSSL or ICU, and builds Node's own GYP
target (1 compile unit). The compile commands match those of the complete Node
build, except for two OpenSSL-only macros the library never reads, so a
change to the engine or the bridge no longer recompiles it.

simdjson is one large C++ source file; this package compiles it with the declared libc++ headers, as `spidermonkey-node` does.

`build.sh` fails if Node's bundled version differs from this package's
version.
