# node-brotli

The Brotli 1.2.0 that Node.js 26.13.0 bundles in `deps/brotli`, built for
[`spidermonkey-node`](../spidermonkey-node/README.md) as a separately cached
library. It is not a general-purpose build.

`build.sh` stages `node-core-source`, applies the Node build-system patches
listed in [`node-provider-build.sh`](../spidermonkey-node/node-provider-build.sh),
runs Node's `configure.py` without OpenSSL or ICU, and builds Node's own GYP
target (35 compile units). The compile commands match those of the complete Node
build, except for two OpenSSL-only macros the library never reads, so a
change to the engine or the bridge no longer recompiles it.

Node's GYP target builds the common, decoder and encoder sources into one `libbrotli.a`, so `spidermonkey-node` links it with `--shared-brotli-libname=brotli`.

`build.sh` fails if Node's bundled version differs from this package's
version.
