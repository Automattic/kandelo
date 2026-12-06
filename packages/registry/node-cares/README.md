# node-cares

The c-ares 1.34.9 that Node.js 26.13.0 bundles in `deps/cares`, built for
[`spidermonkey-node`](../spidermonkey-node/README.md) as a separately cached
library. It is not a general-purpose build.

`build.sh` stages `node-core-source`, applies the Node build-system patches
listed in [`node-provider-build.sh`](../spidermonkey-node/node-provider-build.sh),
runs Node's `configure.py` without OpenSSL or ICU, and builds Node's own GYP
target (91 compile units). The compile commands match those of the complete Node
build, except for two OpenSSL-only macros the library never reads, so a
change to the engine or the bridge no longer recompiles it.

`patches/0001-kandelo-cares-target.patch` lets Node's `cares` GYP target use `config/kandelo/ares_config.h`, which `prepare-cares-target.py` generates by running c-ares's own CMake probes against the Kandelo SDK. Both moved here unchanged from `spidermonkey-node`.

`build.sh` fails if Node's bundled version differs from this package's
version.
