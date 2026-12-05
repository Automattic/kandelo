# SpiderMonkey Node runtime bundle

The shell installs this package's three lazy assets from
`programs/wasm32/node-browser-bundle/`:

- `spidermonkey-node.wasm.zst` provides `/usr/bin/spidermonkey-node`.
- `node-native.zip` provides the native Amaro and Undici helpers. The shell
  installs the `/usr/bin/node` symlink from the ZIP at image-build time.
- `npm.zip` provides upstream npm and npx with their runtime files. Their
  shebangs find the interpreter through `/usr/bin/node`.

The native ZIP includes grouped translations of those two helpers, declared
outputs of their library packages (`lib/libnode-amaro-shared.wasm`,
`lib/libnode-undici-llhttp-shared.wasm`), at
`libexec/kandelo/memory-group/<sha256 of the ordinary library>/program.wasm`.
The Node executable's grouped variant remains in its producer archive.

Build a focused image with `./run.sh partial shell node-browser-bundle`.
See [npm regressions](test/README.md) for the maintained package checks.
