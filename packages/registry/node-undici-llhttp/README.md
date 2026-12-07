# Native version of Undici’s Wasm parser

Temporary native build of the complete llhttp 9.3.1 C sources in pinned Node
26.13.0’s Undici. It is isolated from Node HTTP’s llhttp 9.4.3. Compilation
namespaces original identifiers; parser algorithms and callback settings stay
unchanged. The sole public entrypoint exposes a versioned private C ABI.

Node loads this library lazily through ordinary guest dlopen. The package
resolver derives its grouped variant as the declared output
`lib/libnode-undici-llhttp-shared.wasm`, which the node archive installs at
`/usr/libexec/kandelo/memory-group/<sha256>/program.wasm`. A grouped Node
process loads that translation, addressed by the SHA-256 of the stamped
library bytes and admitted by the kernel, instead of instantiating this
module against a private linear memory. Its private owner
traces callback/realm/buffer edges with Node’s cppgc lifetime methods and releases
parser allocations before the Environment disappears. Library code remains
pinned through process/TLS retirement. No public addon execution is enabled.

Restore Undici’s original Wasm factory and retire this package/private binding
once guest Wasm passes the same real HTTP/HTTPS, body, redirect, stream, cancel,
error, GC and shutdown cases independently on all four hosts. See
`packages/registry/spidermonkey-node/MAINTENANCE.md`. This draft is not runtime-qualified.
