# node-openssl

The OpenSSL 3.5.9 that Node.js 26.13.0 bundles in `deps/openssl`, built for
[`spidermonkey-node`](../spidermonkey-node/README.md) as a separately cached
library. It is not a general-purpose OpenSSL; use
[`openssl`](../openssl/README.md) for that.

## Why a separate package

Node's own build compiles about 1,100 OpenSSL units every time the Node
package rebuilds, and every engine or bridge change rebuilds it. This package builds
the same objects once, keyed only on Node's source and the build-system
patches that shape them.

## How it is built

`build.sh` stages `node-core-source`, applies the Node build-system patches
listed in [`node-provider-build.sh`](../spidermonkey-node/node-provider-build.sh)
plus `patches/0001-kandelo-openssl-target.patch`, generates the
kandelo-wasm32 no-asm configuration with OpenSSL's `Configure` and Node's
generators (`prepare-openssl-target.py`), runs Node's `configure.py`, and
builds Node's `openssl` GYP target. The compile commands match those of the
complete Node build, except for engine macros and include paths that OpenSSL
never reads.

The output keeps Node's layout: one `libopenssl.a` holding libcrypto, libssl
and the default providers, and the public headers with Node's per-target
forwarders replaced by the generated kandelo-wasm32 headers. Like Node's
bundled build, the configuration has no secure heap (see the
[`openssl` package](../openssl/README.md#no-secure-heap)).

Node compiles its OpenSSL with zlib, Brotli and zstd certificate compression
against Node's own bundled copies, so `libopenssl.a` refers to those
libraries' symbols. `spidermonkey-node` links them from its own zlib and
zstd builds and from [`node-brotli`](../node-brotli/README.md); no other
consumer is supported.

`build.sh` fails if Node's bundled OpenSSL version differs from this
package's version.
